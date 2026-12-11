import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type CSSProperties, type KeyboardEvent, type ReactNode } from "react";
import { invoke, isRemote, shown, UNREACHABLE } from "./transport";
import { copyText } from "./clipboard";
import { CopyIcon } from "./CopyIcon";
import { Fragment } from "react/jsx-runtime";
import { baseName, coldNote, collapsed, type Conflict, deklonkOn, focusMessageBox, openLink, phoneLayout, plural, PR_CACHE_KEY, prCache, type Project, type PullRequest, QUEUE_LINK, queueConflicts, type QueueItem, readyToMerge, type Repo, type Row, type Session, setWorktrees, subscribeCollapsed, toggleCollapsed, unreadKey, usePoll, useRefocus, useVerdicts, type View, type Worker, workOn } from "./util";
import { AgentIcon, ArtifactIcon, BranchIcon, CommentIcon, ContextIcon, ConversationIcon, ExternalIcon, FileIcon, Icon, PullIcon, ReviewIcon, TrashIcon, TreeIcon } from "./icons";
import { ChecksMark } from "./diff";
import { Dot, RobotHead } from "./queue";
import { FileTree, toggled } from "./files";

const usagePercent = (u: number) => (u === 0 ? "none" : u < 1 ? "less than 1%" : `about ${Math.round(u)}%`);
const usageText = ([fiveHour, week]: [number, number]) =>
  `Estimated use by this project: ${usagePercent(fiveHour)} of the Claude account's 5-hour limit and ${usagePercent(week)} of its weekly limit`;

// Copies a repository's origin URL, or its folder path when it has no origin; the icon turns to a tick for a second.
function CopyAddressButton({ path }: { path: string }) {
  const [done, setDone] = useState(false);
  const label = done ? "Copied" : "Copy repo address";
  return (
    <button
      className="copy-address"
      aria-label={label}
      title={label}
      onClick={async (ev) => {
        const inside = ev.currentTarget.parentElement!;
        const url = await invoke<string | null>("origin_url", { cwd: path }).catch(() => null);
        if (!(await copyText(url || path, inside))) return;
        setDone(true);
        setTimeout(() => setDone(false), 1000);
      }}
    >
      <CopyIcon done={done} />
    </button>
  );
}

// A session or agent line in the sidebar; the name truncates, the marks do not. An agent's persona, model
// and tokens sit after its name on the top row.
function AgentLine({
  name,
  working,
  fable,
  intent,
  waiting,
  waitingLabel = "Waiting for an agent",
  selected,
  expanded,
  onSelect,
  icon,
  kind,
  mark,
  dot,
}: {
  name: string;
  working: boolean;
  // What it is doing, in a few words; shown only while it works.
  intent?: string;
  fable?: boolean;
  waiting?: boolean;
  // What the hourglass says it waits for.
  waitingLabel?: string;
  selected: boolean;
  // Whether the panel under a session line is open; left out for agent lines.
  expanded?: boolean;
  onSelect: () => void;
  icon?: ReactNode;
  // Before the state mark: what kind of agent the row is.
  kind?: ReactNode;
  // Replaces the state mark, for a folder with no Claude session.
  mark?: ReactNode;
  dot?: ReactNode;
}) {
  return (
    <button
      className="line"
      aria-current={selected ? "true" : undefined}
      aria-expanded={expanded}
      onClick={onSelect}
    >
      {kind}
      {mark ?? (working ? (
        <span className="spinner" role="img" aria-label="Working" />
      ) : waiting ? (
        <span className="hourglass" role="img" aria-label={waitingLabel}>
          ⏳
        </span>
      ) : (
        <span className="orb" role="img" aria-label="Ready" />
      ))}
      <span className="label">
        <span className="top">
          <span className="who">{name}</span>
        </span>
        {/* An idle agent's intent is stale, so the grey line shows only while it works. */}
        {intent && working && (
          <span className="intent" title={intent}>
            {intent}
          </span>
        )}
      </span>
      {fable && (
        <span className="fable" role="img" aria-label="Fable">
          🧠
        </span>
      )}
      {dot}
      {icon}
    </button>
  );
}

// Whether a working tree is a slot of the pool: `wt-<n>`, or `agent-<n>` until renamed (git.rs `is_slot`).
// A working tree row's view-transition-name, the same in its group and under its agent.
const moveName = (path: string) => `tree-${path.replace(/[^\w-]/g, "_")}`;
const isSlot = (path: string) => /^(wt|agent)-\d+$/.test(baseName(path));

// A slot of the pool as its folder's name and the branch of `holder`, the queue item that holds it (its recorded
// branch, also while the slot is detached), or for a conversation the branch checked out there; any other working
// tree by its folder's name.
const treeLabel = (w: Repo["worktrees"][number], holder?: QueueItem) =>
  isSlot(w.path) ? `${baseName(w.path)} ${(holder?.state !== "talking" && holder?.branch) || w.branch || "detached"}` : baseName(w.path);

// The state of a pull request's CI checks, in the agent marks' column; a blank of the same width
// when it has none but another pull request in the list has a mark, so the titles line up.
// Pull requests shown before the "N more…" button.
const PR_ROWS = 5;

// The wave's timing: each letter's lightening lasts WAVE_MS (as .wave span in styles.css) and
// starts WAVE_STEP after the one before.
const WAVE_MS = 300;
const WAVE_STEP = 25;

// A panel group: a heading that collapses its contents when clicked. Each fetch start bumps `fetches`,
// which remounts the letters so they play one whole wave, lightening in turn; if the fetch is still
// `busy` 2 s after the wave ends, a spinner shows until it finishes. Collapsed, neither plays, and
// expanding plays one pass. Screen readers get the words from the label. Collapsed, the group is only a
// small button with its icon and `count`, the rows it hides (undefined while the list is not loaded yet),
// which the panel's styles move to a row at its foot; red, as the project's count, when `alert`.
function Group({
  project,
  text,
  icon,
  fetches,
  busy,
  count,
  alert,
  action,
  children,
}: {
  project: string;
  text: string;
  icon: ReactNode;
  fetches: number;
  busy: boolean;
  count: number | undefined;
  alert?: boolean;
  // A button right after the heading's words, such as Important files' +.
  action?: ReactNode;
  children: ReactNode;
}) {
  const key = `${project}/${text}`;
  const shut = useSyncExternalStore(subscribeCollapsed, () => collapsed.includes(key));
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    setSlow(false);
    if (shut || !busy) return;
    const timer = setTimeout(() => setSlow(true), WAVE_MS + WAVE_STEP * (text.length - 1) + 2000);
    return () => clearTimeout(timer);
  }, [fetches, busy, shut, text]);
  if (shut) {
    const label = [text, count !== undefined && `${count} hidden`, alert && "something here is waiting for you"].filter(Boolean).join(", ");
    return (
      <button className={alert ? "shut alert" : "shut"} aria-label={label} title={label} aria-expanded={false} onClick={() => toggleCollapsed(key)}>
        {icon}
        {count !== undefined && <span aria-hidden="true">({count})</span>}
      </button>
    );
  }
  return (
    <>
      <h3>
        <button aria-label={text} aria-expanded onClick={() => toggleCollapsed(key)}>
          <span key={fetches} className="wave" aria-hidden="true">
            {[...text].map((c, i) => (
              <span key={i} style={{ animationDelay: `${i * WAVE_STEP}ms` }}>
                {c}
              </span>
            ))}
          </span>
        </button>
        {action}
        {slow && <span className="spinner" role="status" aria-label={`Loading ${text.toLowerCase()}`} />}
        {icon}
      </h3>
      {children}
    </>
  );
}

