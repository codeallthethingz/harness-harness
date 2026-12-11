import { useEffect, useRef, useState } from "react";
import { invoke, isRemote, shown, UNREACHABLE } from "./transport";
import { flushSync } from "react-dom";

type Project = {
  id: string;
  name: string;
  archived: boolean;
  created_at: string;
  updated_at: string;
  session_ids: string[];
  folders: Folder[];
  // Files the user added under Important files, in the order added.
  files: string[];
  // Cloud sessions the app started, each with its folder and tmux session (they may have ended).
  cloud_sessions: Folder[];
  // The saved Claude account its sessions start under while Automatic is off; null for the main login.
  account: string | null;
  // On Automatic: its own switch in the project menu if flipped, else the one in Settings.
  automatic: boolean;
  // Its workers start with the Production rules; the 💪 on the project heading.
  production: boolean;
  // Its estimated percent of its Claude account's 5-hour and weekly limits; null when it has used none.
  usage: [number, number] | null;
  // Items waiting in its queue: triaging or queued.
  queue: number;
};

// A folder added to a project, with the tmux session an older version of the app last started in it (it may have ended).
type Folder = { path: string; tmux_session: string | null };

// A Claude Code session on this computer with Remote Control on, or one of the app's cloud sessions.
type Session = {
  pid: number;
  // Null for a cloud session, which runs without Remote Control.
  bridgeSessionId: string | null;
  name: string | null;
  cwd: string;
  working: boolean;
  // Waiting on the user: an unanswered AskUserQuestion, or an idle reply ending in a question.
  asking: boolean;
  asked?: Asked | null;
  sessionId: string | null;
  // The tmux session Claude Code runs in, or null when it is not inside tmux.
  tmuxSession: string | null;
  // Claude Code's own tmux pane (`%<number>`), where "Request changes" types; null outside tmux.
  tmuxPane: string | null;
  fable: boolean;
  cold?: Cold | null;
};

// Set when a session has been idle longer than its prompt cache lasts (an hour) with more than 100,000 tokens of
// context: its next message re-sends all of them at the price of writing the cache again.
type Cold = { minutes: number; tokens: number };

// An unanswered AskUserQuestion (sessions.rs `Asked`): when it was asked, and its questions with their choices.
// `screen`: a dialog Claude Code shows in its terminal instead, with one question and no time.
type Asked = {
  time: string;
  questions: { question: string; header: string; options: { label: string; description: string }[]; multiSelect: boolean }[];
  screen?: boolean;
};

// A line under a project: the project itself (`project`), which holds its folders, workers and pull requests; a
// session an older version of the app started in one of its folders (`old`), while it runs; a running cloud session
// (`cloud`), or a hand-linked session. `tmux` is the tmux session its terminal attaches to, if one is running. `cwds`
// are the folders whose pull requests stand for the row.
type Row = { key: string; project?: true; old?: Folder; cloud?: Folder; session?: Session; tmux: string | null; cwds: string[] };

// What the main area shows: a row (by its key), or one of
// the pull requests of the repository at the folder `cwd` by number, or one of the Markdown files
// of the folder `cwd`. `file` is an important file's absolute path and `label` its row label.
// `tree`: `file` was picked in a file tree in the session panel, so it is read with read_file, not read_markdown.
// `metrics`: the selected project's Metrics, shown in place of the queue.
type View = { session: string; pr?: number; cwd?: string; file?: string; tree?: boolean; artifact?: string; label?: string; metrics?: boolean };

const baseName = (path: string) => path.split("/").pop() || path;

// An xterm in `el` that refits whenever `el` changes size, including when it is unhidden.
// The address agents write a queue item's number as (queue.rs QUEUE_LINK); http(s), since xterm drops other schemes.
const QUEUE_LINK = "https://harness.invalid/queue/";
const QUEUE_LINK_EVENT = "harness-queue-link";
// A link clicked outside App: a queue item link goes to App, which opens the item's brief; anything else opens in the
// browser.
function openLink(url: string) {
  if (url.startsWith(QUEUE_LINK)) dispatchEvent(new CustomEvent(QUEUE_LINK_EVENT, { detail: url }));
  else invoke("open_url", { url }).catch(() => {});
}

// What `setup_check` returns: each thing Harness needs on the Mac, and whether some of it was installed after the app
// started, so the app can run it only after a restart.
type SetupCheck = { items: { name: string; found: boolean }[]; restart: boolean };

