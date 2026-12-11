import { memo, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { invoke, isRemote, poll, UNREACHABLE } from "./transport";
import { type Asked, confirmCold, phoneLayout, useDraft } from "./util";
import { AddImageButton, ImageField, useImages, withImages } from "./images";
import { AttachmentImage, CopyBox, Markdown, splitImages } from "./markdown";
import { AskCard } from "./ask";
import { DiffBody, type DiffLine } from "./diff";

// The agent a LogView shows: a queue worker, or the assistant.
type LogAgent = {
  name: string;
  working: boolean;
  // The model of its last assistant turn, and the tokens that turn sent; null with no transcript.
  model?: string | null;
  tokens?: number | null;
  // The agent's own tmux pane (`%<number>`) while tmux lists it, where the message field types; null otherwise.
  pane?: string | null;
  persona?: string | null;
  asked?: Asked | null;
};

// One piece of an agent's log, as `transcript_log` returns it.
type Entry = { key: string; time: string | null } & (
  | { kind: "task" | "message"; text: string }
  | { kind: "text"; text: string }
  | { kind: "tool"; name: string; arg: string; diff?: Hunk[]; result?: string }
  | { kind: "answered"; questions: { header: string; question: string; answer: string }[] }
  | { kind: "gap" }
);

// Claude Code's `structuredPatch` hunk; the fallback built from an Edit's arguments has no line numbers.
type Hunk = { oldStart?: number; oldLines?: number; newStart?: number; newLines?: number; lines: string[] };

// shortcut: a diff in the log draws its first 200 lines only, so a Write of a big file cannot flood it.
const LOG_DIFF_LINES = 200;

function LogDiff({ path, hunks }: { path: string; hunks: Hunk[] }) {
  const lines = hunks.flatMap((h) => {
    let o = h.oldStart;
    let n = h.newStart;
    const head: DiffLine[] = n === undefined ? [] : [{ kind: "hunk", text: `@@ -${o},${h.oldLines} +${n},${h.newLines} @@` }];
    return head.concat(
      h.lines.map((text): DiffLine => {
        const kind = text[0] === "+" ? "add" : text[0] === "-" ? "del" : "ctx";
        return {
          kind,
          text,
          old: o === undefined || kind === "add" ? undefined : o++,
          new: n === undefined || kind === "del" ? undefined : n++,
        };
      }),
    );
  });
  return (
    <div className="log-diff">
      <DiffBody f={{ path, lines: lines.slice(0, LOG_DIFF_LINES) }} />
      {lines.length > LOG_DIFF_LINES && <div className="log-diff-more">… {lines.length - LOG_DIFF_LINES} more lines</div>}
    </div>
  );
}

const TIMESTAMPS_KEY = "logTimestamps";

// Tool name colour by family; anything else stays muted.
const TOOL_FAMILY: Record<string, string> = {
  Read: "file",
  Edit: "edit", Write: "edit", MultiEdit: "edit", NotebookEdit: "edit",
  Bash: "shell", BashOutput: "shell", KillShell: "shell", Monitor: "shell",
  Grep: "search", Glob: "search", WebSearch: "search", WebFetch: "search", ToolSearch: "search",
  Agent: "agent", Task: "agent", SendMessage: "agent", Skill: "agent", TaskCreate: "agent", TaskUpdate: "agent",
};

// The Assistant's tools by their own names, without the prefix Claude Code gives a tool server's tools.
const toolName = (name: string) => name.replace(/^mcp__harness__/, "");

// A step box's letter: the tool's initial, and E for every kind of edit.
const toolMark = (name: string) => (TOOL_FAMILY[name] === "edit" ? "E" : toolName(name)[0]);

// An entry's content never changes under its key, so a refresh re-parses only new entries. `newest`: the log's last
// tool call, the only one whose edit shows its diff; earlier edits stay one line.
const LogEntry = memo(function LogEntry({ e, newest }: { e: Entry; newest?: boolean }) {
  switch (e.kind) {
    case "task":
    case "message": {
      const { text, names } = splitImages(e.text);
      return (
        <div className="log-message">
          <div className="log-from">{e.kind === "task" ? "Task" : "Message"}</div>
          {text && <Markdown text={text} />}
          {names.length > 0 && <div className="log-images">{names.map((n) => <AttachmentImage key={n} name={n} />)}</div>}
        </div>
      );
    }
    case "text":
      return <div className="log-text"><Markdown text={e.text} /></div>;
    case "tool":
      return (
        <div className="log-tool">
          <span className={`tool-name ${TOOL_FAMILY[e.name] ?? ""}`}>{toolName(e.name)}</span> {e.arg}
          {newest && e.diff && <LogDiff path={e.arg} hunks={e.diff} />}
        </div>
      );
    case "answered":
      return (
        <div className="log-message ask">
          {e.questions.map((q, i) => (
            <fieldset key={i}>
              <legend className="log-from">{q.header || "Question"}</legend>
              <Markdown text={q.question} />
              <p className="ask-answer">Answer: {q.answer}</p>
            </fieldset>
          ))}
        </div>
      );
    case "gap":
      return <div className="log-gap">…</div>;
  }
}, (a, b) => a.e.key === b.e.key && a.newest === b.newest);

// A research agent's task: the user's question first, then the rest of its brief.
const Question = memo(function Question({ text }: { text: string }) {
  const m = /\n\s*\n/.exec(text);
  const brief = m ? text.slice(m.index + m[0].length) : "";
  return (
    <div className="log-message">
      <Markdown text={m ? text.slice(0, m.index) : text} />
      {brief && (
        <details>
          <summary>Full brief</summary>
          <Markdown text={brief} />
        </details>
      )}
    </div>
  );
});

function Time({ iso }: { iso: string }) {
  const d = new Date(iso);
  return (
    <time className="log-time" dateTime={iso} title={d.toLocaleString()}>
      {d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" })}
    </time>
  );
}

// An agent's transcript as a log, newest at the bottom, refreshed every second.
// On a touch screen Return adds a line, as in the Conversation box, and the Send button sends.
const touch = matchMedia("(pointer: coarse)").matches;

// Set on focus so it covers every field, including ones added later; no field has to remember the setting.
document.addEventListener(
  "focusin",
  (e) => {
    const t = e.target;
    if (!(t instanceof HTMLTextAreaElement || (t instanceof HTMLInputElement && t.matches(":not([type]), [type=text], [type=search], [type=url], [type=email], [type=password]")))) return;
    t.setAttribute("autocapitalize", "off");
    if (!touch) {
      t.spellcheck = false;
      t.setAttribute("autocorrect", "off");
    }
  },
  true,
);

// `assistant`: the Assistant's page (see AssistantView), a conversation with these parts; the field stays while it has no pane.
type AssistantParts = { intro: ReactNode; notice: ReactNode; bar: ReactNode };

// A log's "Trail" switch, on until turned off, saved in the project's state under `trail:<key>` as useDraft saves
// text. Without a project (the assistant) it is kept in localStorage under the same key.
function useTrail(project: string | null, key: string): [boolean, (on: boolean) => void] {
  const k = `trail:${key}`;
  const [state, setState] = useState(() => ({ k, on: !!project || localStorage.getItem(k) !== "false" }));
  useEffect(() => {
    if (!project) return setState({ k, on: localStorage.getItem(k) !== "false" });
    let live = true;
    invoke<Record<string, unknown>>("get_project_state", { id: project })
      .then((s) => live && setState({ k, on: s[k] !== false }))
      .catch(() => {});
    return () => void (live = false);
  }, [project, k]);
  const set = (on: boolean) => {
    setState({ k, on });
    if (project) invoke("save_project_state", { id: project, state: { [k]: on ? null : false } }).catch(() => {});
    else if (on) localStorage.removeItem(k);
    else localStorage.setItem(k, "false");
  };
  return [state.k === k && state.on, set];
}

function LogView({
  sessionId,
  transcript,
  agent,
  assistant,
  conversation,
  onTerminal,
  handoff,
  terminal = false,
  onTranscript,
  itemId,
  project = null,
}: {
  sessionId: string;
  transcript: string;
  agent: LogAgent;
  assistant?: AssistantParts;
  conversation?: boolean;
  // Shows the terminal of the agent's tmux pane below the bar, in place of the transcript (`terminal` while shown);
  // `onTranscript` hides it again.
  onTerminal?: (pane: string) => Promise<void>;
  // A queue worker's or conversation's item, how its agent runs now (`json` or `terminal`) and its JSON agent's
  // folder: for moving it into a terminal and back.
  handoff?: { id: number; kind: string | null; folder: string | null };
  terminal?: boolean;
  onTranscript?: () => void;
  // The queue item the agent works on, for the Raw prompt tab; none for other agents.
  itemId?: number;
  // Where the unsent text is saved; none for the assistant.
  project?: string | null;
}) {
  const el = useRef<HTMLDivElement>(null);
  const box = useRef<HTMLTextAreaElement>(null);
  const [text, setText] = useDraft(project, `log:${sessionId}`);
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  // While "Open in terminal" or "Back to JSON" runs.
  const [switching, setSwitching] = useState(false);
  // Position in the sent messages while Up/Down recalls them (null = not recalling) and the draft to return to.
  const recall = useRef<number | null>(null);
  const draft = useRef("");
  const pictures = useImages(box);
  const [log, setLog] = useState<Entry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  // shortcut: same localStorage store as the selection.
  const [times, setTimes] = useState<boolean>(() => JSON.parse(localStorage.getItem(TIMESTAMPS_KEY) ?? "false"));
  const [trail, setTrail] = useTrail(project, `log:${sessionId}`);
  const [tab, setTab] = useState<"transcript" | "raw">("transcript");
  const shown = terminal ? "terminal" : tab;
  const [raw, setRaw] = useState<string | null>(null);
  const [rawError, setRawError] = useState<string | null>(null);
  useEffect(() => {
    if (shown !== "raw" || itemId === undefined) return;
    setRawError(null);
    invoke<string>("raw_prompt", { itemId }).then(setRaw, (e) => setRawError(String(e)));
  }, [shown, itemId]);
  const pick = (t: "transcript" | "raw") => {
    setTab(t);
    onTranscript?.();
  };

  useEffect(() => {
    // The Assistant before its first message: no transcript yet.
    if (!transcript) {
      setLog(null);
      return;
    }
    let stopped = false;
    const load = () =>
      // The pane shows a call running seconds before Claude Code writes it to the transcript.
      poll<Entry[]>("transcript_log", { sessionId, transcript, pane: agent.pane ?? null }).then(
        (l) => {
          if (!stopped) {
            setLog(l);
            setError(null);
          }
        },
        // As usePoll: the phone keeps the last log while the Mac cannot be reached.
        (e) => !stopped && e !== UNREACHABLE && setError(String(e)),
      );
    load();
    const timer = setInterval(load, 1000);
    return () => {
      stopped = true;
      clearInterval(timer);
    };
  }, [sessionId, transcript, agent.pane]);

  // A research agent's first row is its question.
  const research = agent.name.startsWith("research-") || !!assistant || !!conversation;
  // A conversation is always passed working: derive it from the log: working until the agent's text arrives.
  const working = conversation ? !!log?.length && log[log.length - 1].kind !== "text" : agent.working;
  const who = assistant ? "Meta" : "the agent";
  // Trailing on: each run of tool calls between other rows is one line of boxes; while the agent works, the newest call
  // of the log's last run is also written out under its boxes.
  const items: (Entry | Extract<Entry, { kind: "tool" }>[])[] = [];
  for (const e of log ?? []) {
    const last = items[items.length - 1];
    if (trail && e.kind === "tool" && Array.isArray(last)) last.push(e);
    else items.push(trail && e.kind === "tool" ? [e] : e);
  }
  const newestTool = log?.filter((e) => e.kind === "tool").pop()?.key;
  const tail = items[items.length - 1];
  if (working && Array.isArray(tail)) items.push(tail.pop()!);

  // Follow new lines unless the reader has scrolled up.
  const atBottom = useRef(true);
  useEffect(() => {
    if (atBottom.current && el.current) el.current.scrollTop = el.current.scrollHeight;
  }, [log]);
  // The field growing, or a phone's keyboard opening, shortens the log: keep its last line in view.
  useEffect(() => {
    const p = el.current;
    if (!p) return;
    const o = new ResizeObserver(() => atBottom.current && (p.scrollTop = p.scrollHeight));
    o.observe(p);
    return () => o.disconnect();
  }, []);
  // One row that grows with its text, up to the max-height in styles.css.
  useEffect(() => {
    const t = box.current;
    if (!t) return;
    t.style.height = "auto";
    t.style.height = `${t.scrollHeight + t.offsetHeight - t.clientHeight}px`;
  }, [text, agent.pane]);

  async function send() {
    const pane = agent.pane;
    if (!pane || (!text.trim() && !pictures.ready) || pictures.uploading || sending) return;
    setSending(true);
    setSendError(null);
    try {
      // Typed text and Enter would answer the prompt instead.
      if (agent.asked) setSendError(`Not sent: ${who} is waiting for an answer to the question above. Answer it, then send again. Your text is kept.`);
      else if (await invoke<boolean>("pane_prompting", { pane }))
        setSendError(`Not sent: ${who} is asking a question or for permission in its terminal. Answer it there, then send again. Your text is kept.`);
      else if (await confirmCold(pane)) {
        await invoke("send_to_pane", { pane, text: withImages(text, pictures.images) });
        setText("");
        recall.current = null;
        pictures.clear();
        atBottom.current = true;
        if (el.current) el.current.scrollTop = el.current.scrollHeight;
      }
    } catch (e) {
      setSendError(`Not sent: ${String(e)} Your text is kept.`);
    } finally {
      setSending(false);
    }
  }

  // Escape in the log or its message box stops the agent's task, as in its terminal. Dialogs, menus and the
  // full-window image keep their own Escape; an idle Claude Code would take Escape as editing its input.
  function interrupt(e: KeyboardEvent<HTMLDivElement>) {
    const pane = agent.pane;
    if (e.key !== "Escape" || e.defaultPrevented || e.nativeEvent.isComposing || !pane || !working) return;
    if ((e.target as Element).closest("dialog, [role=menu]")) return;
    e.preventDefault();
    setSendError(null);
    invoke("interrupt_pane", { pane }).catch((err) => setSendError(`Not stopped: ${String(err)}`));
  }

  return (
    <div
      className="pane"
      onKeyDown={interrupt}
      onClick={(e) => {
        // Not on a control, and not while text is selected, so copying log text still works.
        if (isRemote || phoneLayout.matches || !getSelection()?.isCollapsed) return;
        if (!(e.target as HTMLElement).closest("button, a, input, textarea, select, summary, [role=button], [tabindex]")) box.current?.focus();
      }}
    >
      <div className="log-bar">
        {agent.persona && <span className="persona">Persona: {agent.persona}</span>}
        {agent.model && <span className="persona">{agent.model.replace(/^claude-/, "")}</span>}
        {agent.tokens != null && <span className="persona">{Math.round(agent.tokens / 1000)}k</span>}
        {assistant?.bar}
        {handoff && onTerminal && agent.pane?.startsWith("json:") && (
          <button
            className="close"
            disabled={switching}
            title="Stop it here and go on with the same session in a terminal"
            onClick={() => {
              setSwitching(true);
              invoke<string>("open_in_terminal", { id: handoff.id })
                .then(onTerminal)
                .catch((e) => setSendError(String(e)))
                .finally(() => setSwitching(false));
            }}
          >
            Open in terminal
          </button>
        )}
        {handoff?.kind === "terminal" && handoff.folder && agent.pane && !agent.pane.startsWith("json:") && (
          <button
            className="close"
            disabled={switching}
            title="Close its terminal and go on with the same session without one"
            onClick={() => {
              setSwitching(true);
              invoke("back_to_json", { id: handoff.id })
                .then(() => onTranscript?.())
                .catch((e) => setSendError(String(e)))
                .finally(() => setSwitching(false));
            }}
          >
            Back to JSON
          </button>
        )}
        <label>
          Timestamps
          <input
            type="checkbox"
            role="switch"
            className="switch"
            checked={times}
            onChange={(e) => {
              setTimes(e.target.checked);
              localStorage.setItem(TIMESTAMPS_KEY, JSON.stringify(e.target.checked));
            }}
          />
        </label>
        <label>
          Trail
          <input type="checkbox" role="switch" className="switch" checked={trail} onChange={(e) => setTrail(e.target.checked)} />
        </label>
        {onTerminal && (
          <span className="log-tabs" role="tablist" aria-label="Agent view">
            <button role="tab" aria-selected={shown === "transcript"} onClick={() => pick("transcript")}>
              Transcript
            </button>
            <button
              role="tab"
              aria-selected={shown === "terminal"}
              disabled={!agent.pane || agent.pane.startsWith("json:")}
              title={!agent.pane ? "This agent has no tmux pane" : agent.pane.startsWith("json:") ? "This agent runs without a terminal" : undefined}
              onClick={() => agent.pane && onTerminal(agent.pane).catch((e) => setSendError(String(e)))}
            >
              Terminal
            </button>
            {itemId !== undefined && (
              <button role="tab" aria-selected={shown === "raw"} onClick={() => pick("raw")}>
                Raw prompt
              </button>
            )}
          </span>
        )}
      </div>
      {shown === "raw" && (
        <div className="log raw-prompt" tabIndex={0} aria-label="Raw prompt">
          {rawError ? <p className="error">{rawError}</p> : raw === null ? <p className="muted">Loading…</p> : (
            <CopyBox text={raw}>
              <pre>{raw}</pre>
            </CopyBox>
          )}
        </div>
      )}
      {/* Hidden, not unmounted, behind the other tabs, so the log keeps its place and the box its text. */}
      <div className="pane" hidden={shown !== "transcript"}>
        {error && <p className="error">{error}</p>}
        <div
          ref={el}
          className={times ? "log timed" : "log"}
          tabIndex={0}
          aria-label="Agent transcript"
          onScroll={(e) => {
            const p = e.currentTarget;
            atBottom.current = p.scrollHeight - p.scrollTop - p.clientHeight < 8;
          }}
        >
          {items.length
            ? items.map((e, i) => {
              if (Array.isArray(e))
                return e.length ? (
                  <div key={e[0].key} className="log-row">
                    <span className="log-steps">
                      {e.map((t) => (
                        <span key={t.key} className={`step ${TOOL_FAMILY[t.name] ?? ""}`} title={`${toolName(t.name)} ${t.arg}`}>
                          {toolMark(t.name)}
                        </span>
                      ))}
                    </span>
                  </div>
                ) : null;
              const copy =
                e.kind === "gap" ? null
                : e.kind === "tool" ? `${toolName(e.name)} ${e.arg}`
                : e.kind === "answered" ? e.questions.map((q) => `${q.question}\n${q.answer}`).join("\n\n")
                : e.text;
              return (
                <div key={e.key} className="log-row">
                  {times && e.time && <Time iso={e.time} />}
                  <CopyBox text={copy}>
                    {research && !assistant && !conversation && i === 0 && (e.kind === "task" || e.kind === "message") ? <Question text={e.text} /> : <LogEntry e={e} newest={e.key === newestTool} />}
                  </CopyBox>
                </div>
              );
            })
            : (assistant?.intro ?? "No messages yet.")}
          {agent.asked && (
            <div className="log-row">
              <AskCard key={agent.asked.time || agent.asked.questions[0]?.question} asked={agent.asked} pane={agent.pane} />
            </div>
          )}
          {working && !agent.asked && (
            <div className="log-row" aria-live="off">
              <span className="spinner" role="img" aria-label="Working" />
            </div>
          )}
        </div>
        {assistant?.notice}
        {agent.pane || assistant ? (
          <div className="log-send">
            {sendError && (
              <p id="log-send-error" className="error" role="alert">
                {sendError}
              </p>
            )}
            <ImageField state={pictures} disabled={sending} />
            <div className="log-send-row">
              <AddImageButton state={pictures} disabled={sending} />
              <textarea
                ref={box}
                rows={1}
                aria-label={`Message to ${agent.name}`}
                aria-describedby={sendError ? "log-send-error" : undefined}
                autoFocus={!!assistant}
                value={text}
                readOnly={sending}
                onChange={(e) => {
                  recall.current = null;
                  setText(e.target.value);
                }}
                onPaste={pictures.onPaste}
                onKeyDown={(e) => {
                  const up = e.key === "ArrowUp";
                  if ((up || e.key === "ArrowDown") && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey && !e.nativeEvent.isComposing) {
                    const sent = (log ?? []).flatMap((x) => (x.kind === "task" || x.kind === "message" ? [x.text] : []));
                    const at = recall.current;
                    const t = e.currentTarget;
                    const next = up ? (at ?? sent.length) - 1 : at === null ? null : at + 1;
                    const placed = up ? !text.slice(0, t.selectionStart).includes("\n") : !text.slice(t.selectionEnd).includes("\n");
                    if (next !== null && next >= 0 && placed) {
                      e.preventDefault();
                      if (at === null) draft.current = text;
                      recall.current = next < sent.length ? next : null;
                      setText(next < sent.length ? sent[next] : draft.current);
                    }
                  }
                  if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing && (!touch || e.metaKey || e.ctrlKey)) {
                    e.preventDefault();
                    send();
                  }
                }}
              />
              <button className="close" disabled={!agent.pane || (!text.trim() && !pictures.ready) || pictures.uploading || sending} onClick={send}>
                {sending ? "Sending…" : pictures.uploading ? "Uploading…" : "Send"}
              </button>
            </div>
          </div>
        ) : (
          <p className="log-send muted">
            This agent has ended.
          </p>
        )}
      </div>
    </div>
  );
}

// The Assistant's Claude Code session, as `assistant_state` returns it: `pane` is null while a choice shows in its
// terminal, and `transcript` until its first message is written.
type AssistantState = { pane: string | null; transcript: string | null; working: boolean };

// What the Assistant can do, from its tools (src-tauri/src/tools.rs), with instructions it would carry out.
const ASSISTANT_INTRO = (
  <div className="md">
    <p>
      Tell Harness what to do in your own words. It can create, rename and archive projects, add folders and GitHub
      repositories to them as contexts, make new folders inside the folders location set in Settings, add tasks to a
      project's queue and start conversations.
    </p>
    <p>For example:</p>
    <ul>
      <li>Create a project called Garden and add the repository my-name/garden to it.</li>
      <li>Add a task to Garden: fix the broken sign-in page.</li>
      <li>Make a new folder called taxes for the Taxes project.</li>
    </ul>
  </div>
);

// The Assistant's page: its Claude Code session runs hidden in tmux (`session`, once started) and shows here as a
// conversation. Its terminal (App's SessionTerminal) is shown only to answer a question there; the conversation
// stays mounted meanwhile, so typed text is kept.
function AssistantView({ session, error, onRetry, terminal, onTerminal }: {
  session: string | null;
  error: string | null;
  onRetry: () => void;
  terminal: boolean;
  onTerminal: (shown: boolean) => void;
}) {
  const el = useRef<HTMLDivElement>(null);
  const [state, setState] = useState<AssistantState | null>(null);
  useEffect(() => {
    if (!session) return;
    let stopped = false;
    // An error keeps the last state, as LogView keeps its last log.
    const load = () => poll<AssistantState | null>("assistant_state").then((s) => !stopped && setState(s), () => {});
    load();
    const timer = setInterval(load, 1000);
    return () => {
      stopped = true;
      clearInterval(timer);
    };
  }, [session]);
  useEffect(() => {
    if (!terminal) el.current?.querySelector("textarea")?.focus();
  }, [terminal]);

  const showTerminal = <button className="close" onClick={() => onTerminal(true)}>Show terminal</button>;
  const notice = error ? (
    <div className="log-send error" role="alert">
      Meta did not start: {error} <button className="close" onClick={onRetry}>Try again</button>
    </div>
  ) : !session ? (
    <p className="log-send muted" role="status">
      <span className="spinner" aria-hidden="true" /> Starting Meta…
    </p>
  ) : !state ? (
    <p className="log-send muted" role="status">
      Claude Code is starting. If it asks something first, such as whether to trust its folder or to sign in, answer
      it in the terminal. {showTerminal}
    </p>
  ) : !state.pane ? (
    <p className="log-send muted" role="status">
      Meta is waiting for an answer in its terminal: it asks before it archives a project, creates a GitHub
      repository or files a feature request, and Claude Code asks its own questions there too. Your message is kept
      until then. {showTerminal}
    </p>
  ) : null;

  return (
    <>
      {terminal && (
        <div className="log-bar">
          <button className="close" onClick={() => onTerminal(false)}>Back to conversation</button>
        </div>
      )}
      <div ref={el} className="pane" hidden={terminal}>
        <LogView
          sessionId={state?.transcript ?? ""}
          transcript={state?.transcript ?? ""}
          agent={{ name: "Meta", working: !!state?.working, pane: state?.pane ?? null }}
          assistant={{ intro: ASSISTANT_INTRO, notice, bar: session && state?.pane && !state.pane.startsWith("json:") && showTerminal }}
        />
      </div>
    </>
  );
}

export { AssistantView, LogView };
