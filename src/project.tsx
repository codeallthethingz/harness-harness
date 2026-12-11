import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties, type FormEvent, type KeyboardEvent, type ReactNode } from "react";
import { invoke, isRemote, shown, UNREACHABLE } from "./transport";
import { copyText } from "./clipboard";
import { CopyIcon } from "./CopyIcon";
import { Fragment } from "react/jsx-runtime";
import { baseName, coldNote, collapsed, type Conflict, deklonkOn, focusMessageBox, type Folder, openLink, phoneLayout, plural, PR_CACHE_KEY, prCache, type Project, type PullRequest, QUEUE_LINK, queueConflicts, type QueueItem, readyToMerge, type Repo, type Row, type Session, setWorktrees, subscribeCollapsed, toggleCollapsed, unreadKey, useDraft, usePoll, useRefocus, useVerdicts, type View, type Worker, workOn } from "./util";
import { AgentIcon, ArtifactIcon, BranchIcon, CommentIcon, ContextIcon, ConversationIcon, ExternalIcon, FileIcon, Icon, PullIcon, ReviewIcon, TrashIcon, TreeIcon } from "./icons";
import { highlight, lowlight, Markdown } from "./markdown";
import { ChecksMark, RequestDialog } from "./diff";
import { SettingsForm } from "./settings";
import { Dot, RobotHead } from "./queue";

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