// `box`: the message field, given the focus back once images are added, so the user goes on typing.
// Text typed in a box, saved in the project's state under `draft:<key>` until sent, so a restart or another device
// opening the project shows it. Without a project (the assistant) it is kept only while the box is open.
function useDraft(project: string | null, key: string): [string, (text: string) => void] {
  const [draft, setDraft] = useState({ key, text: "" });
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => {
    if (!project) return;
    let live = true;
    invoke<Record<string, unknown>>("get_project_state", { id: project })
      .then((s) => {
        const t = s[`draft:${key}`];
        // Text typed before the saved draft arrived is kept.
        if (live && typeof t === "string") setDraft((d) => (d.key === key && d.text ? d : { key, text: t }));
      })
      .catch(() => {});
    return () => void (live = false);
  }, [project, key]);
  // A component that stays mounted while its key changes shows the new key's draft once it loads.
  const text = draft.key === key ? draft.text : "";
  const setText = (t: string) => {
    setDraft({ key, text: t });
    if (!project) return;
    window.clearTimeout(timer.current);
    const save = () => invoke("save_project_state", { id: project, state: { [`draft:${key}`]: t || null } }).catch(() => {});
    // Typing saves once it pauses; clearing the box after a send saves at once.
    if (t) timer.current = window.setTimeout(save, 500);
    else save();
  };
  return [text, setText];
}

// Keys of what can turn blue: a session row, a queue item, a queue worker's row under Agents, a pull
// request row (`row` is a Row's key).
// `soleTarget` in App reads the session, item and worker keys back by splitting on the newlines.
const unreadKey = {
  session: (row: string) => `s\n${row}`,
  item: (id: number) => `q\n${id}`,
  worker: (id: number) => `w\n${id}`,
  pr: (cwd: string, number: number) => `pr\n${cwd}\n${number}`,
};

type Repo = { worktrees: { path: string; branch: string | null }[]; branches: { name: string }[] };

// The queue workers whose item is on `branch`, whatever slot of the pool holds it. "checks" too: once its pull request opens, the worker is kept on it while the checks run, as the
// Agents list shows. Not a deklonk item whose worker closed: it waits for its pull request to merge, which is not busy.
const workersOn = (workers: QueueItem[], branch: string) =>
  workers.filter((i) => ["working", "checks"].includes(i.state) && i.branch === branch && !(i.kind === "deklonk" && i.state === "checks" && !i.worker_pane));
// The deklonk item the pull request on `branch` waits for before it may merge (queue.rs `check_pr`).
const deklonkOn = (workers: QueueItem[], branch: string) => workersOn(workers, branch).find((i) => i.deklonk)?.deklonk ?? null;

// One row for each queue worker working on a pull request's branch: who (`item` is its item id) and `text`, what it is doing.
type Work = { name: string; text: string; item: number; working: boolean };
const workOn = (workers: QueueItem[], branch: string): Work[] =>
  workersOn(workers, branch).filter((i) => i.worker_pane).map((i) => ({ name: itemTitle(i), text: i.step ?? "", item: i.id, working: !!i.agent_working }));

// Each repository's working trees as the open session panel last polled them, so the project's ready count can tell
// which pull requests are on a working tree without polling git a second time.
let worktreesOf: Record<string, Repo["worktrees"]> = {};
function setWorktrees(cwd: string, worktrees: Repo["worktrees"]) {
  worktreesOf = { ...worktreesOf, [cwd]: worktrees };
}
type PullRequest = {
  number: number;
  title: string;
  headRefName: string;
  // Missing from lists stored by an older version of the app.
  baseRefName?: string;
  // Both missing from lists stored by an older version of the app.
  headRefOid?: string;
  // Whether I opened it.
  mine?: boolean;
  url: string;
  // `running` names every check still running, even when `state` is "failed"; missing from lists
  // stored by an older version of the app.
  checks: { state: "pending" | "passed" | "failed" | "none"; failing: string[]; running?: string[] };
  // Missing from lists stored by an older version of the app; counted as involved until the first fetch.
  involved?: boolean;
  // Whether a review is asked of me or I have reviewed it; missing like `involved`, then no icon shows.
  reviewer?: boolean;
  // Both missing from lists stored by an older version of the app. mergeable: MERGEABLE, CONFLICTING or UNKNOWN.
  isDraft?: boolean;
  mergeable?: string;
  // BLOCKED once checks pass means a required review or branch rule; missing from older lists.
  mergeStateStatus?: string;
};