// Folder and pull request number -> the head commit whose failed checks (conflicts) were last queued for fixing, so
// the 5 s poll adds one item per push. Entries go once their pull request leaves the list.
const CHECKS_TOLD_KEY = "checksTold";
const CONFLICTS_TOLD_KEY = "conflictsTold";
const loadTold = (k: string): Record<string, string> => {
  try {
    const v = JSON.parse(localStorage.getItem(k) ?? "{}");
    return v && typeof v === "object" && !Array.isArray(v) ? v : {};
  } catch {
    return {};
  }
};
const checksTold = loadTold(CHECKS_TOLD_KEY);
const conflictsTold = loadTold(CONFLICTS_TOLD_KEY);

// A pull request with the folder of the repository it belongs to; numbers repeat across repositories.
type FolderPr = PullRequest & { cwd: string };
const prKey = (p: FolderPr) => `${p.cwd}#${p.number}`;

type Nestable = { cwd: string; headRefName: string; baseRefName?: string };

// `prs` in the same order, except that a pull request into another listed one's branch in the same folder comes right
// after it (after its earlier children), one level deeper, to any depth. Only those `nests` allows are moved or nested.
export function nestPrs<T extends Nestable>(prs: T[], nests: (p: T) => boolean): { pr: T; depth: number }[] {
  // Each pull request's parent and children worked out once: the panel nests on every render, and `nests` scans the list.
  const nesting = prs.filter(nests);
  const byHead = new Map<string, T[]>();
  for (const q of nesting) {
    const k = `${q.cwd}\n${q.headRefName}`;
    byHead.set(k, [...(byHead.get(k) ?? []), q]);
  }
  const parent = new Map<T, T>();
  const children = new Map<T, T[]>();
  for (const p of nesting) {
    const q = byHead.get(`${p.cwd}\n${p.baseRefName}`)?.find((q) => q !== p);
    if (q) parent.set(p, q);
  }
  for (const p of prs) {
    const q = parent.get(p);
    if (q) children.set(q, [...(children.get(q) ?? []), p]);
  }
  const out: { pr: T; depth: number }[] = [];
  const seen = new Set<T>();
  const add = (p: T, depth: number) => {
    if (seen.has(p)) return;
    seen.add(p);
    out.push({ pr: p, depth });
    children.get(p)?.forEach((c) => add(c, depth + 1));
  };
  prs.filter((p) => !parent.has(p)).forEach((p) => add(p, 0));
  // Two pull requests into each other's branches have no root; they stay, unnested.
  prs.forEach((p) => add(p, 0));
  return out;
}

// usePoll for several folders at once: each folder's last answer under its path, fetch starts summed,
// busy while any call is in flight.
function usePolls<T>(cmd: string, cwds: string[], open: boolean, ms: number) {
  const [results, setResults] = useState<Record<string, T | string>>({});
  const [fetches, setFetches] = useState(0);
  const [inFlight, setInFlight] = useState(0);
  const key = cwds.join("\n");
  useEffect(() => {
    if (!open) return;
    let stopped = false;
    const timers: ReturnType<typeof setTimeout>[] = [];
    for (const cwd of key ? key.split("\n") : []) {
      const load = () => {
        setFetches((n) => n + 1);
        setInFlight((n) => n + 1);
        shown()
          .then(() => invoke<T>(cmd, { cwd }))
          .then(
            (r) => !stopped && setResults((m) => ({ ...m, [cwd]: r })),
            // The phone lost the Mac: keep the last answer, as the bar at the top says so.
            (e) => !stopped && e !== UNREACHABLE && setResults((m) => ({ ...m, [cwd]: String(e) })),
          )
          .then(() => {
            if (stopped) return;
            setInFlight((n) => n - 1);
            timers.push(setTimeout(load, ms));
          });
      };
      load();
    }
    return () => {
      stopped = true;
      timers.forEach(clearTimeout);
      setInFlight(0);
    };
  }, [cmd, key, open, ms]);
  return [results, fetches, inFlight > 0] as const;
}