function ConnectDialog({
  sessions,
  linked,
  onToggle,
  onClose,
}: {
  sessions: (Session & { bridgeSessionId: string })[];
  linked: string[];
  onToggle: (sessionId: string, connected: boolean) => Promise<string | null>;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [error, setError] = useState<string | null>(null);

  // showModal gives Escape-to-close, a focus trap and focus return for free.
  useEffect(() => dialog.current?.showModal(), []);

  async function toggle(sessionId: string, connected: boolean) {
    setError(await onToggle(sessionId, connected));
  }

  return (
    <dialog ref={dialog} className="connect" aria-labelledby="connect-title" onClose={onClose}>
      <h2 id="connect-title">Connect to a Remote Control session</h2>
      {sessions.length === 0 ? (
        <p className="muted">No Claude sessions with Remote Control are running on this computer.</p>
      ) : (
        <ul className="list">
          {sessions.map((s) => (
            <li key={s.bridgeSessionId}>
              <label className="session">
                <input
                  type="checkbox"
                  checked={linked.includes(s.bridgeSessionId)}
                  onChange={(e) => toggle(s.bridgeSessionId, e.target.checked)}
                />
                <span>
                  <span>{s.name ?? "Untitled session"}</span>
                  <span className="muted">{s.cwd}</span>
                </span>
              </label>
            </li>
          ))}
        </ul>
      )}
      {error && <p className="error">{error}</p>}
      <button className="close" data-primary onClick={() => dialog.current?.close()}>
        Close
      </button>
    </dialog>
  );
}

// Kept for the app run, so the dialog suggests at once when opened again; refreshed on each open.
let repoCache: string[] = [];

// Restricted edit distance: insertions, deletions, substitutions and swaps of neighbours.
function editDistance(a: string, b: string): number {
  const d = Array.from({ length: a.length + 1 }, (_, i) => [i, ...Array<number>(b.length).fill(0)]);
  for (let j = 1; j <= b.length; j++) d[0][j] = j;
  for (let i = 1; i <= a.length; i++)
    for (let j = 1; j <= b.length; j++) {
      d[i][j] = Math.min(d[i - 1][j] + 1, d[i][j - 1] + 1, d[i - 1][j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
      if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) d[i][j] = Math.min(d[i][j], d[i - 2][j - 2] + 1);
    }
  return d[a.length][b.length];
}

// Best first, ignoring case: the name starts with the query; owner/name contains it; its letters
// appear in order with gaps; one typo (two from 5 letters, none under 3) against owner/name or
// the name, cut to the query's length give or take one letter. Ties keep gh's order.
function rankRepos(query: string, repos: string[]): string[] {
  const q = query.toLowerCase();
  const typos = q.length < 3 ? 0 : q.length < 5 ? 1 : 2;
  const inOrder = (s: string) => {
    let i = 0;
    for (const c of s) if (c === q[i]) i++;
    return i === q.length;
  };
  const typo = (s: string) =>
    [-1, 0, 1].some((n) => editDistance(q, s.slice(0, q.length + n)) <= typos);
  const rank = (repo: string) => {
    const full = repo.toLowerCase();
    const name = full.slice(full.indexOf("/") + 1);
    if (name.startsWith(q)) return 0;
    if (full.includes(q)) return 1;
    if (inOrder(full)) return 2;
    if (typos && (typo(full) || typo(name))) return 3;
    return 4;
  };
  return repos
    .map((repo) => ({ repo, rank: rank(repo) }))
    .filter((r) => r.rank < 4)
    .sort((a, b) => a.rank - b.rank)
    .map((r) => r.repo);
}

// Clones a GitHub repository into the project's folder. Suggests the repositories `gh` can see;
// any owner/name or clone URL can be typed instead.
function RepoDialog({ onAdd, onClose }: { onAdd: (repo: string) => Promise<string | null>; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [repo, setRepo] = useState("");
  const [repos, setRepos] = useState(repoCache);
  const [note, setNote] = useState<string | null>(null);
  const [cloning, setCloning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [listOpen, setListOpen] = useState(false);
  const [active, setActive] = useState(-1);

  // showModal focuses the field, the first control.
  useEffect(() => {
    dialog.current?.showModal();
    invoke<string[]>("repo_suggestions").then(
      (r) => setRepos((repoCache = r)),
      (e) => setNote(`No suggestions: ${e}`),
    );
  }, []);

  const typed = repo.trim().toLowerCase();
  // Nothing for a clone URL, nor once the text is a suggestion exactly.
  const matches =
    listOpen && !cloning && typed && !/^(https?:|git@|ssh:)/.test(typed) && !repos.some((r) => r.toLowerCase() === typed)
      ? rankRepos(typed, repos).slice(0, 8)
      : [];
  const highlighted = matches[active];

  function pick(r: string) {
    setRepo(r);
    setListOpen(false);
  }

  function onKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (!matches.length) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      // Up from the first suggestion goes back to the typed text.
      setActive((a) => (e.key === "ArrowDown" ? Math.min(a + 1, matches.length - 1) : Math.max(a - 1, -1)));
    } else if (e.key === "Enter" && highlighted) {
      e.preventDefault();
      pick(highlighted);
    } else if (e.key === "Escape") {
      e.preventDefault();
      setListOpen(false);
    }
  }

  async function add(e: FormEvent) {
    e.preventDefault();
    if (!repo.trim() || cloning) return;
    setCloning(true);
    const err = await onAdd(repo.trim());
    if (!err) return dialog.current?.close();
    setError(err);
    setCloning(false);
  }

  return (
    <dialog
      ref={dialog}
      className="connect repo-dialog"
      aria-labelledby="repo-title"
      onClose={onClose}
      // Escape waits for the clone, so its result is not lost, and closes an open list first.
      onCancel={(e) => (cloning || matches.length) && e.preventDefault()}
    >
      <h2 id="repo-title">Add repository</h2>
      <form onSubmit={add}>
        <label className="repo-label" htmlFor="repo-input">
          Repository
        </label>
        <div className="repo-field">
          <input
            id="repo-input"
            role="combobox"
            aria-expanded={matches.length > 0}
            aria-controls="repo-options"
            aria-autocomplete="list"
            aria-activedescendant={highlighted ? `repo-option-${active}` : undefined}
            placeholder="owner/name or clone URL"
            autoComplete="off"
            spellCheck={false}
            // Read-only, not disabled, so focus stays in the field while cloning.
            readOnly={cloning}
            value={repo}
            onChange={(e) => {
              setRepo(e.target.value);
              setListOpen(true);
              setActive(-1);
            }}
            onKeyDown={onKeyDown}
            onBlur={() => setListOpen(false)}
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? "repo-error" : undefined}
          />
          <ul id="repo-options" role="listbox" aria-label="Suggestions" className="repo-options" hidden={!matches.length}>
            {matches.map((r, i) => (
              <li
                key={r}
                id={`repo-option-${i}`}
                role="option"
                aria-selected={i === active}
                // Keeps focus in the field, so its blur does not close the list before the click.
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => pick(r)}
              >
                {r}
              </li>
            ))}
          </ul>
        </div>
        {note && <p className="muted repo-note">{note}</p>}
        {error && (
          <p id="repo-error" className="error">
            {error}
          </p>
        )}
        <div className="settings-row settings-actions">
          <button type="button" className="close" disabled={cloning} onClick={() => dialog.current?.close()}>
            Cancel
          </button>
          <button className="close" disabled={!repo.trim() || cloning} data-primary>
            {cloning ? "Cloning…" : "Add"}
          </button>
        </div>
      </form>
    </dialog>
  );
}