// Calls `cmd` for `cwd` now, then again `ms` after each answer while `open`, so calls never overlap
// and answer in order. Holds null until the first answer, then the result or the error message;
// keeps the last answer while closed, so the panel slides shut and reopens with it.
// Also returns how many calls have started and whether one is in flight, for a heading.
function usePoll<T>(cmd: string, cwd: string, open: boolean, ms: number, number?: number, path?: string, reload = 0, id?: string) {
  const [result, setResult] = useState<T | string | null>(null);
  const [fetches, setFetches] = useState(0);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!open) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const load = () => {
      setFetches((n) => n + 1);
      setBusy(true);
      shown()
        .then(() => invoke<T>(cmd, { cwd, number, path, id }))
        // The phone lost the Mac: keep the last answer, as the bar at the top says so.
        .then((r) => !stopped && setResult(r), (e) => !stopped && e !== UNREACHABLE && setResult(String(e)))
        .then(() => {
          if (stopped) return;
          setBusy(false);
          timer = setTimeout(load, ms);
        });
    };
    load();
    return () => {
      stopped = true;
      clearTimeout(timer);
      setBusy(false);
    };
  }, [cmd, cwd, open, ms, number, path, reload, id]);
  return [result, fetches, busy] as const;
}

// Panel groups whose contents are hidden, as `<project id>/<group name>`, shared by every session panel of
// the project. `<project id>/` marks a project whose groups were set up (see seedCollapsed), and "/" that
// the plain names an older version kept for every project were copied to each project.
// Kept only in the database's settings table, so the Mac's window and the phone show the same groups shut.
let collapsed: string[] = [];
const collapsedListeners = new Set<() => void>();
// The last failed load or save, shown above the project list until the next save works.
let collapsedError: string | null = null;
function setCollapsedError(e: string | null) {
  collapsedError = e;
  collapsedListeners.forEach((l) => l());
}
function setCollapsed(next: string[]) {
  collapsed = next;
  collapsedListeners.forEach((l) => l());
}
function saveCollapsed() {
  invoke("save_collapsed_groups", { groups: collapsed }).then(
    () => collapsedError && setCollapsedError(null),
    (e) => setCollapsedError(`Could not save which groups are collapsed: ${e}`),
  );
}
const collapsedReady = invoke<string[] | null>("get_collapsed_groups").then(
  (saved) => {
    // An older version named the Agents group "Sub-agents"; the next save stores the new name.
    if (saved) setCollapsed(saved.map((n) => n.replace(/(^|\/)Sub-agents$/, "$1Agents")));
    return true;
  },
  (e) => {
    setCollapsedError(`Could not load which groups are collapsed: ${e}`);
    return false;
  },
);
// Waits for the database's list, so a click before it answers cannot save a list missing the saved entries.
async function toggleCollapsed(name: string) {
  if (!(await collapsedReady)) return;
  const change = () => setCollapsed(collapsed.includes(name) ? collapsed.filter((n) => n !== name) : [...collapsed, name]);
  // Working tree rows move between their group and their agents; the shared view-transition-name animates the move.
  if (name.endsWith("/Working trees") && document.startViewTransition) document.startViewTransition(() => flushSync(change));
  else change();
  saveCollapsed();
}
// A new project shows its Pull requests, Agents and Contexts; its other groups start collapsed.
const NEW_PROJECT_SHUT = ["Important files", "Artifacts", "Branches", "Working trees"];
// Sets up the groups of projects not seen before: the first time, every project keeps the names an older version
// shared between projects; after that, a project is new and gets NEW_PROJECT_SHUT.
// shortcut: a deleted project's entries stay (a few dozen bytes each); prune them if that grows.
async function seedCollapsed(ids: string[]) {
  if (!(await collapsedReady)) return;
  const migrated = collapsed.includes("/");
  const fresh = ids.filter((id) => !collapsed.includes(`${id}/`));
  if (migrated && !fresh.length) return;
  const names = migrated
    ? NEW_PROJECT_SHUT
    : collapsed.filter((n) => !n.includes("/")).map((n) => (n === "Folders" ? "Contexts" : n));
  setCollapsed([
    ...collapsed.filter((n) => n.includes("/")),
    ...(migrated ? [] : ["/"]),
    ...fresh.flatMap((id) => [`${id}/`, ...names.map((n) => `${id}/${n}`)]),
  ]);
  saveCollapsed();
}
function subscribeCollapsed(l: () => void) {
  collapsedListeners.add(l);
  return () => collapsedListeners.delete(l);
}

