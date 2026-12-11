import { useEffect, useState, type KeyboardEvent } from "react";
import { invoke } from "./transport";
import { type ArchivedItem, plural, type Project, span, timesLine, type ToolCount, usageLine } from "./util";
import { Markdown } from "./markdown";

// When an ISO time was, as a short local date and time.
const at = (iso: string | null) => (iso ? new Date(iso).toLocaleString([], { dateStyle: "medium", timeStyle: "short" }) : "");

const spawnLabel: Record<string, string> = {
  proposed: "Proposed",
  cleanup: "Clean-up",
  checks: "Failed checks",
  conflict: "Conflict",
  change: "Requested change",
  merged: "After merge",
};

type Metrics = {
  items: number;
  finished: number;
  discarded: number;
  conversations: number;
  times: Record<string, number>;
  touches: { kind: string; count: number; items: number }[];
  tokens: { model: string; input: number; output: number; cache_read: number; cache_write: number }[];
  tools: ToolCount[];
  spawned: { before_pr?: number; follow_up?: number };
  models: string[];
  daily: { day: string; finished: number; queued: number; checks: number }[];
};

const timeLabels: [string, string][] = [
  ["queued", "Through the queue"],
  ["working", "Working"],
  ["total", "Total to complete"],
  ["agent", "Agent"],
  ["waiting", "Waiting for you"],
  ["questions", "Questions answered"],
  ["checks", "GitHub Actions"],
  ["conflict", "Resolving conflicts"],
];

type Slice = { key: string; label: string; value: number };

// A slice or bar that opens the archived items behind it, by click or by Enter or Space.
const press = (go: () => void) => ({
  role: "button",
  tabIndex: 0,
  onClick: go,
  onKeyDown: (e: KeyboardEvent) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), go()),
});