type FolderOptions = { location: string; folders: { name: string; path: string }[] };

// "Add folder" on the phone, where the Mac's folder picker cannot open: every folder inside the folders location set
// in Settings is listed at once, and typing filters them. Folders already in the project are left out.
function FolderDialog({
  folders,
  onAdd,
  onClose,
}: {
  folders: Folder[];
  onAdd: (path: string) => Promise<string | null>;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [options, setOptions] = useState<FolderOptions | null>(null);
  const [filter, setFilter] = useState("");
  const [active, setActive] = useState(-1);
  const [adding, setAdding] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Focus goes back here on close when it is still on the page, as the empty project's Add folder button is.
  const [before] = useState(() => document.activeElement as HTMLElement | null);
  // On a phone, focus in the field would bring the keyboard up over the list, so the dialog takes it instead.
  const [phone] = useState(() => matchMedia("(max-width: 700px)").matches);

  useEffect(() => {
    dialog.current?.showModal();
    dialog.current?.focus();
    invoke<FolderOptions>("folder_options").then(setOptions, (e) => setError(String(e)));
    return () => void (before?.isConnected && before.focus());
  }, [before]);

  const typed = filter.trim().toLowerCase();
  const matches = (options?.folders ?? []).filter(
    (o) => !folders.some((f) => f.path === o.path) && o.name.toLowerCase().includes(typed),
  );
  const highlighted = matches[active] ?? (matches.length === 1 ? matches[0] : undefined);

  async function add(path: string) {
    if (adding) return;
    setAdding(true);
    setError(null);
    const err = await onAdd(path);
    if (!err) return dialog.current?.close();
    setError(err);
    setAdding(false);
  }

  function onKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      setActive((a) => (e.key === "ArrowDown" ? Math.min(a + 1, matches.length - 1) : Math.max(a - 1, -1)));
    } else if (e.key === "Enter" && highlighted) {
      e.preventDefault();
      add(highlighted.path);
    }
  }

  return (
    <dialog
      ref={dialog}
      // Focusable, so the phone can put focus on the dialog instead of the field.
      tabIndex={-1}
      className="connect"
      aria-labelledby="folder-title"
      aria-describedby="folder-location"
      onClose={onClose}
      // Escape waits for the folder to be added, so its result is not lost.
      onCancel={(e) => adding && e.preventDefault()}
    >
      <h2 id="folder-title">Add context</h2>
      {options ? (
        <p id="folder-location" className="muted repo-note">
          Folders in {options.location}
        </p>
      ) : (
        !error && (
          <p id="folder-location" className="muted repo-note">
            Loading folders…
          </p>
        )
      )}
      {options && options.folders.length > 0 && (
        <>
          <input
            aria-label="Filter folders"
            // Shown once the folders have loaded, so showModal could not focus it.
            autoFocus={!phone}
            role="combobox"
            aria-expanded={matches.length > 0}
            aria-controls="folder-options"
            aria-autocomplete="list"
            aria-activedescendant={matches[active] ? `folder-option-${active}` : undefined}
            placeholder="Filter"
            autoComplete="off"
            spellCheck={false}
            readOnly={adding}
            value={filter}
            onChange={(e) => {
              setFilter(e.target.value);
              setActive(-1);
            }}
            onKeyDown={onKeyDown}
          />
          <ul id="folder-options" role="listbox" aria-label="Folders" className="repo-options folder-options">
            {matches.map((o, i) => (
              <li
                key={o.path}
                id={`folder-option-${i}`}
                role="option"
                aria-selected={i === active}
                // Keeps focus in the field.
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => add(o.path)}
              >
                {o.name}
              </li>
            ))}
          </ul>
          {!matches.length && (
            <p className="muted repo-note">
              {typed ? "No folders match." : `Every folder in ${options.location} is already in this project.`}
            </p>
          )}
        </>
      )}
      {options && !options.folders.length && <p className="muted">No folders in {options.location}.</p>}
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        <button type="button" className="close" disabled={adding} onClick={() => dialog.current?.close()}>
          Cancel
        </button>
      </div>
    </dialog>
  );
}