// The last pull request list per folder, so a panel shows it at once, also after a restart.
// Stored lists of another shape (an older version of the app) are dropped, as is unreadable data.
// shortcut: a folder that no longer exists keeps its entry (a few hundred bytes); prune if that grows.
const PR_CACHE_KEY = "pullRequests";
const prCache = new Map<string, PullRequest[]>(
  (() => {
    try {
      const v = JSON.parse(localStorage.getItem(PR_CACHE_KEY) ?? "{}");
      const ok = (p: any) => typeof p?.number === "number" && typeof p.checks?.state === "string" && Array.isArray(p.checks.failing);
      return Object.entries(v ?? {}).filter((e): e is [string, PullRequest[]] => Array.isArray(e[1]) && e[1].every(ok));
    } catch {
      return [];
    }
  })(),
);

// The open pull requests a merge's clean-up found in conflict with their base branch (git.rs `update_open`); the others
// it updated itself.
type Conflict = { number: number; title: string; headRefName: string; baseRefName: string };

// An item at the front of the queue for each conflicting pull request, to merge the base branch in and resolve it.
const queueConflicts = (cwd: string, conflicts: Conflict[] | undefined) => {
  for (const c of conflicts ?? [])
    void invoke("add_finishing_item", { cwd, kind: "conflict", number: c.number, title: c.title, branch: c.headRefName, note: "" }).catch(() => {});
};

// The idle sessions of the last sessions poll, by pane, so every send button can warn without new props.
let coldPanes = new Map<string, Cold>();
function noteCold(sessions: Session[]) {
  coldPanes = new Map(
    sessions.flatMap((s) => (s.tmuxPane && s.cold ? [[s.tmuxPane, s.cold] as const] : [])),
  );
}
function coldNote({ minutes, tokens }: Cold) {
  const idle = minutes < 48 * 60 ? `${Math.floor(minutes / 60)} h` : `${Math.floor(minutes / (24 * 60))} days`;
  return `Idle ${idle}; the next message re-sends about ${(Math.round(tokens / 10000) * 10000).toLocaleString("en-US")} tokens.`;
}
// The warning before a send to an idle session with a large context, shown by ColdDialog; one at a time.
let coldAsk: { id: number; cold: Cold; answer: (send: boolean) => void } | null = null;
let coldAsks = 0;
const coldListeners = new Set<() => void>();
// Resolves true to send: at once when the pane is not idle, else once the user chooses.
function confirmCold(pane: string | null | undefined): Promise<boolean> {
  const cold = pane ? coldPanes.get(pane) : undefined;
  if (!cold) return Promise.resolve(true);
  coldAsk?.answer(false);
  return new Promise((resolve) => {
    coldAsk = {
      id: ++coldAsks,
      cold,
      answer: (send) => {
        coldAsk = null;
        coldListeners.forEach((l) => l());
        resolve(send);
      },
    };
    coldListeners.forEach((l) => l());
  });
}


// Checks passed (or the repository has none), not a draft, no conflict with the default branch, and no queue worker working on it.
// Running checks, failed checks, a conflict, a draft or a worker on it end it: there is nothing to act on.
// notify.rs `ready_to_merge` mirrors this.
const readyToMerge = (p: PullRequest, workers: QueueItem[]) =>
  !(p.checks.state === "failed" || p.checks.state === "pending" || p.isDraft || p.mergeable === "CONFLICTING" || workersOn(workers, p.headRefName).length > 0);

function useRefocus() {
  const armed = useRef(false);
  return {
    arm: () => {
      armed.current = true;
    },
    ref: (el: HTMLElement | null) => {
      if (el && armed.current) {
        armed.current = false;
        // Only when focus was lost with the closed field, not when a click moved it somewhere else.
        if (!document.activeElement || document.activeElement === document.body) el.focus();
      }
    },
  };
}

// An agent type queue workers and conversations run as (see personas.rs). tools: comma-separated, empty for all.
type Persona = { name: string; description: string; model: string; tools: string; body: string };

const MODELS = ["fable", "opus", "sonnet", "haiku"];

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