// Slides open under the selected row: the project's queue workers, the project's folders (for the project row),
// then, merged across `cwds`, the pull requests of their repositories, their Markdown and CLAUDE.md
// files, the repositories' branches (less those with an open pull request) and linked working trees.
// With more than one folder each row starts with its repository's folder name.
function SessionPanel({
  project,
  session,
  rowKey,
  folders,
  onRemoveFolder,
  addedFiles,
  onAddFile,
  onRemoveFile,
  cwds,
  open,
  worktreePrsOnly,
  sessionsFetches,
  sessionsBusy,
  view,
  onView,
  onPrs,
  workers = [],
  openWorker,
  onWorker,
  unread,
}: {
  workers?: Worker[];
  openWorker?: number | null;
  onWorker?: (id: number) => void;
  // Keys (`unreadKey`) of what the user has not opened, for the blue dots.
  unread: Set<string>;
  // Its project's id, for the groups' collapsed state.
  project: string;
  // None for the project row.
  session?: Session;
  rowKey: string;
  // The project's folders, listed for the project row.
  folders?: string[];
  onRemoveFolder?: (path: string) => void;
  // The files added under Important files, listed after the ones found in the folders.
  addedFiles?: string[];
  onAddFile?: () => void;
  onRemoveFile?: (path: string) => void;
  cwds: string[];
  open: boolean;
  worktreePrsOnly: boolean;
  sessionsFetches: number;
  sessionsBusy: boolean;
  view: View | null;
  onView: (v: View) => void;
  onPrs: (cwd: string, prs: PullRequest[]) => void;
}) {
  const multi = cwds.length > 1;
  const pre = (cwd: string) => (multi ? `${baseName(cwd)} ` : "");
  const [repos, repoFetches, repoBusy] = usePolls<Repo>("git_repo", cwds, open, 5000);
  const repoList = cwds.flatMap((cwd) => {
    const r = repos[cwd];
    return r && typeof r === "object" ? [{ cwd, ...r }] : [];
  });
  const repoErrors = cwds.flatMap((cwd) => {
    const r = repos[cwd];
    return typeof r === "string" ? [`${pre(cwd)}${r}`] : [];
  });
  // Asked of the Mac every 5 s per folder; the Mac calls GitHub at most every 30 s per repository and
  // shares that answer with the phone, so the list can be up to 30 s old. The cached lists show at
  // once; fetches start on every opening and then every 5 s.
  const loaded = cwds.filter((cwd) => prCache.has(cwd));
  // shortcut: one folder's pull requests after another's, in folder order; sort by date if the first five should mix them.
  const prs: FolderPr[] | undefined = loaded.length ? loaded.flatMap((cwd) => prCache.get(cwd)!.map((p) => ({ ...p, cwd }))) : undefined;
  const [prsErrors, setPrsErrors] = useState<Record<string, string>>({});
  // What Harness's clean-up after a merge seen in the list left undone, until dismissed.
  const [mergeNotes, setMergeNotes] = useState<string[]>([]);
  const [prsFetch, setPrsFetch] = useState(0);
  const [prsInFlight, setPrsInFlight] = useState(0);
  const cwdsKey = cwds.join("\n");
  // owner/name of each context folder's origin remote, for its row in Contexts.
  const [folderRepos, setFolderRepos] = useState<Record<string, string>>({});
  const foldersKey = folders?.join("\n") ?? "";
  useEffect(() => {
    const list = foldersKey ? foldersKey.split("\n") : [];
    if (!list.length) return;
    let stopped = false;
    invoke<(string | null)[]>("folder_repos", { paths: list })
      .then((r) => !stopped && setFolderRepos(Object.fromEntries(list.flatMap((f, i) => (r[i] ? [[f, r[i]]] : [])))))
      .catch(() => {});
    return () => {
      stopped = true;
    };
  }, [foldersKey]);
  useEffect(() => {
    if (!open) return;
    const list = cwdsKey ? cwdsKey.split("\n") : [];
    let stopped = false;
    const timers: ReturnType<typeof setTimeout>[] = [];
    const setError = (cwd: string, e: string | null) =>
      setPrsErrors((m) => {
        const next = { ...m };
        if (e === null) delete next[cwd];
        else next[cwd] = e;
        return next;
      });
    setPrsErrors({});
    for (const cwd of list) {
      const load = () => {
        setPrsFetch((n) => n + 1);
        setPrsInFlight((n) => n + 1);
        shown()
          .then(() => invoke<PullRequest[]>("pull_requests", { cwd }))
          // A late answer still updates its own folder's entry; `stopped` keeps it off the new folder's screen.
          .then(
            (r) => {
              // A pull request gone from the list may have been merged elsewhere: tidy up after it as the
              // Merge button does. The cached list survives a restart, so a merge while the app was closed
              // is cleaned up on the folder's first fetch. shortcut: only for pull requests in the last list
              // stored for the folder, and only once a panel for it is fetching; a merge from the app's own
              // button also comes through here once and finds nothing left. Only pull requests I am involved in, as the
              // list's filter decides: a colleague's merge is no news to the queue and its branches are not mine to delete.
              for (const old of prCache.get(cwd) ?? []) {
                if (r.some((p) => p.number === old.number) || !relevantRef.current({ ...old, cwd })) continue;
                // null: not merged (closed), so no notice.
                invoke<{ note: string; conflicts: Conflict[] } | null>("clean_up_merged", { cwd, number: old.number }).then(
                  (r) => {
                    if (r === null) return;
                    // No panel is open for a merge made elsewhere, so what the clean-up left undone shows in this list.
                    if (r.note && !stopped) setMergeNotes((m) => [...m, `${pre(cwd)}#${old.number}: ${r.note}`]);
                    queueConflicts(cwd, r.conflicts);
                  },
                  (e) => !stopped && setError(cwd, String(e)),
                );
              }
              // Failed checks or a conflict on a pull request I opened: an item at the front of the queue fixes them, unless
              // a queue worker already has the pull request (queue.rs `add_finishing`).
              // shortcut: only while a panel for the folder is fetching, like the merge clean-up above.
              const key = (n: number) => `${cwd}\n${n}`;
              for (const told of [checksTold, conflictsTold])
                for (const k of Object.keys(told)) if (k.startsWith(`${cwd}\n`) && !r.some((p) => key(p.number) === k)) delete told[k];
              for (const p of r) {
                if (!p.mine || !p.headRefOid) continue;
                // A conflict with the base branch, however it came (a push to it outside the app, a merge on GitHub), gets
                // the same item a merge's clean-up adds.
                if (p.mergeable === "CONFLICTING" && conflictsTold[key(p.number)] !== p.headRefOid) {
                  conflictsTold[key(p.number)] = p.headRefOid;
                  void invoke("add_finishing_item", { cwd, kind: "conflict", number: p.number, title: p.title, branch: p.headRefName, note: "" }).catch(() => {});
                }
                if (p.checks.state !== "failed" || checksTold[key(p.number)] === p.headRefOid) continue;
                checksTold[key(p.number)] = p.headRefOid;
                void invoke("add_finishing_item", { cwd, kind: "checks", number: p.number, title: p.title, branch: p.headRefName, note: p.checks.failing.join(", ") }).catch(() => {});
              }
              try {
                localStorage.setItem(CHECKS_TOLD_KEY, JSON.stringify(checksTold));
                localStorage.setItem(CONFLICTS_TOLD_KEY, JSON.stringify(conflictsTold));
              } catch {}
              prCache.set(cwd, r);
              onPrs(cwd, r);
              try {
                localStorage.setItem(PR_CACHE_KEY, JSON.stringify(Object.fromEntries(prCache)));
              } catch {}
              if (!stopped) setError(cwd, null);
            },
            (e) => !stopped && setError(cwd, String(e)),
          )
          .then(() => {
            if (stopped) return;
            setPrsInFlight((n) => n - 1);
            timers.push(setTimeout(load, 5000));
          });
      };
      load();
    }
    return () => {
      stopped = true;
      timers.forEach(clearTimeout);
      setPrsInFlight(0);
    };
  }, [cwdsKey, open]);
  const [filesBy, filesFetches, filesBusy] = usePolls<{ label: string; path: string }[]>("markdown_files", cwds, open, 5000);
  // The global CLAUDE.md is in every folder's list: it is listed once, with no folder name.
  const files = cwds
    .flatMap((cwd) => {
      const f = filesBy[cwd];
      return Array.isArray(f) ? f.map((e) => ({ ...e, cwd, })) : [];
    })
    .filter((f, i, all) => all.findIndex((g) => g.path === f.path) === i);
  // A file the folders already list (the global CLAUDE.md, a top-level .md) shows once, as theirs.
  const addedRows = (addedFiles ?? []).filter((path) => !files.some((f) => f.path === path)).map((path) => ({ path, label: baseName(path), cwd: cwds.find((c) => path.startsWith(c + "/")) }));
  // With several contexts the files sit under a heading per context; the rest (the global CLAUDE.md) go last, unheaded.
  const fileBlocks = multi
    ? [
        ...cwds.map((c) => ({ heading: baseName(c), found: files.filter((f) => f.cwd === c && f.path.startsWith(c + "/")), added: addedRows.filter((f) => f.cwd === c) })),
        { heading: "", found: files.filter((f) => !f.path.startsWith(f.cwd + "/")), added: addedRows.filter((f) => !f.cwd) },
      ].filter((b) => b.found.length + b.added.length > 0)
    : [{ heading: "", found: files, added: addedRows }];
  // Relaxed: a first scan reads the whole transcript, and artifacts are published rarely.
  const [artifactsResult, artifactsFetches, artifactsBusy] = usePoll<{ title: string; url: string }[]>(
    "session_artifacts",
    session?.sessionId ?? "",
    open && !!session?.sessionId,
    15000,
  );
  const artifacts = Array.isArray(artifactsResult) ? artifactsResult : [];
  const row = (key: string | number, label: ReactNode, title?: string, className = "item", mark?: ReactNode) => (
    <li key={key} className={className} title={title}>
      {mark}
      <span className="label">{label}</span>
    </li>
  );
  // Searched once a minute, not with every pull request fetch: each search costs a point of GitHub's
  // GraphQL budget, and that list already polls every 5 s.
  const [commented] = usePolls<number[]>("commented_pull_requests", cwds, open, 60000);
  const commentedOn = (p: FolderPr) => {
    const c = commented[p.cwd];
    return Array.isArray(c) && c.includes(p.number);
  };
  const isOpen = (p: FolderPr) => view?.session === rowKey && view.pr === p.number && view.cwd === p.cwd;
  // A branch in its own repository, as working trees and pull requests are matched by both.
  const at = (cwd: string, branch: string | null) => `${cwd}\n${branch}`;
  // With the option on, only pull requests I am involved in (author, reviewer, commenter, or branch checked
  // out in a linked working tree), plus the open one, until "Show all" appends the others;
  // unfiltered until a repository loads. The Branches group still uses the full list.
  const [prsAll, setPrsAll] = useState(false);
  const trees = repoList.flatMap((r) => r.worktrees.map((w) => at(r.cwd, w.branch)));
  // Also with the option off, a relevant pull request's title wraps instead of being cut off.
  const relevant = (p: FolderPr) => p.involved !== false || commentedOn(p) || trees.includes(at(p.cwd, p.headRefName));
  // The pull request poll above outlives this render; it reads the latest test through the ref.
  const relevantRef = useRef(relevant);
  const verdicts = useVerdicts();
  relevantRef.current = relevant;
  const involvedPrs = prs && worktreePrsOnly && repoList.length ? prs.filter((p) => relevant(p) || isOpen(p)) : prs;
  const otherPrs = prs && involvedPrs ? prs.filter((p) => !involvedPrs.includes(p)) : [];
  const shownPrs = prsAll && involvedPrs ? [...involvedPrs, ...otherPrs] : involvedPrs;
  // Pull requests of different repositories on the same branch sit together under that branch's name;
  // the groups come first, and the rest follow under "Not grouped".
  const shared = (p: FolderPr) => multi && !!shownPrs?.some((q) => q.cwd !== p.cwd && q.headRefName === p.headRefName);
  const groupedPrs = shownPrs && [
    ...shownPrs.flatMap((p, _, all) => {
      if (!shared(p)) return [];
      const group = all.filter((q) => q.headRefName === p.headRefName);
      return group[0] === p ? group : [];
    }),
    ...shownPrs.filter((p) => !shared(p)),
  ];
  // Grouped ones keep their place under the shared branch's name; the others nest under the pull request they go into.
  const nested = groupedPrs && nestPrs(groupedPrs, (p) => !shared(p));
  const orderedPrs = nested?.map((n) => n.pr);
  const depthOf = (p: FolderPr) => nested?.find((n) => n.pr === p)?.depth ?? 0;
  useEffect(() => repoList.forEach((r) => setWorktrees(r.cwd, r.worktrees)), [repos]);
  // An item waiting on checks whose worker Harness closed has no agent to show or message.
  const running = workers.filter((w) => w.worker_pane);
  const agentsOnPr = (p: FolderPr) => workOn(workers, p.headRefName);
  const agentOn = (p: FolderPr) => agentsOnPr(p).length > 0;
  const ready = (p: FolderPr) => relevant(p) && readyToMerge(p, workers);
  const spinnerLabel = (p: FolderPr) => {
    const on = agentsOnPr(p);
    return on.length === 1 ? on[0].text || `${on[0].name} is working on this` : "Agents are working on this";
  };
  // All listed pull requests, not only the first few, so titles do not shift when the list expands.
  const markGap = !!shownPrs && shownPrs.some((p) => p.checks.state !== "none" || p.mergeable === "CONFLICTING" || agentOn(p));
  const [prsExpanded, setPrsExpanded] = useState(false);
  // Leaving the session (another session, another project, or folding this one) folds the list back.
  useEffect(() => {
    if (open) return;
    setPrsExpanded(false);
    setPrsAll(false);
  }, [open]);
  // The selected pull request stays visible even when it is past the first few.
  const selectedHidden = !!orderedPrs && orderedPrs.findIndex(isOpen) >= PR_ROWS;
  const showAllPrs = prsExpanded || selectedHidden;
  const visiblePrs = orderedPrs && (showAllPrs ? orderedPrs : orderedPrs.slice(0, PR_ROWS));
  // A count shows once every folder has answered (an error lists no rows), not from the first one alone.
  const reposKnown = cwds.every((cwd) => cwd in repos);
  const filesKnown = cwds.every((cwd) => cwd in filesBy);
  const branchRows = repoList.flatMap((r) =>
    r.branches
      // The pull request row stands for its branch; while pull requests load or fail, all branches show.
      // shortcut: a pull request from a fork with the same branch name also hides the local branch.
      .filter((b) => !prCache.get(r.cwd)?.some((p) => p.headRefName === b.name))
      .map((b) => row(at(r.cwd, b.name), `${pre(r.cwd)}${b.name}`, b.name, "item branch")),
  );
  // Working tree and context rows whose file tree is shown, by path.
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const expandLabel = (path: string, name: ReactNode) => {
    const on = expanded.has(path);
    const label = `${on ? "Hide" : "Show"} the files in ${baseName(path)}`;
    return (
      <button
        className="label toggle"
        aria-expanded={on}
        aria-label={label}
        title={label}
        onClick={(e) => {
          e.stopPropagation();
          setExpanded(toggled(expanded, path));
        }}
      >
        {name}
      </button>
    );
  };
  const fileTree = (path: string) =>
    expanded.has(path) && (
      <li key={`${path}\nfiles`}>
        <FileTree
          project={project}
          dir={path}
          depth={1}
          current={view?.session === rowKey && view.tree ? view.file : undefined}
          onOpen={(file, name) => onView({ session: rowKey, file, label: name, tree: true })}
        />
      </li>
    );
  // A free slot of the pool stays on disk for its build folders but is not listed; a held one shows its holder's branch.
  const holder = (path: string) => workers.find((i) => i.worktree === path);
  const listedTrees = (r: (typeof repoList)[number]) => r.worktrees.filter((w) => !isSlot(w.path) || holder(w.path));
  const worktreeCount = repoList.reduce((n, r) => n + listedTrees(r).length, 0);
  // While Working trees is collapsed, each held tree shows under its agent instead.
  const treesShut = useSyncExternalStore(subscribeCollapsed, () => collapsed.includes(`${project}/Working trees`));
  const treeRows = repoList.flatMap((r) =>
    [
      ...(multi && listedTrees(r).length ? [<li key={"th" + r.cwd} className="file-context">{baseName(r.cwd)}</li>] : []),
      ...listedTrees(r).flatMap((w) => [
        <li key={w.path} className={multi ? "item tree nested" : "item tree"} title={w.path} style={{ viewTransitionName: moveName(w.path) }}>
          {expandLabel(w.path, treeLabel(w, holder(w.path)))}
        </li>,
        fileTree(w.path),
      ]),
    ],
  );

  return (
    <div className="slide" data-open={open} inert={!open}>
      <div className="panel">
        {session?.cold && <p className="muted">{coldNote(session.cold)}</p>}
        {/* Always rendered, so collapsing it also hides a folder's error or the loading note. */}
        <Group
          project={project}
          text="Pull requests"
          icon={<PullIcon />}
          fetches={prsFetch}
          busy={prsInFlight > 0}
          count={shownPrs?.length}
          alert={shownPrs?.some(ready)}
        >
            {repoList.length === 0 && !repoErrors.length && <p className="muted">Loading…</p>}
            {repoErrors.map((e) => (
              <p key={e} className="muted">{e}</p>
            ))}
            {/* A message every folder gives (GitHub's hourly limit) shows once, without a folder name. */}
            {repoList.length > 0 &&
              Object.entries(prsErrors)
                .filter(([cwd, e]) => Object.entries(prsErrors).find(([, f]) => f === e)![0] === cwd)
                .map(([cwd, e]) => (
                  <p key={cwd} className="muted">{`${Object.values(prsErrors).filter((f) => f === e).length > 1 ? "" : pre(cwd)}${e}`}</p>
                ))}
            {mergeNotes.map((n, i) => (
              <p key={i} className="muted">
                {n}{" "}
                <button className="close" onClick={() => setMergeNotes((m) => m.filter((_, j) => j !== i))}>
                  Dismiss
                </button>
              </p>
            ))}
            {repoList.length > 0 && shownPrs && visiblePrs && (
              <ul>
                {visiblePrs.flatMap((p, i) => [
                  ...(shared(p) && visiblePrs[i - 1]?.headRefName !== p.headRefName
                    ? [
                        <li key={`branch:${p.headRefName}`} className="item pr-branch" title={p.headRefName}>
                          <span className="label">{p.headRefName}</span>
                        </li>,
                      ]
                    : []),
                  ...(!shared(p) && i > 0 && shared(visiblePrs[i - 1])
                    ? [
                        <li key="not-grouped" className="item pr-branch">
                          <span className="label">Not grouped</span>
                        </li>,
                      ]
                    : []),
                  <li key={prKey(p)} className={i % 2 ? "stripe" : undefined} title={p.title}>
                    <button
                      className={relevant(p) ? "item pr relevant" : "item pr"}
                      style={depthOf(p) ? ({ "--depth": depthOf(p) } as CSSProperties) : undefined}
                      aria-current={isOpen(p) ? "true" : undefined}
                      onClick={() => onView({ session: rowKey, pr: p.number, cwd: p.cwd })}
                    >
                      {agentOn(p) && p.checks.state !== "pending" ? (
                        agentsOnPr(p).some((w) => w.working) ? (
                          <span className="spinner" role="img" aria-label={spinnerLabel(p)} title={spinnerLabel(p)} />
                        ) : (
                          <span className="hourglass" role="img" aria-label="Waiting" title="Waiting">⏳</span>
                        )
                      ) : (
                        <ChecksMark checks={p.checks} conflict={p.mergeable === "CONFLICTING"} gap={markGap} locked={p.mergeStateStatus === "BLOCKED"} />
                      )}
                      <span className="label">{`${pre(p.cwd)}#${p.number} ${p.headRefName}`}</span>
                      {(() => {
                        const verdict = verdicts.find((v) => v.yes && v.folder === p.cwd && v.number === p.number && v.head === p.headRefOid);
                        return verdict && <RobotHead title={`Would merge by itself: ${verdict.reason}`} />;
                      })()}
                      {(() => {
                        const deklonk = deklonkOn(workers, p.headRefName);
                        return deklonk && <DeklonkMark item={deklonk} />;
                      })()}
                      {ready(p) && <Dot kind="ready" />}{unread.has(unreadKey.pr(p.cwd, p.number)) && <Dot kind="unread" />}
                      {p.reviewer && <ReviewIcon />}
                      {commentedOn(p) && <CommentIcon />}
                    </button>
                  </li>,
                ])}
                {(shownPrs.length > PR_ROWS || prsAll) && (
                  <li>
                    <button
                      className="item muted"
                      aria-expanded={showAllPrs}
                      disabled={selectedHidden}
                      title={selectedHidden ? "The open pull request is past the first five" : undefined}
                      onClick={() => {
                        setPrsExpanded(!showAllPrs);
                        setPrsAll(false);
                      }}
                    >
                      {markGap && <span className="mark" />}
                      <span className="label">{showAllPrs ? "Show fewer" : `${shownPrs.length - PR_ROWS} more…`}</span>
                    </button>
                  </li>
                )}
                {(showAllPrs || shownPrs.length <= PR_ROWS) && !prsAll && otherPrs.length > 0 && (
                  <li>
                    <button
                      className="item muted"
                      onClick={() => {
                        setPrsAll(true);
                        setPrsExpanded(true);
                      }}
                    >
                      {markGap && <span className="mark" />}
                      <span className="label">Show all</span>
                    </button>
                  </li>
                )}
              </ul>
            )}
        </Group>
        <Group
          project={project}
          text="Agents"
          icon={<AgentIcon />}
          fetches={sessionsFetches}
          busy={sessionsBusy}
          count={running.length}
        >
          <ul>
            {/* Queue workers, from Harness's own record of each item's pane and transcript. */}
            {running.map((w) => (
              <Fragment key={`worker-${w.id}`}>
              <li className="agent-row">
                <AgentLine
                  name={w.label}
                  intent={w.step ?? undefined}
                  working={w.agent_working}
                  kind={w.state === "talking" ? <ConversationIcon /> : <AgentIcon label="Worker" />}
                  waiting={!w.agent_working}
                  waitingLabel={
                    w.state === "talking" || w.agent_asking
                      ? "Waiting for your reply"
                      : w.state === "checks"
                        ? "Waiting for checks"
                        : "Waiting"
                  }
                  dot={<>{w.agent_asking && <Dot kind="asking" />}{unread.has(unreadKey.worker(w.id)) && <Dot kind="unread" />}</>}
                  selected={openWorker === w.id}
                  onSelect={() => onWorker?.(w.id)}
                />
                {w.worker_pane && (
                  <button
                    className="remove"
                    aria-label={w.state === "talking" ? `End the conversation ${w.label}` : `End the worker on ${w.label}`}
                    title={w.state === "talking" ? "End this conversation" : "End this worker; its item goes to Stopped"}
                    onClick={() => invoke("end_agent", { pane: w.worker_pane }).catch((e) => console.error("Ending a worker:", e))}
                  >
                    <TrashIcon />
                  </button>
                )}
              </li>
              {treesShut &&
                w.worktree &&
                repoList.some((r) => listedTrees(r).some((t) => t.path === w.worktree)) && [
                  <li key="tree" className="item tree nested-tree" title={w.worktree} style={{ viewTransitionName: moveName(w.worktree) }}>
                    {expandLabel(w.worktree, baseName(w.worktree))}
                  </li>,
                  fileTree(w.worktree),
                ]}
              </Fragment>
            ))}
          </ul>
        </Group>
        {folders && (
          <Group project={project} text="Contexts" icon={<ContextIcon />} fetches={0} busy={false} count={folders.length}>
            <ul>
              {folders.flatMap((f) => {
                const name = folderRepos[f] ?? baseName(f);
                const label = `Remove ${name} from this project's contexts (the folder stays on disk)`;
                return [
                  <li key={f} className="item tree" title={f}>
                    {expandLabel(f, name)}
                    <button className="remove" aria-label={label} title={label} onClick={() => onRemoveFolder?.(f)}>
                      <TrashIcon />
                    </button>
                  </li>,
                  fileTree(f),
                ];
              })}
            </ul>
          </Group>
        )}
        <Group
          project={project}
          text="Important files"
          icon={<FileIcon />}
          fetches={filesFetches}
          busy={filesBusy}
          count={filesKnown ? files.length + addedRows.length : undefined}
          action={
            onAddFile && (
              <button className="add" aria-label="Add an important file" title="Add an important file" onClick={onAddFile}>
                +
              </button>
            )
          }
        >
          <ul>
            {fileBlocks.flatMap((b) => [
              b.heading && (
                <li key={`h${b.heading}`} className="file-context">
                  {b.heading}
                </li>
              ),
              ...b.found.map((f) => (
              <li key={f.path} title={f.path}>
                <button
                  className={b.heading ? "item file nested" : "item file"}
                  aria-current={view?.session === rowKey && view.file === f.path ? "true" : undefined}
                  onClick={() => onView({ session: rowKey, file: f.path, label: f.label, cwd: f.cwd })}
                >
                  <span className="label">{f.label}</span>
                </button>
              </li>
              )),
              ...b.added.map((f) => (
              <li key={f.path} className="artifact-row" title={f.path}>
                <button
                  className={b.heading ? "item file nested" : "item file"}
                  aria-current={view?.session === rowKey && view.file === f.path ? "true" : undefined}
                  onClick={() => onView({ session: rowKey, file: f.path, label: f.label, cwd: f.cwd ?? cwds[0] })}
                >
                  <span className="label">{f.label}</span>
                </button>
                <button
                  className="remove"
                  aria-label={`Remove ${f.label} from important files (the file stays on disk)`}
                  title={`Remove ${f.label} from important files (the file stays on disk)`}
                  onClick={() => onRemoveFile?.(f.path)}
                >
                  <TrashIcon />
                </button>
              </li>
              )),
            ])}
          </ul>
        </Group>
        <Group project={project} text="Artifacts" icon={<ArtifactIcon />} fetches={artifactsFetches} busy={artifactsBusy} count={Array.isArray(artifactsResult) ? artifacts.length : undefined}>
          <ul>
            {artifacts.map((a) => (
              <li key={a.url} className="artifact-row" title={a.url}>
                <button
                  className="item artifact"
                  aria-current={view?.session === rowKey && view.artifact === a.url ? "true" : undefined}
                  // A phone has no artifact webview (see open_artifact in main.rs), so it opens the page in its browser.
                  onClick={() =>
                    isRemote ? invoke("open_url", { url: a.url }) : onView({ session: rowKey, artifact: a.url, label: a.title })
                  }
                >
                  <span className="label">{a.title}</span>
                </button>
                <button className="remove" aria-label="Open in browser" title="Open in browser" onClick={() => invoke("open_url", { url: a.url })}>
                  <ExternalIcon />
                </button>
              </li>
            ))}
          </ul>
        </Group>
        <Group project={project} text="Branches" icon={<BranchIcon />} fetches={repoFetches} busy={repoBusy} count={reposKnown ? branchRows.length : undefined}>
          <ul>{branchRows}</ul>
        </Group>
        <Group project={project} text="Working trees" icon={<TreeIcon />} fetches={repoFetches} busy={repoBusy} count={reposKnown ? worktreeCount : undefined}>
          <ul className={multi ? "nested-trees" : undefined}>{treeRows}</ul>
        </Group>
      </div>
    </div>
  );
}