type DirEntry = { name: string; path: string; dir: boolean };

// `s` with `key` added, or taken out if it was there.
function toggled(s: Set<string>, key: string) {
  const next = new Set(s);
  if (!next.delete(key)) next.add(key);
  return next;
}

// The files and folders in `dir` (none for null), from browse_files: null while loading, or the error message.
function useDir(id: string, dir: string | null) {
  const [entries, setEntries] = useState<DirEntry[] | string | null>(null);
  useEffect(() => {
    setEntries(null);
    if (dir === null) return;
    let stale = false;
    invoke<DirEntry[]>("browse_files", { id, dir }).then(
      (e) => !stale && setEntries(e),
      (e) => !stale && setEntries(String(e)),
    );
    return () => void (stale = true);
  }, [id, dir]);
  return entries;
}

// The files and folders under a working tree or context row of the session panel, `depth` steps in. A folder
// loads when it opens and opens in place; a file opens in the main area.
function FileTree({
  project,
  dir,
  depth,
  current,
  onOpen,
}: {
  project: string;
  dir: string;
  depth: number;
  // The file open in the main area, if it came from a file tree.
  current?: string;
  onOpen: (path: string, name: string) => void;
}) {
  const entries = useDir(project, dir);
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const indent = { "--depth": depth } as CSSProperties;
  if (!Array.isArray(entries) || !entries.length)
    return (
      <p className="muted file-tree-note" style={indent}>
        {entries === null ? "Loading…" : typeof entries === "string" ? entries : "Nothing to show in this folder."}
      </p>
    );
  return (
    <ul className="file-tree">
      {entries.map((e) => (
        <li key={e.path} title={e.path}>
          <button
            className={e.dir ? "item tree" : "item tree-file"}
            style={indent}
            aria-expanded={e.dir ? expanded.has(e.path) : undefined}
            aria-current={!e.dir && current === e.path ? "true" : undefined}
            onClick={() => (e.dir ? setExpanded(toggled(expanded, e.path)) : onOpen(e.path, e.name))}
          >
            <span className="expand" aria-hidden="true">
              {e.dir && (expanded.has(e.path) ? "−" : "+")}
            </span>
            <span className="label">{e.name}</span>
          </button>
          {e.dir && expanded.has(e.path) && <FileTree project={project} dir={e.path} depth={depth + 1} current={current} onOpen={onOpen} />}
        </li>
      ))}
    </ul>
  );
}