// An item of a project's queue (queue.rs): the user's text and images, and the brief its triager wrote.
type QueueItem = {
  id: number;
  project_id: string;
  // "hold": the user is writing what to change; "failed": the triager stopped, `error` says why;
  // "working": a worker (its own Claude Code in tmux pane `worker_pane`) is doing the brief;
  // "work_failed": its worker failed to start or stopped without a report too often, `error` says why;
  // "stopped": the user ended its worker; "checks": its pull request is open and its worker is kept while the checks run;
  // "talking": a conversation from the Chat button, never in the queue;
  // "proposed": a conversation proposed it, and nothing happens until the user adds or discards it.
  state: "triaging" | "queued" | "hold" | "failed" | "working" | "checks" | "work_failed" | "stopped" | "talking" | "proposed";
  text: string;
  images: string[];
  // The triager's short name, like "add per-day charts"; its branch is made from it. Null for items triaged before it.
  name: string | null;
  description: string | null;
  persona: string | null;
  model: string | null;
  model_reason: string | null;
  size: string | null;
  // For a queued item: the running items whose briefs change the same part of a file (queue.rs `fill_overlaps`).
  overlaps: number[];
  note: string | null;
  error: string | null;
  updated_at: string;
  // While triaging, what the triager is doing; while a worker or conversation runs, its newest tool call's description.
  step: string | null;
  // While a worker or conversation runs: whether its agent is mid-turn, and whether its last turn asks the user something.
  agent_working: boolean;
  agent_asking: boolean;
  // Its unanswered AskUserQuestion, for the agent pane's question card.
  agent_asked: Asked | null;
  // The tokens its context holds, from its last turn.
  agent_tokens: number | null;
  worker_pane: string | null;
  // How its agent runs now, `json` (without a terminal) or `terminal`, and its JSON agent's folder, kept while it
  // runs in a terminal; null when nothing runs.
  agent_kind: string | null;
  agent_folder: string | null;
  worker_session_id: string | null;
  branch: string | null;
  worktree: string | null;
  // What the last worker wrote when it stopped without finishing, until the triager rewrites the brief.
  worker_report: string | null;
  // The item's pull request, while its checks run.
  pr_number: number | null;
  pr_url: string | null;
  pr_folder: string | null;
  // From the triager; null for items triaged before it said.
  category: "bug" | "feature" | "chore" | null;
  // The first line of the conversation that added the item without the user (a cleanup chore); null for the rest.
  added_by: string | null;
  // Starts only from 3 am, once no other item waits or runs in any project (queue.rs `to_start`).
  overnight: boolean;
  // Seconds before a newly briefed item may start, so it can be looked at first; null once it may.
  wait: number | null;
  created_at: string;
  kind: string | null;
  // The live deklonk item this item's pull request waits for before it may merge (queue.rs `list_all`).
  deklonk: number | null;
  // When it left the queue (finished, failed or discarded); null while it is live.
  archived_at: string | null;
  // Whether the user discarded it.
  deleted: boolean;
  // The project's quality mode when it was archived.
  mode: "production" | "prototype" | null;
  // The first item of the chain that spawned it (its own id if nothing did), the item that spawned it, whether
  // that item had opened its pull request then, and how it was spawned (db.rs `set_spawn`).
  group_id: number | null;
  parent_id: number | null;
  spawn_type: "before_pr" | "follow_up" | null;
  spawn_kind: string | null;
};

// The judge's verdict on an open pull request at head commit `head` (queue.rs `judge_prs`); `yes` merges it by itself.
type Verdict = { folder: string; number: number; head: string; yes: boolean; reason: string };

// The judge's verdicts, read every 5 s while the component that asks is shown.
function useVerdicts() {
  const [verdicts, setVerdicts] = useState<Verdict[]>([]);
  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const load = () =>
      shown()
        .then(() => invoke<Verdict[]>("pr_verdicts"))
        .then((r) => !stopped && setVerdicts(r), () => {})
        .then(() => {
          if (!stopped) timer = setTimeout(load, 5000);
        });
    load();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, []);
  return verdicts;
}

// A working queue item as the Agents panel lists it: `label` names its project.
type Worker = QueueItem & { label: string };

// What a row and the brief's heading call an item: the triager's description, else the start of the user's text.
// An item whose worker runs: working, or kept while its pull request's checks run.
const hasWorker = (i: QueueItem) => i.state === "working" || i.state === "checks";

const itemTitle = (i: QueueItem) => i.description || i.text.split("\n")[0] || "Images only";

type QueueCall = (cmd: string, args: Record<string, unknown>) => Promise<boolean>;