// A donut of `slices` in series colours, with a legend of buttons naming each slice and its value.
function Donut({ slices, open, small }: { slices: Slice[]; open: (key: string, label: string) => void; small?: boolean }) {
  const total = slices.reduce((a, s) => a + s.value, 0);
  let start = 0;
  return (
    <div className={small ? "metrics-donut small" : "metrics-donut"}>
      {/* r gives a circumference of 100, so a slice's dash length is its percentage. */}
      <svg viewBox="0 0 42 42" aria-hidden={total === 0}>
        <circle cx="21" cy="21" r="15.915" className="metrics-donut-track" />
        {total > 0 &&
          slices.map((s, i) => {
            const pct = (s.value / total) * 100;
            const at = start;
            start += pct;
            if (!s.value) return null;
            // A gap of 0.6 between slices, none when one slice is the whole ring.
            const len = pct === 100 ? 100 : Math.max(pct - 0.6, 0.1);
            return (
              <circle
                key={s.key}
                cx="21"
                cy="21"
                r="15.915"
                className="metrics-slice"
                style={{ stroke: `var(--series-${i + 1})` }}
                strokeDasharray={`${len} ${100 - len}`}
                strokeDashoffset={25 - at}
                aria-label={`${s.label}: ${s.value}`}
                {...press(() => open(s.key, s.label))}
              >
                <title>{`${s.label}: ${s.value}`}</title>
              </circle>
            );
          })}
        <text x="21" y="21" className="metrics-donut-total">
          {total.toLocaleString()}
        </text>
      </svg>
      <ul className="metrics-legend">
        {slices.map((s, i) => (
          <li key={s.key}>
            <button type="button" onClick={() => open(s.key, s.label)}>
              <span className="metrics-swatch" style={{ background: `var(--series-${i + 1})` }} />
              {s.label} <strong>{s.value.toLocaleString()}</strong>
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
}

// Horizontal bars, one button per row; `text` is the value shown beside the bar.
function Bars({ rows, open }: { rows: (Slice & { text: string })[]; open: (key: string, label: string) => void }) {
  const max = Math.max(...rows.map((r) => r.value), 0);
  return (
    <ul className="metrics-bars">
      {rows.map((r) => (
        <li key={r.key}>
          <button type="button" aria-label={`${r.label}: ${r.text}`} title={`${r.label}: ${r.text}`} onClick={() => open(r.key, r.label)}>
            <span className="metrics-bar-label">{r.label}</span>
            <span className="metrics-bar-track">
              <span className="metrics-bar" style={{ width: `${max ? (r.value / max) * 100 : 0}%` }} />
            </span>
            <span className="metrics-bar-value">{r.text}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

// One vertical bar per day, sized to the largest value, with the first and last days under it; a bar opens that day's items.
function Timeline({ days, value, text, series, open }: { days: Metrics["daily"]; value: (d: Metrics["daily"][number]) => number; text: (n: number) => string; series: number; open: (key: string, label: string) => void }) {
  const max = Math.max(...days.map(value), 0);
  return (
    <div className="metrics-timeline">
      <span className="metrics-timeline-max">{text(max)}</span>
      {/* One unit of width per day; the bars stretch to the card. */}
      <svg viewBox={`0 0 ${days.length} 100`} preserveAspectRatio="none">
        {days.map((d, i) => {
          const v = value(d);
          const label = `${d.day}: ${text(v)}`;
          return (
            <g key={d.day} aria-label={label} {...press(() => open(`day:${d.day}`, `Finished ${d.day}`))}>
              <rect x={i} y={0} width={1} height={100} className="metrics-timeline-hit" />
              <rect x={i + 0.1} y={100 - (max ? (v / max) * 100 : 0)} width={0.8} height={max ? (v / max) * 100 : 0} style={{ fill: `var(--series-${series})` }} />
              <title>{label}</title>
            </g>
          );
        })}
      </svg>
      <div className="metrics-timeline-axis">
        <span>{days[0].day}</span>
        {days.length > 1 && <span>{days[days.length - 1].day}</span>}
      </div>
    </div>
  );
}

const tokenParts = [
  ["input", "Input"],
  ["output", "Output"],
  ["cache_read", "Cache read"],
  ["cache_write", "Cache write"],
] as const;

// A project's archived items as charts, narrowed by filters; each slice or bar lists the archived items behind it.
function MetricsPane({ project, onClose }: { project: Project; onClose: () => void }) {
  const [filters, setFilters] = useState({ from: "", to: "", mode: "", model: "", kind: "" });
  const [m, setM] = useState<Metrics | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [figure, setFigure] = useState<string | null>(null);
  const [list, setList] = useState<ArchivedItem[] | null>(null);
  const args = { project: project.id, filters: Object.fromEntries(Object.entries(filters).map(([k, v]) => [k, v || null])) };

  useEffect(() => {
    let live = true;
    invoke<Metrics>("project_metrics", args).then(
      (r) => live && (setM(r), setError(null)),
      (e) => live && setError(String(e)),
    );
    return () => void (live = false);
  }, [project.id, filters]);

  async function open(key: string, label: string) {
    setFigure(label);
    setList(null);
    try {
      setList(await invoke<ArchivedItem[]>("metric_items", { ...args, figure: key }));
    } catch (e) {
      setError(String(e));
    }
  }

  const set = (k: keyof typeof filters) => (e: { target: { value: string } }) => setFilters({ ...filters, [k]: e.target.value });
  const per = (n: number) => (m?.items ? n / m.items : 0);
  const num = (n: number) => n.toLocaleString();
  const none = <p className="muted">None recorded.</p>;
  const tokenMax = Math.max(...(m?.tokens ?? []).map((t) => t.input + t.output + t.cache_read + t.cache_write), 0);

  return (
    <section className="metrics" aria-labelledby="metrics-title">
      <div className="metrics-head">
        <h2 id="metrics-title">{project.name} metrics</h2>
        <button type="button" className="close" onClick={onClose}>
          Close
        </button>
      </div>
      <div className="queue-archive-filters">
        <input type="date" aria-label="Archived from" value={filters.from} onChange={set("from")} />
        <input type="date" aria-label="Archived until" value={filters.to} onChange={set("to")} />
        <select aria-label="Mode" value={filters.mode} onChange={set("mode")}>
          <option value="">Any mode</option>
          <option value="production">Production</option>
          <option value="prototype">Prototype</option>
        </select>
        <select aria-label="Model" value={filters.model} onChange={set("model")}>
          <option value="">Any model</option>
          {m?.models.map((x) => (
            <option key={x}>{x}</option>
          ))}
        </select>
        <select aria-label="Items or conversations" value={filters.kind} onChange={set("kind")}>
          <option value="">Items and conversations</option>
          <option value="items">Items</option>
          <option value="conversations">Conversations</option>
        </select>
      </div>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {figure ? (
        <>
          <p>
            <button type="button" onClick={() => setFigure(null)}>
              ← Back
            </button>{" "}
            {figure}
            {list && `: ${plural(list.length, "item", "items")}`}
          </p>
          {list?.length === 0 && <p className="muted">No archived items.</p>}
          <ol className="list">
            {list?.map((i) => (
              <li key={i.id} className="queue-archive-item">
                <ArchiveRow i={i} />
              </li>
            ))}
          </ol>
        </>
      ) : (
        m && (
          <div className="metrics-grid">
            <div className="metrics-card">
              <h3>Outcomes</h3>
              <Donut
                open={open}
                slices={[
                  { key: "finished", label: "Finished", value: m.finished },
                  { key: "discarded", label: "Discarded", value: m.discarded },
                  { key: "conversations", label: "Conversations", value: m.conversations },
                ]}
              />
            </div>
            <div className="metrics-card">
              <h3>Tickets spawned</h3>
              <Donut
                small
                open={open}
                slices={[
                  { key: "spawned:before_pr", label: "Before the pull request", value: m.spawned.before_pr ?? 0 },
                  { key: "spawned:follow_up", label: "Follow-up", value: m.spawned.follow_up ?? 0 },
                ]}
              />
            </div>
            <div className="metrics-card wide">
              <h3>Times</h3>
              <Bars
                open={open}
                rows={timeLabels.map(([k, label]) => {
                  const t = m.times[k] ?? 0;
                  return { key: `time:${k}`, label, value: t, text: `${span(t)} · ${span(per(t))} per item` };
                })}
              />
            </div>
            <div className="metrics-card wide">
              <h3>Completed per day</h3>
              {m.daily.length === 0 ? none : <Timeline days={m.daily} value={(d) => d.finished} text={num} series={1} open={open} />}
            </div>
            <div className="metrics-card wide">
              <h3>Time in queue per day</h3>
              {m.daily.length === 0 ? none : <Timeline days={m.daily} value={(d) => d.queued} text={span} series={2} open={open} />}
            </div>
            <div className="metrics-card wide">
              <h3>GitHub Actions time per pull request</h3>
              {m.daily.length === 0 ? none : <Timeline days={m.daily} value={(d) => d.checks} text={span} series={3} open={open} />}
            </div>
            <div className="metrics-card">
              <h3>Your touch points</h3>
              {m.touches.length === 0
                ? none
                : (
                    <Bars
                      open={open}
                      rows={m.touches.map((t) => ({
                        key: `touch:${t.kind}`,
                        label: t.kind || "other",
                        value: t.count,
                        text: `${t.count} · ${per(t.count).toFixed(1)} per item · ${plural(t.items, "item", "items")}`,
                      }))}
                    />
                  )}
            </div>
            <div className="metrics-card">
              <h3>Tool calls</h3>
              {m.tools.length === 0
                ? none
                : (
                    <Bars
                      open={open}
                      rows={m.tools.map((r) => {
                        const name = r.program ? `${r.tool}: ${r.program}` : r.tool;
                        return { key: `tool:${r.tool}:${r.program}`, label: name, value: r.calls, text: `${num(r.calls)} · ${plural(r.items, "item", "items")}` };
                      })}
                    />
                  )}
            </div>
            <div className="metrics-card wide">
              <h3>Tokens</h3>
              {m.tokens.length === 0 ? (
                none
              ) : (
                <>
                  <ul className="metrics-legend row">
                    {tokenParts.map(([k, label], i) => (
                      <li key={k}>
                        <span className="metrics-swatch" style={{ background: `var(--series-${i + 1})` }} />
                        {label}
                      </li>
                    ))}
                  </ul>
                  <ul className="metrics-bars">
                    {m.tokens.map((t) => {
                      const model = t.model || "unknown";
                      const text = tokenParts.map(([k, label]) => `${label} ${num(t[k])}`).join(", ");
                      const total = tokenParts.reduce((a, [k]) => a + t[k], 0);
                      return (
                        <li key={t.model}>
                          <button type="button" aria-label={`${model}: ${text}`} title={`${model}: ${text}`} onClick={() => open(`model:${t.model}`, `Model: ${model}`)}>
                            <span className="metrics-bar-label">{model}</span>
                            <span className="metrics-bar-track">
                              {tokenParts.map(([k], i) => (
                                <span key={k} className="metrics-bar" style={{ width: `${tokenMax ? (t[k] / tokenMax) * 100 : 0}%`, background: `var(--series-${i + 1})` }} />
                              ))}
                            </span>
                            <span className="metrics-bar-value">{num(total)}</span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </>
              )}
            </div>
          </div>
        )
      )}
    </section>
  );
}

// One archived item: what it was, how and when it ended, its times, and its report when opened.
function ArchiveRow({ i }: { i: ArchivedItem }) {
  return (
    <details data-id={i.id}>
      <summary>
        <span className="queue-archive-title">
          #{i.id} {i.kind === "conversation" && <span className="queue-archive-tag">Chat</span>}
          {i.deleted && <span className="queue-archive-tag">Discarded</span>}
          {i.spawn_kind && (
            <span className="queue-archive-tag">
              {spawnLabel[i.spawn_kind] ?? i.spawn_kind}, {i.spawn_type === "follow_up" ? "after the pull request" : "before the pull request"}
            </span>
          )}{" "}
          {i.description?.split("\n")[0] || i.text.split("\n")[0]}
        </span>
        <span className="muted">
          Added {at(i.created_at)} · archived {at(i.archived_at)}
          {i.mode && <> · {i.mode}</>}
        </span>
        <span className="muted">{timesLine(i.times)}</span>
        {i.usage.sessions > 0 && <span className="muted">{usageLine(i.usage)}</span>}
      </summary>
      {i.worker_report ? <Markdown text={i.worker_report} /> : <p className="muted">No report.</p>}
    </details>
  );
}

export { ArchiveRow, MetricsPane };