// The Important files +: starts at the project's contexts, and steps into folders until a file is picked. Built in
// the page, not the Mac's file picker, so the phone can use it too. The Mac hides what git ignores and dot-folders.
function FileDialog({ project, onAdd, onClose }: { project: Project; onAdd: (path: string) => Promise<string | null>; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  // null at the list of contexts.
  const [dir, setDir] = useState<string | null>(null);
  const loaded = useDir(project.id, dir);
  const entries = dir === null ? project.folders.map((f) => ({ name: baseName(f.path), path: f.path, dir: true })) : Array.isArray(loaded) ? loaded : null;
  const [adding, setAdding] = useState(false);
  // Adding's error; cleared on moving to another folder, like the folder's own.
  const [addError, setAddError] = useState<string | null>(null);
  const error = addError ?? (typeof loaded === "string" ? loaded : null);
  const [before] = useState(() => document.activeElement as HTMLElement | null);

  useEffect(() => {
    dialog.current?.showModal();
    dialog.current?.focus();
    return () => void (before?.isConnected && before.focus());
  }, [before]);

  useEffect(() => setAddError(null), [dir]);

  async function pick(e: DirEntry) {
    if (e.dir) return setDir(e.path);
    if (adding) return;
    setAdding(true);
    setAddError(null);
    const err = await onAdd(e.path);
    if (!err) return dialog.current?.close();
    setAddError(err);
    setAdding(false);
  }

  // Up past a context goes back to the list of contexts.
  function up() {
    const parent = dir?.replace(/\/[^/]*$/, "") || "/";
    setDir(project.folders.some((f) => parent === f.path || parent.startsWith(`${f.path}/`)) ? parent : null);
  }

  return (
    <dialog
      ref={dialog}
      tabIndex={-1}
      className="connect"
      aria-labelledby="file-title"
      aria-describedby="file-location"
      onClose={onClose}
      onCancel={(e) => adding && e.preventDefault()}
    >
      <h2 id="file-title">Add an important file</h2>
      <p id="file-location" className="muted repo-note">
        {dir ?? "Contexts"}
      </p>
      {dir !== null && (
        <button type="button" className="close" disabled={adding} onClick={up}>
          Up
        </button>
      )}
      {entries && entries.length > 0 && (
        <ul aria-label={dir === null ? "Contexts" : "Files and folders"} className="repo-options folder-options file-options">
          {entries.map((e) => (
            <li key={e.path}>
              <button type="button" disabled={adding} onClick={() => pick(e)}>
                {e.dir ? `${e.name}/` : e.name}
              </button>
            </li>
          ))}
        </ul>
      )}
      {entries && !entries.length && <p className="muted">{dir === null ? "This project has no contexts yet." : "Nothing to show in this folder."}</p>}
      {!entries && !error && <p className="muted">Loading…</p>}
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        <button type="button" className="close" disabled={adding} onClick={() => dialog.current?.close()}>
          Cancel
        </button>
      </div>
    </dialog>
  );
}

// Starts a cloud session in one of the project's folders, or the home folder if it has none: mainly to resume an existing cloud session
// here with `claude --teleport` from its claude.ai/code link (a bare session ID also works), or `claude --cloud` for a new one from a task description.
function CloudDialog({
  project,
  folders,
  onStart,
  onClose,
}: {
  project: string;
  folders: Folder[];
  onStart: (path: string, text: string) => Promise<string | null>;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [text, setText] = useDraft(project, "cloud");
  const [path, setPath] = useState(folders[0]?.path ?? "");
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // showModal would focus the link above the field; put focus in the field instead.
  useEffect(() => {
    dialog.current?.showModal();
    input.current?.focus();
  }, []);

  async function start(e: FormEvent) {
    e.preventDefault();
    if (!text.trim() || starting) return;
    setStarting(true);
    const err = await onStart(path, text.trim());
    if (!err) return setText(""), dialog.current?.close();
    setError(err);
    setStarting(false);
  }

  return (
    <dialog ref={dialog} className="connect" aria-labelledby="cloud-title" onClose={onClose}>
      <h2 id="cloud-title">Add Claude cloud session</h2>
      <form onSubmit={start}>
        <p className="muted">
          Open{" "}
          <a
            href="https://claude.ai/code"
            onClick={(e) => (e.preventDefault(), invoke("open_url", { url: "https://claude.ai/code" }))}
          >
            your cloud sessions
          </a>
          , open the one you want, and paste its address here.
        </p>
        <label className="repo-label" htmlFor="cloud-input">
          Session address
        </label>
        <input
          ref={input}
          id="cloud-input"
          placeholder="https://claude.ai/code/session_…"
          autoComplete="off"
          spellCheck={false}
          readOnly={starting}
          value={text}
          onChange={(e) => setText(e.target.value)}
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? "cloud-hint cloud-error" : "cloud-hint"}
        />
        <p id="cloud-hint" className="muted">
          Or type a task to start a new cloud session.
        </p>
        {folders.length > 1 && (
          <div className="settings-row">
            <label>
              Run in{" "}
              <select value={path} disabled={starting} onChange={(e) => setPath(e.target.value)}>
                {folders.map((f) => (
                  <option key={f.path} value={f.path}>
                    {baseName(f.path)}
                  </option>
                ))}
              </select>
            </label>
          </div>
        )}
        {error && (
          <p id="cloud-error" className="error">
            {error}
          </p>
        )}
        <div className="settings-row settings-actions">
          <button type="button" className="close" disabled={starting} onClick={() => dialog.current?.close()}>
            Cancel
          </button>
          <button className="close" disabled={!text.trim() || starting} data-primary>
            {starting ? "Starting…" : "Start"}
          </button>
        </div>
      </form>
    </dialog>
  );
}

// The account choice that means Automatic; accounts::AUTO in Rust.
const AUTO = "@auto";
// `account` is AUTO, "" for the main login, or a saved account; `accounts` are the saved names to choose from.
type ProjectSettings = { instructions: string; account: string; accounts: string[] };

// The queue item that asks a worker to move a project's instructions into its repository's CLAUDE.md.
const moveToClaudeMdPrompt = (path: string, text: string) => `Please add the standing instructions below to the CLAUDE.md at the root of the repository in ${path}. Create CLAUDE.md if it does not exist.

Background: the user wrote these instructions in the Harness app, which until now added them to the startup rules of every Claude Code session it started in this project, so you may recognise them from your own rules. They are not in CLAUDE.md yet. The app has now removed them from its settings, so CLAUDE.md will be the only place they live.

- Put each instruction where it fits in the file's existing sections instead of appending everything at the end. Keep the user's wording unless it must change to fit.
- Leave out anything CLAUDE.md already says.
- Work as you normally do: make the change on a new branch, open a pull request, and leave the merge to the user.

The instructions are everything between the BEGIN and END lines:

----- BEGIN INSTRUCTIONS -----
${text}
----- END INSTRUCTIONS -----`;

// `onAccount` stores a changed account.
function ProjectSettingsDialog({
  project,
  onAccount,
  onClose,
}: {
  project: Project;
  onAccount: (account: string) => Promise<void>;
  onClose: () => void;
}) {
  const [choice, setChoice] = useState<string | null>(null);
  const [moving, setMoving] = useState(false);
  const [moveError, setMoveError] = useState<string | null>(null);
  const [moved, setMoved] = useState(false);
  const target = project.folders.find((f) => f.path === choice) ?? project.folders[0];

  async function move(settings: ProjectSettings, setSettings: (s: ProjectSettings) => void) {
    if (!target) return;
    setMoving(true);
    setMoveError(null);
    setMoved(false);
    try {
      await invoke("add_queue_item", { project: project.id, text: moveToClaudeMdPrompt(target.path, settings.instructions), images: [] });
    } catch (e) {
      setMoveError(String(e));
      setMoving(false);
      return;
    }
    setMoved(true);
    setSettings({ ...settings, instructions: "" });
    try {
      await invoke("save_project_settings", { id: project.id, instructions: "" });
    } catch (e) {
      setMoveError(`Added to the queue, but clearing the saved instructions failed: ${e}`);
    }
    setMoving(false);
  }

  return (
    <SettingsForm
      title={`${project.name} settings`}
      load={() =>
        Promise.all([
          invoke<{ instructions: string }>("get_project_settings", { id: project.id }),
          invoke<string[]>("list_claude_accounts"),
        ]).then(([s, accounts]) => ({ ...s, account: project.automatic ? AUTO : project.account ?? "", accounts }))
      }
      save={async (s) => {
        await invoke("save_project_settings", { id: project.id, instructions: s.instructions });
        if (s.account !== (project.automatic ? AUTO : project.account ?? "")) await onAccount(s.account);
      }}
      onClose={onClose}
      actions={(settings, setSettings) => (
        <span className="settings-move">
          {project.folders.length > 1 && (
            <select aria-label="Folder whose CLAUDE.md gets the text" value={target?.path} onChange={(e) => setChoice(e.target.value)}>
              {project.folders.map((o) => (
                <option key={o.path} value={o.path}>
                  {baseName(o.path)}
                </option>
              ))}
            </select>
          )}
          <button
            className="close"
            disabled={!target || !settings?.instructions.trim() || moving}
            onClick={() => settings && move(settings, setSettings)}
          >
            {moving ? "Adding…" : "Move to CLAUDE.md"}
          </button>
        </span>
      )}
    >
      {(settings, setSettings) => (
        <>
          <h3 id="instructions-title">Project-specific instructions</h3>
          <p id="instructions-help" className="muted">
            These instructions are given to every agent Harness starts in this project, after the app-wide rules.
          </p>
          <p id="instructions-running" className="muted">
            Agents that are already running keep the instructions they were started with.
          </p>
          <textarea
            aria-labelledby="instructions-title"
            aria-describedby="instructions-help instructions-running"
            spellCheck={false}
            // Read-only, not disabled, while loading, so showModal still puts focus here.
            readOnly={!settings}
            value={settings?.instructions ?? ""}
            onChange={(e) => settings && setSettings({ ...settings, instructions: e.target.value })}
          />
          {project.folders.length === 0 && <p className="muted">Add a folder to this project to move the text.</p>}
          <p className="muted" role="status">
            {moved && "Added to the queue. Its agent will open a pull request that adds this to CLAUDE.md."}
          </p>
          {moveError && <p className="error">{moveError}</p>}
          <div className="settings-row">
            <label>
              Claude account{" "}
              <select
                aria-describedby="account-help"
                disabled={!settings}
                value={settings?.account ?? ""}
                onChange={(e) => settings && setSettings({ ...settings, account: e.target.value })}
              >
                <option value={AUTO}>Automatic</option>
                <option value="">Main login</option>
                {settings?.accounts.map((a) => (
                  <option key={a} value={a}>
                    {a}
                  </option>
                ))}
              </select>
            </label>
          </div>
          {settings && settings.account !== AUTO && (
            <p className="muted" role="status">
              This project will always use {settings.account || "Main login"} and never switch to a backup account when it
              reaches its usage limit.
            </p>
          )}
          <p id="account-help" className="muted">
            Automatic starts sessions on the first account with usage left and moves to the next when one reaches its
            limit; the project's menu turns it on or off too. Agents already running keep their account; the ones started
            after saving use the new one. Sessions on an added account cannot use Remote Control or the claude.ai connectors.
          </p>
        </>
      )}
    </SettingsForm>
  );
}

// The artifact webview's calls, one at a time, so a hide never lands after the show that followed it.
let artifactCalls: Promise<unknown> = Promise.resolve();
function artifactCall(cmd: string, args: Record<string, unknown>) {
  const call = artifactCalls.then(() => invoke(cmd, args));
  artifactCalls = call.catch(() => {});
  return call;
}

// An artifact's claude.ai page: a native webview (see open_artifact in main.rs) laid over this placeholder. It draws
// above all HTML, so it hides while a dialog or menu is open, and when the view changes.
function ArtifactView({ url }: { url: string }) {
  const box = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    const el = box.current!;
    let covered = false;
    // Also covered when the phone layout shows the sidebar and hides the main area.
    const isCovered = () => !!document.querySelector("dialog[open], [role=menu]") || getComputedStyle(el).visibility === "hidden";
    const place = () => {
      covered = isCovered();
      const r = el.getBoundingClientRect();
      artifactCall("place_artifact", { bounds: covered ? null : [r.x, r.y, r.width, r.height] });
    };
    const r = el.getBoundingClientRect();
    setError(null);
    artifactCall("open_artifact", { url, bounds: [r.x, r.y, r.width, r.height] }).then(place, (e) => setError(String(e)));
    const resize = new ResizeObserver(place);
    resize.observe(el);
    window.addEventListener("resize", place);
    // Every DOM change lands here; only a dialog or menu opening or closing, or the main area hiding, moves the webview.
    const overlays = new MutationObserver(() => {
      if (covered !== isCovered()) place();
    });
    overlays.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["open", "class"] });
    return () => {
      resize.disconnect();
      window.removeEventListener("resize", place);
      overlays.disconnect();
      artifactCall("place_artifact", { bounds: null });
    };
  }, [url]);
  return <div ref={box} className="pane">{error && <p className="error">{error}</p>}</div>;
}