// An archived item's times in seconds and the user's actions on it, from its events (db.rs `times`).
type Times = {
  total: number;
  queued: number;
  working: number;
  waiting: number;
  conflict: number;
  questions: number[];
  checks: number;
  checks_runs: number;
  checks_failed: number;
  fixing: number;
  touches: Record<string, number>;
};
// `spawned`: on a group's first item, how many items the group spawned before its pull request and after it.
// `usage`: tokens and time mid-turn summed over its triager, worker and conversation sessions (db.rs `item_usage`).
type Usage = { models: string[]; input: number; output: number; cache_read: number; cache_write: number; agent_secs: number; sessions: number };
// An archived item a queue item link points at, and whether it was discarded.
type ArchiveTarget = { id: number; deleted: boolean };

type ArchivedItem = QueueItem & { times: Times; spawned: { before_pr?: number; follow_up?: number }; usage: Usage };

// A count of tokens as a short number: 950, 12k, 3.4M.
const tokens = (n: number) => (n < 1000 ? `${n}` : n < 1e6 ? `${Math.round(n / 1000)}k` : `${(n / 1e6).toFixed(1)}M`);

// What an item or group used, as one line; empty when nothing was recorded.
function usageLine(u: Usage) {
  if (!u.sessions) return "";
  return [
    u.models.join(", "),
    `agent ${span(u.agent_secs)} over ${plural(u.sessions, "session", "sessions")}`,
    `tokens in ${tokens(u.input)}, out ${tokens(u.output)}, cache read ${tokens(u.cache_read)}, cache write ${tokens(u.cache_write)}`,
  ]
    .filter(Boolean)
    .join(" · ");
}

type ToolCount = { tool: string; program: string; calls: number; items: number };

// A number of seconds as a short span: 40 s, 12 min, 3 h 5 min, 2 d 3 h.
function span(s: number) {
  const m = Math.round(s / 60);
  if (s < 60) return `${Math.round(s)} s`;
  if (m < 60) return `${m} min`;
  if (m < 24 * 60) return `${Math.floor(m / 60)} h${m % 60 ? ` ${m % 60} min` : ""}`;
  const h = Math.round(m / 60);
  return `${Math.floor(h / 24)} d${h % 24 ? ` ${h % 24} h` : ""}`;
}

// The parts of an item's times that are not zero, as one line.
function timesLine(t: Times) {
  const parts = [`total ${span(t.total)}`];
  if (t.queued) parts.push(`queued ${span(t.queued)}`);
  if (t.working) parts.push(`working ${span(t.working)}`);
  if (t.waiting) parts.push(`waiting for you ${span(t.waiting)}`);
  if (t.questions.length) parts.push(`${plural(t.questions.length, "question", "questions")} (${t.questions.map(span).join(", ")})`);
  if (t.conflict) parts.push(`in conflict ${span(t.conflict)}`);
  if (t.checks_runs) parts.push(`checks ${span(t.checks)} over ${plural(t.checks_runs, "run", "runs")}${t.checks_failed ? `, ${t.checks_failed} failed` : ""}`);
  if (t.fixing) parts.push(`fixing checks ${span(t.fixing)}`);
  const touches = Object.entries(t.touches);
  if (touches.length) parts.push(`your actions: ${touches.map(([k, n]) => `${k} ${n}`).join(", ")}`);
  return parts.join(" · ");
}

// The phone layout (see styles.css) shows the main area full-screen, with the sidebar as a drawer over it.
const phoneLayout = matchMedia("(max-width: 700px)");
// Desktop queue widths below which it shows the grid, then one column, then hides (closing when let go).
const QUEUE_BREAKS = { grid: 380, oneCol: 260, hide: 160 };

// On the desktop, type to the selected agent at once; a phone would open its keyboard.
function focusMessageBox() {
  if (!isRemote && !phoneLayout.matches)
    requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>(".log-send textarea")?.focus());
}

export { baseName, coldAsk, coldListeners, coldNote, collapsed, collapsedError, confirmCold, deklonkOn, focusMessageBox, hasWorker, itemTitle, MODELS, noteCold, openLink, phoneLayout, plural, PR_CACHE_KEY, prCache, QUEUE_BREAKS, QUEUE_LINK, QUEUE_LINK_EVENT, queueConflicts, readyToMerge, seedCollapsed, setWorktrees, span, subscribeCollapsed, timesLine, toggleCollapsed, unreadKey, usageLine, useDraft, usePoll, useRefocus, useVerdicts, workOn, worktreesOf };
export type { ArchivedItem, ArchiveTarget, Asked, Cold, Conflict, Folder, Persona, Project, PullRequest, QueueCall, QueueItem, Repo, Row, Session, SetupCheck, Times, ToolCount, Usage, View, Worker };