// Resolves to null on success, or the error message to show.
type Submit = (name: string) => Promise<string | null>;

function NameField({
  id,
  label,
  initial = "",
  onSubmit,
  onCancel,
}: {
  id: string;
  label: string;
  initial?: string;
  onSubmit: Submit;
  onCancel: () => void;
}) {
  const [value, setValue] = useState(initial);
  const [error, setError] = useState<string | null>(null);
  const errorId = `${id}-error`;
  // Set once Enter, Escape or a blur has acted, so the blur that follows (or the unmount) does not act again.
  const done = useRef(false);

  async function submit() {
    done.current = true;
    const err = await onSubmit(value);
    if (err) done.current = false;
    setError(err);
  }

  async function onKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key === "Enter" && !e.nativeEvent.isComposing) {
      e.preventDefault();
      if (!done.current) await submit();
    } else if (e.key === "Escape") {
      e.preventDefault();
      done.current = true;
      onCancel();
    }
  }

  // Clicking out saves, unless the name is empty or unchanged; then the field just closes.
  function onBlur() {
    // The window losing focus (switching apps) is not clicking out; the field keeps its edit.
    if (done.current || !document.hasFocus()) return;
    if (!value.trim() || value.trim() === initial) {
      done.current = true;
      onCancel();
    } else submit();
  }

  return (
    <div className="field">
      <input
        id={id}
        autoFocus
        aria-label={label}
        value={value}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={onKeyDown}
        onBlur={onBlur}
        onFocus={(e) => e.target.select()}
        aria-invalid={error ? true : undefined}
        aria-describedby={error ? errorId : undefined}
      />
      {error && (
        <p id={errorId} className="error">
          {error}
        </p>
      )}
    </div>
  );
}

