import { memo, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "./transport";
import { baseName, type Conflict, deklonkOn, openLink, type PullRequest, QUEUE_LINK, queueConflicts, type QueueItem, useDraft, usePoll, useRefocus, workOn } from "./util";
import { AgentIcon, ExternalIcon, GitHubIcon } from "./icons";
import { highlight, lowlight, Markdown } from "./markdown";

// One pull request with its unified diff, as `pull_request_diff` returns it.
type PullRequestDiff = {
  number: number;
  title: string;
  headRefName: string;
  headRefOid: string;
  baseRefName: string;
  url: string;
  state: string;
  isDraft: boolean;
  mergeable: string;
  mergeStateStatus: string;
  // Non-null once auto-merge is on: GitHub merges the pull request when its requirements are met.
  autoMergeRequest: object | null;
  // Whether the repository allows auto-merge.
  autoMergeAllowed: boolean;
  reviewRequested: boolean;
  mine: boolean;
  createdAt: string;
  author: Person | null;
  // Null when GitHub could not be asked; `state` is null for someone asked who has not reviewed yet.
  reviewers: (Person & { state: string | null })[] | null;
  // `runs`: each check run and commit status, with the step a running GitHub Actions job is on (else its name).
  // `result` tells skipped and cancelled checks apart for their mark; missing from lists stored by an older version.
  checks: PullRequest["checks"] & { runs?: { name: string; state: "running" | "passed" | "failed"; result?: RunResult; step: string; startedAt?: string | null; completedAt?: string | null }[] };
  body: string;
  diff: string;
};

// A GitHub account (a team has a name and no login); `name` is the real name, empty or missing if it has none.
type Person = { login?: string | null; name?: string | null };
const who = (p: Person) => (p.login && p.name ? `${p.login} (${p.name})` : p.login || p.name || "");

type DiffLine = { kind: "hunk" | "add" | "del" | "ctx"; text: string; old?: number; new?: number };
type DiffFile = {
  path: string;
  from: string;
  status: "" | "added" | "deleted" | "renamed";
  binary: boolean;
  add: number;
  del: number;
  lines: DiffLine[];
  // Lines past the caps, counted but not drawn.
  left: number;
};

// shortcut: draws at most 500 lines of a file and 3000 in all, so a huge pull request cannot freeze
// the window (GitHub itself refuses diffs over 20,000 lines); page through the rest if that is needed.
const FILE_LINES = 500;
const TOTAL_LINES = 3000;

// Parsed here rather than in Rust: one string crosses from Rust, and the caps and drawing live together.
// shortcut: paths git quotes (with tabs, quotes or non-ASCII) show as git wrote them.
function parseDiff(text: string): DiffFile[] {
  const files: DiffFile[] = [];
  let f: DiffFile | undefined;
  let inHunk = false;
  let oldN = 0;
  let newN = 0;
  let drawn = 0;
  for (const l of text.split("\n")) {
    if (l.startsWith("diff --git ")) {
      const m = /^diff --git a\/(.*) b\/(.*)$/.exec(l);
      f = { path: m?.[2] ?? l, from: m?.[1] ?? l, status: "", binary: false, add: 0, del: 0, lines: [], left: 0 };
      files.push(f);
      inHunk = false;
      continue;
    }
    if (!f) continue;
    let line: DiffLine;
    if (l.startsWith("@@")) {
      const m = /^@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(l);
      oldN = Number(m?.[1] ?? 0);
      newN = Number(m?.[2] ?? 0);
      inHunk = true;
      line = { kind: "hunk", text: l };
    } else if (!inHunk) {
      // The file's header lines, before its first hunk.
      if (l.startsWith("new file")) f.status = "added";
      else if (l.startsWith("deleted file")) f.status = "deleted";
      else if (l.startsWith("rename from ")) {
        f.status = "renamed";
        f.from = l.slice(12);
      }
      else if (l.startsWith("rename to ")) f.path = l.slice(10);
      else if (l.startsWith("Binary files ") || l === "GIT binary patch") f.binary = true;
      else if (l.startsWith("--- a/")) f.from = l.slice(6);
      else if (l.startsWith("+++ b/")) f.path = l.slice(6);
      continue;
    } else if (l[0] === "+") {
      f.add++;
      line = { kind: "add", text: l, new: newN++ };
    } else if (l[0] === "-") {
      f.del++;
      line = { kind: "del", text: l, old: oldN++ };
    } else if (l[0] === " ") {
      line = { kind: "ctx", text: l, old: oldN++, new: newN++ };
    } else continue; // "\ No newline at end of file", and the empty string after the last newline.
    if (f.lines.length < FILE_LINES && drawn < TOTAL_LINES) {
      f.lines.push(line);
      drawn++;
    } else f.left++;
  }
  return files;
}

const Counts = ({ f }: { f: { add: number; del: number } }) => (
  <span className="counts">
    <span className="added">+{f.add}</span> <span className="removed">−{f.del}</span>
  </span>
);

// Drawn only while its file is open; memo on the file, which is the same object until the diff text changes,
// so a refresh never highlights again.
// shortcut: lines are highlighted one at a time, so a multi-line comment or string is coloured only on lines
// where its delimiters appear; highlight whole hunks if that matters.
const DiffBody = memo(function DiffBody({ f }: { f: Pick<DiffFile, "path" | "lines"> }) {
  const ext = /\.([^./]+)$/.exec(f.path)?.[1]?.toLowerCase();
  const lang = ext && lowlight.registered(ext) ? ext : null;
  return (
    <div className="diff-body">
      <table>
        <tbody>
          {f.lines.map((l, i) => (
            <tr key={i} className={l.kind}>
              <td className="num">{l.old}</td>
              <td className="num">{l.new}</td>
              <td className="code">
                {lang && l.kind !== "hunk" && l.text.length <= 2000 ? (
                  <>
                    {l.text[0]}
                    {highlight(lang, l.text.slice(1))}
                  </>
                ) : (
                  l.text
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
});

// A pull request's diff, one column, refreshed every 30 seconds (5 while waiting to merge), with a
// button to squash-merge it, first updating its branch with the base branch if GitHub requires that.
// `cwd` is its repository's folder; `workers` are the queue's items with a worker, so a change goes to the one kept
// for this pull request; `multi` names the repository wherever the number is shown, for a project with several folders.
// `onWorker` opens a queue worker's agent log, as the Agents list does.
function DiffView({ project, cwd, number, workers, multi, onMerged, onSent, onWorker }: { project: string; cwd: string; number: number; workers: QueueItem[]; multi: boolean; onMerged: () => void; onSent: () => void; onWorker: (id: number) => void }) {
  const ref = `${multi ? `${baseName(cwd)} ` : ""}#${number}`;
  const [merge, setMerge] = useState<"idle" | "confirm" | "updating" | "waiting" | "merging" | "merged" | "cancelling">("idle");
  // Bumped to reload the pull request at once.
  const [reload, setReload] = useState(0);
  const [fetched] = usePoll<PullRequestDiff>("pull_request_diff", cwd, true, merge === "waiting" ? 5000 : 30000, number, undefined, reload);
  // The view saved by the last fetch (src-tauri/src/db.rs `pr_views`), shown until this one's first fetch answers.
  const [saved, setSaved] = useState<PullRequestDiff | null>(null);
  useEffect(() => {
    invoke<PullRequestDiff | null>("saved_pull_request_diff", { cwd, number }).then(setSaved, () => {});
  }, [cwd, number]);
  // A failed fetch keeps the last good view on screen, with the error above it.
  const lastGood = useRef<PullRequestDiff | null>(null);
  if (fetched !== null && typeof fetched === "object") lastGood.current = fetched;
  const pr = lastGood.current ?? saved ?? fetched;
  const refreshError = typeof fetched === "string" && pr !== fetched ? fetched : null;
  // Input, output, cache read and cache write tokens of the sessions that worked on the branch (src-tauri/src/usage.rs).
  const branch = pr !== null && typeof pr === "object" ? pr.headRefName : "";
  const [tokens] = usePoll<[number, number, number, number]>("pull_request_tokens", cwd, branch !== "", 30000, undefined, branch);
  const diff = pr !== null && typeof pr === "object" ? pr.diff : "";
  // Keyed on the text, so a refresh that changed nothing keeps the same files and draws nothing new.
  const files = useMemo(() => parseDiff(diff), [diff]);
  // HTML comments come from description templates; the renderer would show them as text.
  const body = pr !== null && typeof pr === "object" ? pr.body.replace(/<!--[\s\S]*?-->/g, "").trim() : "";
  const description = useMemo(() => body && <Markdown text={body} html cwd={cwd} />, [body, cwd]);
  const [asking, setAsking] = useState(false);
  const requestButton = useRef<HTMLButtonElement>(null);
  const [opened, setOpened] = useState<Set<string>>(() => new Set());
  const [openError, setOpenError] = useState<string | null>(null);
  // The head commit before the update; until GitHub shows a newer one, the loaded state is stale.
  const [updatedFrom, setUpdatedFrom] = useState("");
  const [mergeError, setMergeError] = useState<string | null>(null);
  const [mergeNote, setMergeNote] = useState("");
  const mergeFocus = useRefocus();
  const [approve, setApprove] = useState<"idle" | "approving" | "approved">("idle");
  const [approveError, setApproveError] = useState<string | null>(null);
  const [readying, setReadying] = useState(false);
  const [scheduling, setScheduling] = useState(false);
  // The head commit conflicts were last asked to be resolved on, so one press sends one request per commit, and where it went.
  const [resolveAsked, setResolveAsked] = useState("");
  const [resolveSent, setResolveSent] = useState("");

  // Three seconds on the merged screen, then back to the session's terminal; a note (a clean-up step that failed) stays until closed.
  const merged = merge === "merged" || (pr !== null && typeof pr === "object" && pr.state === "MERGED");
  useEffect(() => {
    if (!merged || mergeNote) return;
    const timer = setTimeout(onMerged, 3000);
    return () => clearTimeout(timer);
  }, [merged, mergeNote]);

  const mergeAt = (head: string) => {
    setMerge("merging");
    setMergeError(null);
    invoke<{ reviewer: string; note: string; conflicts: Conflict[] }>("merge_pull_request", { cwd, number, head }).then(
      ({ reviewer, note, conflicts }) => {
        queueConflicts(cwd, conflicts);
        setMergeNote([reviewer, note].filter(Boolean).join(" "));
        setMerge("merged");
      },
      (e) => {
        setMergeError(String(e));
        mergeFocus.arm();
        setMerge("idle");
      },
    );
  };

  // After "Update and merge" in a repository that does not allow auto-merge: merges once GitHub
  // allows it with checks done, else stops and the view shows why. shortcut: for repositories
  // without auto-merge only, the wait lives in this view, so leaving it stops the wait and nothing
  // is merged; move it to the backend if those merges should carry on in the background.
  useEffect(() => {
    if (merge !== "waiting" || pr === null || typeof pr !== "object" || pr.headRefOid === updatedFrom) return;
    if (pr.state !== "OPEN" || pr.isDraft || pr.mergeable === "CONFLICTING" || pr.mergeStateStatus === "DIRTY") {
      setMerge("idle");
    } else if (pr.checks.state === "failed") {
      setMergeError("Checks are failing.");
      setMerge("idle");
    } else if (pr.checks.state === "pending" || pr.mergeStateStatus === "UNKNOWN") {
      // Still running or still being worked out by GitHub: the next reload decides.
    } else if (pr.mergeStateStatus === "BLOCKED" || pr.mergeStateStatus === "BEHIND") {
      // Checks are done, so this will not change by itself (a dismissed approval, or the base moved again).
      setMerge("idle");
    } else {
      mergeAt(pr.headRefOid);
    }
  }, [merge, pr]);

  // Hooks stay above the early returns below: React needs the same hooks on every render.
  const anyRunning = pr !== null && typeof pr !== "string" && (pr.checks.runs ?? []).some((r) => r.state === "running");
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!anyRunning) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [anyRunning]);

  if (pr === null) return <p className="muted">Loading…</p>;
  if (typeof pr === "string") return <p className="muted">{pr}</p>;
  if (merged)
    return (
      <p className="muted">
        This pull request was merged. {mergeNote}{" "}
        {mergeNote && (
          <button className="close" onClick={onMerged}>
            Close
          </button>
        )}
      </p>
    );
  if (pr.state !== "OPEN") return <p className="muted">This pull request is no longer open.</p>;

  const deklonk = deklonkOn(workers, pr.headRefName);
  // UNKNOWN mergeability (GitHub still computing it after a push) leaves the button enabled.
  const blocked = deklonk
    ? "Waiting for its deklonk ticket"
    : pr.isDraft
      ? "Draft"
      : pr.mergeable === "CONFLICTING" || pr.mergeStateStatus === "DIRTY"
        ? "Has conflicts"
        : pr.mergeStateStatus === "BLOCKED"
          ? "Blocked by branch rules"
          : null;
  const context = `In pull request ${ref} (${pr.title}, branch ${pr.headRefName})`;
  // To the worker kept for this pull request while its checks run, else a new item at the front of the queue.
  const holder = workers.find((w) => w.state === "checks" && w.branch === pr.headRefName && w.worker_pane);
  const request = (instruction: string, kind = "change") =>
    holder
      ? invoke("send_to_pane", { pane: holder.worker_pane, text: `${context}: ${instruction}` }).then(() => "Sent to the agent working on it.")
      : invoke<string>("add_finishing_item", {
          cwd,
          kind,
          number,
          title: pr.title,
          branch: pr.headRefName,
          note: kind === "change" ? instruction : "",
        }).then((r) =>
          r === "started"
            ? "Started the existing conflict item."
            : r === "skipped"
              ? "An agent is already resolving its conflicts."
              : "Added to the front of the queue.",
        );
  const busy = workOn(workers, pr.headRefName);
  const runs = (pr.checks.runs ?? []).filter((r) => r.result !== "skipped");
  // First start to last finish, or to now while a run is going; null before any run has started.
  const starts = runs.flatMap((r) => (r.startedAt ? [Date.parse(r.startedAt)] : []));
  const ends = runs.flatMap((r) => (r.completedAt ? [Date.parse(r.completedAt)] : []));
  const secs = starts.length ? Math.max(0, Math.round(((anyRunning ? now : Math.max(...ends, ...starts)) - Math.min(...starts)) / 1000)) : null;
  const elapsed = secs === null ? "" : `${secs >= 3600 ? `${Math.floor(secs / 3600)}:` : ""}${String(Math.floor((secs % 3600) / 60)).padStart(secs >= 3600 ? 2 : 1, "0")}:${String(secs % 60).padStart(2, "0")}`;
  const checksNote =
    pr.checks.state === "failed" ? " Checks are failing." : pr.checks.state === "pending" ? " Checks are still running." : "";
  const cancel = () => {
    mergeFocus.arm();
    setMerge("idle");
  };
  // Branch rules that require the branch to be up to date with the base make GitHub refuse the merge until it is.
  const behind = pr.mergeStateStatus === "BEHIND";
  // GitHub's auto-merge waits only on a base branch rule's requirements (BLOCKED); without one, `gh` merges at once.
  // A branch that is behind gets auto-merge from "Update and merge".
  const canAutoMerge = pr.autoMergeAllowed && blocked === "Blocked by branch rules" && pr.checks.state === "pending";
  const updateAndMerge = () => {
    setMerge("updating");
    setMergeError(null);
    setUpdatedFrom(pr.headRefOid);
    invoke<{ state: "merged" | "scheduled" | "wait"; note?: string; conflicts?: Conflict[] }>("update_and_merge", { cwd, number, head: pr.headRefOid }).then(
      (r) => {
        if (r.state === "merged") {
          queueConflicts(cwd, r.conflicts);
          setMergeNote(r.note ?? "");
          setMerge("merged");
        } else if (r.state === "wait") {
          setMerge("waiting");
        } else {
          setMerge("idle");
          setReload((n) => n + 1);
        }
      },
      (e) => {
        setMergeError(String(e));
        mergeFocus.arm();
        setMerge("idle");
      },
    );
  };

  const toggle = (path: string) =>
    setOpened((s) => {
      const next = new Set(s);
      if (!next.delete(path)) next.add(path);
      return next;
    });

  return (
    <div className="pane">
      <div className="diff" tabIndex={0} aria-label={`Changes in pull request ${ref}`}>
        <header className="diff-head pr-head">
          <h2>
            {ref} {pr.title}
          </h2>
          <div className="actions">
            {pr.autoMergeRequest ? (
              <>
                <span className="muted" role="status">
                  GitHub will merge this when its checks pass.
                </span>
                <button
                  disabled={merge === "cancelling"}
                  onClick={() => {
                    setMerge("cancelling");
                    setMergeError(null);
                    invoke("disable_auto_merge", { cwd, number })
                      .catch((e) => setMergeError(String(e)))
                      .finally(() => {
                        setMerge("idle");
                        setReload((n) => n + 1);
                      });
                  }}
                >
                  Cancel
                </button>
              </>
            ) : merge === "idle" ? (
              <>
                <button ref={mergeFocus.ref} className="primary" disabled={blocked !== null} onClick={() => setMerge("confirm")}>
                  {behind ? "Update and merge" : "Merge"}
                </button>
                {canAutoMerge && (
                  <button
                    disabled={scheduling}
                    onClick={() => {
                      setScheduling(true);
                      setMergeError(null);
                      invoke("enable_auto_merge", { cwd, number, head: pr.headRefOid })
                        .catch((e) => setMergeError(String(e)))
                        .finally(() => {
                          setScheduling(false);
                          setReload((n) => n + 1);
                        });
                    }}
                  >
                    {scheduling ? "Turning on auto-merge…" : "Merge when checks pass"}
                  </button>
                )}
                {behind && (
                  <button
                    onClick={() => {
                      // "updating" hides both buttons until this returns.
                      setMerge("updating");
                      setMergeError(null);
                      invoke("update_pull_request_branch", { cwd, number })
                        .catch((e) => setMergeError(String(e)))
                        .finally(() => {
                          setMerge("idle");
                          setReload((n) => n + 1);
                        });
                    }}
                  >
                    Update branch
                  </button>
                )}
                {pr.isDraft && (
                  <button
                    disabled={readying}
                    onClick={() => {
                      setReadying(true);
                      setMergeError(null);
                      invoke("ready_pull_request", { cwd, number })
                        .catch((e) => setMergeError(String(e)))
                        .finally(() => {
                          setReadying(false);
                          setReload((n) => n + 1);
                        });
                    }}
                  >
                    {readying ? "Marking ready…" : "Ready for review"}
                  </button>
                )}
                {blocked && <span className="muted">{blocked}</span>}
                {deklonk && (
                  <button className="open" onClick={() => openLink(`${QUEUE_LINK}${deklonk}`)}>
                    Open #{deklonk}
                  </button>
                )}
                {blocked === "Has conflicts" && (
                  <button
                    className="open"
                    disabled={resolveAsked === pr.headRefOid}
                    onClick={() => {
                      setResolveAsked(pr.headRefOid);
                      setMergeError(null);
                      request("Resolve conflicts.", "conflict")
                        .then(setResolveSent)
                        .catch((e) => {
                          setMergeError(String(e));
                          setResolveAsked("");
                        });
                    }}
                  >
                    Resolve conflicts
                  </button>
                )}
                {blocked === "Has conflicts" && resolveAsked === pr.headRefOid && (
                  <span className="muted" role="status">
                    {resolveSent}
                  </span>
                )}
              </>
            ) : merge === "updating" || merge === "waiting" ? (
              <span className="muted" role="status">
                {merge === "updating" || pr.headRefOid === updatedFrom ? "Updating the branch…" : "Waiting for checks…"}
              </span>
            ) : (
              <div
                className="confirm"
                onKeyDown={(e) => {
                  if (e.key === "Escape" && merge === "confirm") cancel();
                }}
              >
                {checksNote && <span>{checksNote}</span>}
                <button className="primary" disabled={merge === "merging"} onClick={behind ? updateAndMerge : () => mergeAt(pr.headRefOid)}>
                  {merge === "merging" ? "Merging…" : behind ? "Update, then squash and merge" : `Squash and merge into ${pr.baseRefName}`}
                </button>
                <button autoFocus disabled={merge === "merging"} onClick={cancel}>
                  Cancel
                </button>
              </div>
            )}
            {/* Without a request, offer to add yourself first; GitHub refuses reviews of your own pull request. */}
            {(pr.reviewRequested || !pr.mine) &&
              (approve === "approved" ? (
                <span className="muted">Approved</span>
              ) : (
                <button
                  className="open"
                  disabled={approve === "approving"}
                  onClick={() => {
                    setApprove("approving");
                    setApproveError(null);
                    invoke(pr.reviewRequested ? "approve_pull_request" : "add_reviewer_and_approve", { cwd, number }).then(
                      () => setApprove("approved"),
                      (e) => {
                        setApproveError(String(e));
                        setApprove("idle");
                      },
                    );
                  }}
                >
                  {approve === "approving" ? "Approving…" : pr.reviewRequested ? "LGTM" : "Add me as reviewer and LGTM"}
                </button>
              ))}
            <button
              className="open github"
              onClick={() =>
                invoke("open_pull_request", { cwd, number }).then(() => setOpenError(null), (e) => setOpenError(String(e)))
              }
              aria-label="Open on GitHub"
              title="Open on GitHub"
            >
              <GitHubIcon />
              <ExternalIcon />
            </button>
            <button ref={requestButton} className="open" onClick={() => setAsking(true)}>
              Request changes
            </button>
          </div>
          {mergeError && <p className="error">{mergeError}</p>}
          {approveError && <p className="error">{approveError}</p>}
          {openError && <p className="error">{openError}</p>}
          {refreshError && <p className="error">Could not refresh this pull request: {refreshError}</p>}
          <div className="pr-meta">
            <div className="pr-facts">
              {pr.url.match(/^https:\/\/github\.com\/([\w.-]+\/[\w.-]+)\/pull\//)?.slice(1).map((repo) => (
                <span key={repo}>
                  <span className="muted">Repository</span> {repo}
                </span>
              ))}
              <span>
                <span className="muted">Branch</span> <code className="pr-branch">{pr.baseRefName}</code> <span aria-label="from">←</span> <code className="pr-branch">{pr.headRefName}</code>
              </span>
              <span>
                {files.length} {files.length === 1 ? "file" : "files"} changed{" "}
                <Counts f={{ add: files.reduce((n, f) => n + f.add, 0), del: files.reduce((n, f) => n + f.del, 0) }} />
              </span>
              <span>
                <span className="muted">Opened</span>{" "}
                <time dateTime={pr.createdAt}>{new Date(pr.createdAt).toLocaleDateString(undefined, { dateStyle: "medium" })}</time>
                {pr.author && <span className="muted"> by</span>}
                {pr.author && ` ${who(pr.author)}`}
              </span>
              {Array.isArray(tokens) &&
                tokens.some((t) => t > 0) &&
                (() => {
                  const n = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 }).format;
                  // Price weights as in `assistant_tokens` in src-tauri/src/usage.rs.
                  const estimate = tokens[0] + 5 * tokens[1] + 0.1 * tokens[2] + 1.25 * tokens[3];
                  return (
                    <span
                      className="pr-tokens"
                      title={`${n(tokens.reduce((a, b) => a + b, 0))} tokens: ${["input", "output", "cache read", "cache write"].map((l, i) => `${n(tokens[i])} ${l}`).join(" · ")}\n\nTokens used by the Claude sessions that worked on this branch. The estimate weights each kind of token by its price against input: cache reads count a tenth, cache writes 1.25 times and output 5 times.`}
                    >
                      <span className="muted">Tokens</span> ~{n(estimate)} estimated
                    </span>
                  );
                })()}
              {pr.reviewers &&
                (pr.reviewers.length === 0 ? (
                  <span className="muted">No reviewers</span>
                ) : (
                  <span>
                    <span className="muted">Reviewers</span>
                    {pr.reviewers.filter(who).map((r) => (
                      <span key={who(r)} className="pr-reviewer">
                        {who(r)} <span className="muted">{r.state ? r.state.toLowerCase().replace("_", " ") : "asked"}</span>
                      </span>
                    ))}
                  </span>
                ))}
            </div>
            {busy.map((w) => (
              <div key={`worker-${w.item}`} className="muted busy-row">
                <button
                  className="busy-icon"
                  aria-label="Open the queue worker's log"
                  title={w.name}
                  onClick={() => onWorker(w.item)}
                >
                  <AgentIcon />
                </button>
                {w.working ? (
                  <span className="spinner" role="img" aria-label="Working" />
                ) : (
                  <span className="hourglass" role="img" aria-label="Waiting">⏳</span>
                )}
                {w.text && <span>{w.text}</span>}
              </div>
            ))}
            {runs.length > 0 && (
              <div className="muted busy-row checks-row">
                {elapsed && <span className="checks-timer">{elapsed}</span>}
                <span className="busy-icon" role="img" aria-label="GitHub checks" title="GitHub checks">
                  <GitHubIcon />
                </span>
                {runs.map((r, i) => (
                  <span key={`${i} ${r.name}`} className="check-run">
                    <RunMark name={r.name} result={r.result ?? r.state} />
                    {r.state === "running" ? r.step : r.name}
                  </span>
                ))}
              </div>
            )}
            {pr.checks.state === "failed" && runs.length === 0 && (
              <div className="muted">
                <ChecksMark checks={pr.checks} conflict={false} gap={false} /> Checks failed: {pr.checks.failing.join(", ")}
              </div>
            )}
          </div>
        </header>
        {description && <div className="pr-description">{description}</div>}
        {files.length === 0 && <p className="muted diff-note">This pull request changes no files.</p>}
        {files.map((f) => {
          const open = opened.has(f.path);
          return (
            <section key={f.path} className="diff-file">
              <h3>
                <button aria-expanded={open} onClick={() => toggle(f.path)}>
                  <span aria-hidden="true">{open ? "▾" : "▸"}</span>
                  <span className="label">{f.status === "renamed" ? `${f.from} → ${f.path}` : f.path}</span>
                  {f.status && <span className="status">{f.status}</span>}
                  <Counts f={f} />
                </button>
              </h3>
              {open &&
                (f.binary ? (
                  <p className="muted diff-note">Binary file, not shown.</p>
                ) : f.lines.length === 0 && f.left === 0 ? (
                  <p className="muted diff-note">No changes to the text.</p>
                ) : (
                  <>
                    {f.lines.length > 0 && <DiffBody f={f} />}
                    {f.left > 0 && <p className="muted diff-note">{f.left} more lines not shown.</p>}
                  </>
                ))}
            </section>
          );
        })}
      </div>
      {asking && (
        <RequestDialog
          project={project}
          draft={`request:${cwd}#${number}`}
          label={`What should change in pull request ${ref}?`}
          note={holder ? "Sent to the agent working on this pull request." : "Added to the front of the project's queue."}
          onSend={request}
          onSent={onSent}
          onClose={() => {
            setAsking(false);
            requestButton.current?.focus();
          }}
        />
      )}
    </div>
  );
}

function ChecksMark({ checks, conflict, gap, locked = false }: { checks: PullRequest["checks"]; conflict: boolean; gap: boolean; locked?: boolean }) {
  if (conflict) {
    const label = checks.state === "failed" ? `Has conflicts. Checks failed: ${checks.failing.join(", ")}` : "Has conflicts";
    return (
      <svg className="mark failed" viewBox="0 0 12 12" role="img" aria-label="Has conflicts" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
        <title>{label}</title>
        <path d="M6 1.5L11 10.5H1zM6 5v2.3M6 9h0" />
      </svg>
    );
  }
  if (checks.state === "pending")
    return <span className="spinner" role="img" aria-label="Checks running" title="Checks running" />;
  if (checks.state === "none") return gap ? <span className="mark" /> : null;
  const passed = checks.state === "passed";
  const label = passed ? "Checks passed" : `Checks failed: ${checks.failing.join(", ")}`;
  const mark = (
    <svg
      className={passed ? "mark passed" : "mark failed"}
      viewBox="0 0 12 12"
      role="img"
      aria-label={passed ? "Checks passed" : "Checks failed"}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <title>{label}</title>
      {passed ? <path d="M2 6.5l2.8 2.8L10 3" /> : <path d="M6 1.5L11 10.5H1zM6 5v2.3M6 9h0" />}
    </svg>
  );
  if (!(passed && locked)) return mark;
  const lockLabel = "Checks passed. Merge blocked by a required review or branch rule";
  return (
    <svg className="mark passed" viewBox="0 0 12 12" role="img" aria-label={lockLabel} fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
      <title>{lockLabel}</title>
      <path d="M1.5 5.5h9v5.5h-9zM3.5 5.5V3.5a2.5 2.5 0 0 1 5 0v2M4 8.3l1.4 1.4L8 7" />
    </svg>
  );
}

type RunResult = "running" | "passed" | "failed" | "skipped" | "cancelled";

// One check's mark on the pull request page, labelled with the check's name and result.
function RunMark({ name, result }: { name: string; result: RunResult }) {
  const label = `${name}: ${result}`;
  if (result === "running") return <span className="spinner" role="img" aria-label={label} title={label} />;
  const path = {
    passed: "M2 6.5l2.8 2.8L10 3",
    failed: "M6 1.5L11 10.5H1zM6 5v2.3M6 9h0",
    cancelled: "M3 3l6 6M9 3l-6 6",
    skipped: "M6 1.5a4.5 4.5 0 1 0 0 9a4.5 4.5 0 1 0 0-9M2.8 9.2l6.4-6.4",
  }[result];
  return (
    <svg className={`mark ${result}`} viewBox="0 0 12 12" role="img" aria-label={label} fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
      <title>{label}</title>
      <path d={path} />
    </svg>
  );
}

// Asks what should change and hands it to `onSend`; `note` says where it goes.
function RequestDialog({
  project,
  draft,
  label,
  note,
  onSend,
  onSent,
  onClose,
}: {
  // Where the unsent text is saved: one per pull request or file of the project.
  project: string;
  draft: string;
  label: string;
  note: string;
  onSend: (instruction: string) => Promise<unknown>;
  onSent: () => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [text, setText] = useDraft(project, draft);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const instruction = text.trim();

  // showModal focuses the textarea, the first control.
  useEffect(() => dialog.current?.showModal(), []);

  async function send() {
    if (!instruction || sending) return;
    setSending(true);
    try {
      await onSend(instruction);
      setText("");
      onSent();
      dialog.current?.close();
    } catch (e) {
      setError(String(e));
      setSending(false);
    }
  }

  return (
    <dialog
      ref={dialog}
      className="connect settings request"
      aria-labelledby="request-title"
      onClose={onClose}
    >
      <h2 id="request-title">{label}</h2>
      <p className="muted">{note}</p>
      <textarea aria-labelledby="request-title" value={text} onChange={(e) => setText(e.target.value)} />
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        <button className="close" onClick={() => dialog.current?.close()}>
          Cancel
        </button>
        <button className="close" disabled={!instruction || sending} data-primary onClick={send}>
          {sending ? "Sending…" : "Send"}
        </button>
      </div>
    </dialog>
  );
}

export { ChecksMark, DiffBody, DiffView, RequestDialog };
export type { DiffLine };