// A Markdown file in a session's folder, read-only, refreshed every 2 seconds so the agent's edits
// show. An unchanged answer draws nothing new, so the reader keeps their place.
// `tree`: the file came from a file tree in the session panel; it may be any file in the project's folders or their
// working trees. Only Markdown is rendered; any other file shows as plain text.
// Whole-file syntax colouring; memo on text and path so the 2-second poll does not highlight a 256 KB file again.
function FileText({ text, path }: { text: string; path: string }) {
  const ext = /\.([^./]+)$/.exec(path)?.[1]?.toLowerCase();
  const lang = ext && lowlight.registered(ext) ? ext : null;
  const body = useMemo(() => (lang ? highlight(lang, text) : text), [lang, text]);
  return <pre className="file-text">{body}</pre>;
}

// Copies the file's text; the icon turns to a tick for a second.
function CopyFileButton({ text }: { text: string }) {
  const [done, setDone] = useState(false);
  return (
    <button
      className="copy-file"
      aria-label={done ? "Copied" : "Copy"}
      title={done ? "Copied" : "Copy"}
      onClick={async (ev) => {
        if (!(await copyText(text, ev.currentTarget.parentElement!))) return;
        setDone(true);
        setTimeout(() => setDone(false), 1000);
      }}
    >
      <CopyIcon done={done} />
    </button>
  );
}