const waitingLabel = ({ questions, prs }: { questions: number; prs: number }) =>
  `${plural(questions + prs, "thing", "things")} waiting for you: ${[
    questions && plural(questions, "question", "questions"),
    prs && plural(prs, "pull request ready to merge", "pull requests ready to merge"),
  ]
    .filter(Boolean)
    .join(", ")}`;

const unreadLabel = (n: number) => `${plural(n, "thing", "things")} you have not opened`;
const queueLabel = (n: number) => `${n} ${n === 1 ? "item is" : "items are"} in the queue`;

// On a pull request's row: it waits for deklonk item `item`; a click opens the item, not the pull request.
function DeklonkMark({ item }: { item: number }) {
  const label = `Waiting for its deklonk ticket #${item}`;
  return (
    <span
      className="deklonk-mark"
      title={label}
      aria-label={label}
      role="link"
      onClick={(e) => {
        e.stopPropagation();
        openLink(`${QUEUE_LINK}${item}`);
      }}
    >
      #{item}
    </span>
  );
}

function ProjectRow({
  project,
  selected,
  rows,
  waiting,
  unread,
  onSelect,
  onRename,
  onArchive,
  onDelete,
  onAddFolder,
  onRemoveFolder,
  onAddFile,
  onRemoveFile,
  onAddRepo,
  onConnect,
  onAddCloud,
  onSettings,
  onMetrics,
  worktreePrsOnly,
  sessionsFetches,
  sessionsBusy,
  onToggleAutomatic,
  productionQuality,
  accountTag,
  view,
  onView,
  onPrs,
  note,
  workers,
  openWorker,
  onWorker,
  dragClass,
}: {
  // Set while a project is dragged in the sidebar: "dragging" on it, "drop-before" or "drop-after" where it will land.
  dragClass?: string;
  view: View | null;
  onView: (v: View) => void;
  // The selected project's queue items being worked on, listed under Agents.
  workers?: Worker[];
  openWorker?: number | null;
  onWorker?: (id: number) => void;
  onPrs: (cwd: string, prs: PullRequest[]) => void;
  note: { message: string; error?: true } | null;
  project: Project;
  selected: boolean;
  rows: Row[];
  // Open questions and pull requests ready to merge.
  waiting: { questions: number; prs: number };
  // Keys (`unreadKey`) of the project's things the user has not opened, for the blue dots and count.
  unread: Set<string>;
  onSelect: () => void;
  onRename: Submit;
  onArchive: () => Promise<string | null>;
  onDelete: () => void;
  onAddFolder: () => Promise<string | null>;
  onRemoveFolder: (path: string) => Promise<string | null>;
  onAddFile: () => void;
  onRemoveFile: (path: string) => Promise<string | null>;
  onAddRepo: () => void;
  onConnect: () => void;
  onAddCloud: () => void;
  onSettings: () => void;
  onMetrics: () => void;
  worktreePrsOnly: boolean;
  sessionsFetches: number;
  sessionsBusy: boolean;
  onToggleAutomatic: () => void;
  productionQuality: boolean;
  // Short text and tooltip; see accountTag.
  accountTag: [string, string] | null;
}) {
  const [renaming, setRenaming] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The view whose session panel the user hid; any new view (a later click) shows it again.
  const [hidden, setHidden] = useState<View | null>(null);
  // A click on the open project's row hides its list; opening another project resets it.
  const [collapsed, setCollapsed] = useState(false);
  useEffect(() => {
    if (!selected) setCollapsed(false);
  }, [selected]);
  const projectSelected = selected && !collapsed;
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const nameFocus = useRefocus();
  const errorId = `row-${project.id}-error`;

  // The sidebar's list scrolls and so clips, so the menu is fixed to the right of the sidebar at the
  // row's top, placed once on opening; scrolling the sidebar or resizing the window closes it.
  useLayoutEffect(() => {
    if (!menuOpen) return;
    const m = menu.current!;
    const sidebar = trigger.current!.closest(".sidebar")!;
    const top = trigger.current!.parentElement!.getBoundingClientRect().top;
    m.style.left = `${sidebar.getBoundingClientRect().right}px`;
    m.style.top = `${Math.max(0, Math.min(top, window.innerHeight - m.offsetHeight))}px`;
    m.querySelector("button")?.focus();
    const close = () => setMenuOpen(false);
    sidebar.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    return () => {
      sidebar.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
    };
  }, [menuOpen]);

  // A pull request row's dot repeats its queue item's, so it is not counted twice.
  const unreadCount = [...unread].filter((k) => !k.startsWith("pr\n")).length;

  function closeMenu() {
    setMenuOpen(false);
    trigger.current?.focus();
  }

  function stopRenaming() {
    nameFocus.arm();
    setRenaming(false);
  }

  function onMenuKeyDown(e: KeyboardEvent) {
    const items = [...menu.current!.querySelectorAll("button")];
    const i = items.indexOf(document.activeElement as HTMLButtonElement);
    const move: Record<string, number> = {
      ArrowDown: (i + 1) % items.length,
      ArrowUp: (i - 1 + items.length) % items.length,
      Home: 0,
      End: items.length - 1,
    };
    if (e.key in move) items[move[e.key]].focus();
    else if (e.key === "Escape") closeMenu();
    else return;
    e.preventDefault();
    e.stopPropagation();
  }

  function onRowKeyDown(e: KeyboardEvent) {
    if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
      e.preventDefault();
      setMenuOpen(true);
    }
  }

  async function archive() {
    setMenuOpen(false);
    setError(await onArchive());
  }

  async function addFolder() {
    setMenuOpen(false);
    setError(await onAddFolder());
  }

  async function removeFolder(path: string) {
    setError(await onRemoveFolder(path));
  }

  return (
    <li
      className={dragClass ? `row ${dragClass}` : "row"}
      data-id={project.id}
      onKeyDown={onRowKeyDown}
      onContextMenu={(e) => {
        e.preventDefault();
        setMenuOpen(true);
      }}
    >
      <div className="row-main">
        {renaming ? (
          <NameField
            id={`rename-${project.id}`}
            label="Project name"
            initial={project.name}
            onSubmit={async (name) => {
              const err = await onRename(name);
              if (!err) stopRenaming();
              return err;
            }}
            onCancel={stopRenaming}
          />
        ) : (
          <button
            ref={nameFocus.ref}
            className="name"
            aria-current={selected ? "true" : undefined}
            aria-expanded={selected && rows.length > 0 ? !collapsed : undefined}
            aria-describedby={error ? errorId : undefined}
            onClick={() => (selected ? setCollapsed((c) => !c) : onSelect())}
            onDoubleClick={() => setRenaming(true)}
            onKeyDown={(e) => {
              if (e.key === "F2") {
                e.preventDefault();
                setRenaming(true);
              }
            }}
          >
            {project.name}
            {waiting.questions + waiting.prs > 0 ? (
              <span className="waiting" role="img" aria-label={waitingLabel(waiting)} title={waitingLabel(waiting)}>
                {waiting.questions + waiting.prs}
              </span>
            ) : null}
            {unreadCount > 0 && (
              <span className="waiting unread" role="img" aria-label={unreadLabel(unreadCount)} title={unreadLabel(unreadCount)}>
                {unreadCount > 9 ? "9+" : unreadCount}
              </span>
            )}
            {project.queue > 0 && (
              <span className="queue-count" role="img" aria-label={queueLabel(project.queue)} title={queueLabel(project.queue)}>
                {project.queue}
              </span>
            )}
            {productionQuality && (
              <span className="fable" role="img" aria-label="Production quality">
                💪
              </span>
            )}
            {accountTag && (
              <span className="account-tag" title={accountTag[1]}>
                {accountTag[0]}
              </span>
            )}
          </button>
        )}
        <button
          ref={trigger}
          id={`actions-${project.id}`}
          className="more"
          aria-label={`Actions for ${project.name}`}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          onClick={() => setMenuOpen(true)}
        >
          <Icon>
            <path d="M2 3h8M2 6h8M2 9h8" />
          </Icon>
        </button>
        {menuOpen && (
          // Takes every click outside the open menu, the menu button's included: it only closes the menu.
          <div
            className="menu-backdrop"
            onMouseDown={(e) => {
              e.preventDefault();
              e.stopPropagation();
            }}
            onClick={(e) => {
              e.stopPropagation();
              closeMenu();
            }}
            onContextMenu={(e) => {
              e.preventDefault();
              e.stopPropagation();
              closeMenu();
            }}
          />
        )}
        {menuOpen && (
          <div
            ref={menu}
            role="menu"
            aria-label={`Actions for ${project.name}`}
            className="menu"
            onKeyDown={onMenuKeyDown}
            // Mousedown would blur the menu (WebKit does not focus a clicked button), so keep focus where it is.
            onMouseDown={(e) => e.preventDefault()}
            // Tab or Shift+Tab out of the menu, or the window losing focus, closes it.
            onBlur={(e) => {
              if (!menu.current?.contains(e.relatedTarget as Node | null)) setMenuOpen(false);
            }}
          >
            <button role="menuitem" tabIndex={-1} onClick={addFolder}>
              Add context…
            </button>
            <button
              role="menuitem"
              tabIndex={-1}
              onClick={() => {
                setMenuOpen(false);
                onAddRepo();
              }}
            >
              Add repository…
            </button>
            <button
              role="menuitem"
              tabIndex={-1}
              onClick={() => {
                setMenuOpen(false);
                onSelect();
                onConnect();
              }}
            >
              Add Remote Control session…
            </button>
            <button
              role="menuitem"
              tabIndex={-1}
              onClick={() => {
                setMenuOpen(false);
                onAddCloud();
              }}
            >
              Add Claude cloud session…
            </button>
            <button
              role="menuitem"
              tabIndex={-1}
              onClick={() => {
                setMenuOpen(false);
                onMetrics();
              }}
            >
              Metrics…
            </button>
            <button
              role="menuitem"
              tabIndex={-1}
              onClick={() => {
                setMenuOpen(false);
                onSettings();
              }}
            >
              Project settings…
            </button>
            <button role="menuitem" tabIndex={-1} onClick={archive}>
              Archive
            </button>
            <button
              role="menuitem"
              tabIndex={-1}
              onClick={() => {
                setMenuOpen(false);
                onDelete();
              }}
            >
              Delete project…
            </button>
            <hr />
            <button
              role="menuitemcheckbox"
              aria-checked={project.automatic}
              tabIndex={-1}
              title="Move to the next Claude account when one reaches its usage limit"
              onClick={(e) => {
                onToggleAutomatic();
                e.currentTarget.focus();
              }}
            >
              Automatic account switching
              <span className="switch" aria-hidden="true" />
            </button>
          </div>
        )}
      </div>
      {project.usage && (
        <div className="usage-bars" role="img" aria-label={usageText(project.usage)} title={usageText(project.usage)}>
          {project.usage.map((u, i) => (
            <div key={i}>
              <span style={{ width: `${Math.min(100, u)}%` }} />
            </div>
          ))}
        </div>
      )}
      {rows.length > 0 && (
        <div className="slide" data-open={projectSelected} inert={!projectSelected}>
        <ul className="sessions">
          {rows.map((r) => {
            const s = r.session;
            // The project's own row has no line of its own: its lists sit under the project's name, open while it is.
            if (r.project)
              return (
                <li key={r.key}>
                  <SessionPanel
                    project={project.id}
                    rowKey={r.key}
                    folders={project.folders.map((f) => f.path)}
                    onRemoveFolder={removeFolder}
                    addedFiles={project.files}
                    onAddFile={onAddFile}
                    onRemoveFile={async (path) => setError(await onRemoveFile(path))}
                    cwds={r.cwds}
                    open={projectSelected}
                    worktreePrsOnly={worktreePrsOnly}
                    sessionsFetches={sessionsFetches}
                    sessionsBusy={sessionsBusy}
                    view={view}
                    onView={onView}
                    onPrs={onPrs}
                    unread={unread}
                    workers={workers}
                    openWorker={openWorker}
                    onWorker={onWorker}
                  />
                </li>
              );
            const name = r.old
                ? s?.name ?? baseName(r.old.path)
                : s?.name ?? (r.cloud ? (r.cloud.path ? `${baseName(r.cloud.path)} (cloud)` : "Cloud session") : "Untitled session");
            const open = !!s && projectSelected && view?.session === r.key && hidden !== view;
            const selected = view?.session === r.key && view.pr === undefined && view.file === undefined && view.artifact === undefined;
            return (
              <li key={r.key}>
                <div className="row-line" title={(r.old ?? r.cloud)?.path || undefined}>
                  <AgentLine
                    name={name}
                    working={!!s?.working}
                    fable={!!s?.fable}
                                        mark={s ? undefined : <span className="ring" role="img" aria-label={r.cloud ? "Cloud session" : r.tmux ? "Starting" : "Not running"} />}
                    dot={<>{s?.asking && <Dot kind="asking" />}{unread.has(unreadKey.session(r.key)) && <Dot kind="unread" />}</>}
                    selected={selected}
                    expanded={s ? open : undefined}
                    // On the phone the row sits in the drawer over its pane, so a tap always goes to the pane.
                    onSelect={() => {
                      if (open && selected && !phoneLayout.matches) return setHidden(view);
                      onView({ session: r.key });
                      focusMessageBox();
                    }}
                  />
                  {r.old && <CopyAddressButton path={r.old.path} />}
                </div>
                {s && (
                  <SessionPanel
                    project={project.id}
                    session={s}
                    rowKey={r.key}
                    cwds={r.cwds}
                    open={open}
                    worktreePrsOnly={worktreePrsOnly}
                    sessionsFetches={sessionsFetches}
                    sessionsBusy={sessionsBusy}
                    view={view}
                    onView={onView}
                    onPrs={onPrs}
                    unread={unread}
                  />
                )}
              </li>
            );
          })}
        </ul>
        </div>
      )}
      {error && (
        <p id={errorId} className="error">
          {error}
        </p>
      )}
      {note && <p className={note.error ? "error" : "muted"}>{note.message}</p>}
    </li>
  );
}

export { NameField, ProjectRow };