function FileView({ cwd, path, name, project, tree, onSent }: { cwd: string; path: string; name: string; project: string; tree?: boolean; onSent: () => void }) {
  const [file] = usePoll<{ text: string; truncated: boolean }>(tree ? "read_file" : "read_markdown", cwd, true, 2000, undefined, path, 0, project);
  const [asking, setAsking] = useState(false);
  // Focus returns here when the dialog closes; WebKit does not focus a button on click, so it is not
  // read from document.activeElement.
  const button = useRef<HTMLButtonElement>(null);

  if (file === null) return <p className="muted">Loading…</p>;
  if (typeof file === "string") return <p className="muted">{file}</p>;
  return (
    <div className="pane file-view">
      <header className="diff-head">
        <h2>{name}</h2>
        <div className="actions">
          <CopyFileButton text={file.text} />
          <button ref={button} className="primary" onClick={() => setAsking(true)}>
            Request changes
          </button>
        </div>
      </header>
      <div className="log" tabIndex={0} aria-label={`Contents of ${name}`}>
        {/\.(md|markdown)$/i.test(path) ? <Markdown text={file.text} /> : <FileText text={file.text} path={path} />}
        {file.truncated && <p className="muted">This file is longer than 256 KB; the rest is not shown.</p>}
      </div>
      {asking && (
        <RequestDialog
          project={project}
          draft={`request:${path}`}
          label={`What should change in ${name}?`}
          note="Added to the bottom of the project's queue."
          onSend={(text) => invoke("add_queue_item", { project, text: `${path}: ${text}`, images: [] })}
          onSent={onSent}
          onClose={() => {
            setAsking(false);
            button.current?.focus();
          }}
        />
      )}
    </div>
  );
}


// Confirms deleting a project. Cancel comes first, so it has the focus and Enter on opening does not delete.
function DeleteDialog({ project, onDelete, onClose }: { project: Project; onDelete: () => Promise<string | null>; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const folders = project.folders.map((f) => f.path);

  useEffect(() => dialog.current?.showModal(), []);

  // On success the parent closes the dialog by unmounting it.
  async function remove() {
    setDeleting(true);
    setError(await onDelete());
    setDeleting(false);
  }

  return (
    <dialog
      ref={dialog}
      className="connect"
      aria-labelledby="delete-title"
      onClose={onClose}
      onCancel={(e) => deleting && e.preventDefault()}
    >
      <h2 id="delete-title">Delete {project.name}?</h2>
      <p>
        This removes the project from Harness and cannot be undone. Archive hides a project and lets you restore it
        later.
      </p>
      <p>
        Its folders and repositories stay on disk, including any repository Harness cloned for it. Nothing in them is
        deleted.
      </p>
      {folders.length > 0 && folders.length <= 5 && (
        <ul className="list delete-folders">
          {folders.map((f) => (
            <li key={f} className="muted">
              {f}
            </li>
          ))}
        </ul>
      )}
      {folders.length > 5 && <p className="muted">The project has {folders.length} folders.</p>}
      <p>Sessions that are running keep running in tmux, but no longer appear in Harness.</p>
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        <button type="button" className="close" disabled={deleting} onClick={() => dialog.current?.close()}>
          Cancel
        </button>
        <button type="button" className="close" disabled={deleting} data-primary onClick={remove}>
          {deleting ? "Deleting…" : "Delete project"}
        </button>
      </div>
    </dialog>
  );
}

function ArchiveDialog({ project, onArchive, onClose }: { project: Project; onArchive: () => Promise<string | null>; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [archiving, setArchiving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => dialog.current?.showModal(), []);

  // On success the parent closes the dialog by unmounting it.
  async function archive() {
    setArchiving(true);
    setError(await onArchive());
    setArchiving(false);
  }

  return (
    <dialog
      ref={dialog}
      className="connect"
      aria-labelledby="archive-title"
      onClose={onClose}
      onCancel={(e) => archiving && e.preventDefault()}
    >
      <h2 id="archive-title">Archive {project.name}?</h2>
      <p>
        This stops the project's queue workers, its conversations and its cloud sessions. Any work they are doing is
        interrupted.
      </p>
      <p>Unarchiving brings the project back with its queue.</p>
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        <button type="button" className="close" disabled={archiving} onClick={() => dialog.current?.close()}>
          Cancel
        </button>
        <button type="button" className="close" disabled={archiving} data-primary onClick={archive}>
          {archiving ? "Archiving…" : "Archive"}
        </button>
      </div>
    </dialog>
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

export { ArchiveDialog, ArtifactView, CloudDialog, ConnectDialog, DeleteDialog, FileDialog, FileView, FolderDialog, NameField, ProjectRow, ProjectSettingsDialog, RepoDialog };
