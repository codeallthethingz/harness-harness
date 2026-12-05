import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Terminal, type ITerminalOptions } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";

type Project = {
  id: string;
  name: string;
  archived: boolean;
  created_at: string;
  updated_at: string;
  session_ids: string[];
};

// A Claude Code session on this computer with Remote Control on.
type Session = {
  pid: number;
  bridgeSessionId: string;
  name: string | null;
  cwd: string;
  working: boolean;
  sessionId: string | null;
  // The tmux session Claude Code runs in, or null when it is not inside tmux.
  tmuxSession: string | null;
  fable: boolean;
  agents: Agent[];
};

type Agent = {
  name: string;
  working: boolean;
  fable: boolean;
  closed?: boolean;
  // A teammate's tmux pane id while it is open.
  pane?: string | null;
  // Passed back to transcript_log to read the agent's transcript.
  transcript?: string | null;
};

// What the main area shows: a session (by bridgeSessionId), or one of its agents by name.
type View = { session: string; agent?: string };

const TERMINAL_OPTIONS: ITerminalOptions = {
  fontFamily: 'ui-monospace, Menlo, monospace',
  fontSize: 12,
  // tmux keeps the scrollback; 0 also stops the fit addon reserving a scrollbar's width on the right.
  scrollback: 0,
  theme: {
    background: "#1c1c1e",
    foreground: "#e7e5e4",
    cursor: "#60a5fa",
    selectionBackground: "#1e3a5f",
  },
};

// An xterm in `el` that refits whenever `el` changes size, including when it is unhidden.
function mountTerminal(el: HTMLElement, options: ITerminalOptions) {
  const term = new Terminal({ ...TERMINAL_OPTIONS, ...options });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(el);
  const refit = () => {
    const d = el.offsetWidth > 0 && fit.proposeDimensions();
    if (d) term.resize(d.cols, d.rows);
  };
  const observer = new ResizeObserver(refit);
  observer.observe(el);
  return {
    term,
    dispose: () => {
      observer.disconnect();
      term.dispose();
    },
  };
}

// A live, typeable terminal attached to a tmux session. Stays mounted while hidden so switching is instant.
function SessionTerminal({ tmuxSession, shown }: { tmuxSession: string; shown: boolean }) {
  const el = useRef<HTMLDivElement>(null);
  const term = useRef<Terminal | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const { term: t, dispose } = mountTerminal(el.current!, {});
    term.current = t;
    // A fresh id per mount, so a quick remount cannot close the terminal it just opened.
    const id = crypto.randomUUID();
    const output = new Channel<ArrayBuffer>();
    let live = true;
    output.onmessage = (bytes) => live && t.write(new Uint8Array(bytes));
    const fail = (e: unknown) => setError(String(e));
    invoke("open_terminal", { id, session: tmuxSession, rows: t.rows, cols: t.cols, onOutput: output }).then(
      () => {
        // Catch up on any refit that happened while it was opening.
        invoke("resize_terminal", { id, rows: t.rows, cols: t.cols }).catch(fail);
      },
      fail,
    );
    const data = t.onData((d) => invoke("write_terminal", { id, data: d }).catch(fail));
    const resize = t.onResize(({ rows, cols }) => invoke("resize_terminal", { id, rows, cols }).catch(() => {}));
    return () => {
      live = false;
      data.dispose();
      resize.dispose();
      dispose();
      term.current = null;
      invoke("close_terminal", { id }).catch(() => {});
    };
  }, [tmuxSession]);

  useEffect(() => {
    if (shown) term.current?.focus();
  }, [shown]);

  return (
    <div className="pane" hidden={!shown}>
      {error && <p className="error">{error}</p>}
      <div ref={el} className="term" />
    </div>
  );
}

// What a teammate's tmux pane shows, redrawn about twice a second. Read-only: nothing is typed into it.
function PaneView({ pane }: { pane: string }) {
  const el = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const { term, dispose } = mountTerminal(el.current!, { disableStdin: true, cursorBlink: false });
    let stopped = false;
    async function draw() {
      try {
        const text = await invoke<string>("capture_pane", { pane });
        if (stopped) return;
        // Clear, home, hide the cursor, then the captured screen.
        term.write("\x1b[2J\x1b[3J\x1b[H\x1b[?25l" + text.replace(/\n$/, "").replace(/\n/g, "\r\n"));
        setError(null);
      } catch (e) {
        if (!stopped) setError(String(e));
      }
    }
    draw();
    const timer = setInterval(draw, 500);
    return () => {
      stopped = true;
      clearInterval(timer);
      dispose();
    };
  }, [pane]);

  return (
    <div className="pane">
      {error && <p className="error">{error}</p>}
      <div ref={el} className="term" />
    </div>
  );
}

// An in-process sub-agent's transcript as a plain log, newest at the bottom, refreshed every second.
function LogView({ sessionId, transcript }: { sessionId: string; transcript: string }) {
  const el = useRef<HTMLPreElement>(null);
  const [log, setLog] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let stopped = false;
    const load = () =>
      invoke<string>("transcript_log", { sessionId, transcript }).then(
        (l) => {
          if (!stopped) {
            setLog(l);
            setError(null);
          }
        },
        (e) => !stopped && setError(String(e)),
      );
    load();
    const timer = setInterval(load, 1000);
    return () => {
      stopped = true;
      clearInterval(timer);
    };
  }, [sessionId, transcript]);

  // Follow new lines unless the reader has scrolled up.
  const atBottom = useRef(true);
  useEffect(() => {
    if (atBottom.current && el.current) el.current.scrollTop = el.current.scrollHeight;
  }, [log]);

  return (
    <div className="pane">
      {error && <p className="error">{error}</p>}
      <pre
        ref={el}
        className="log"
        tabIndex={0}
        aria-label="Sub-agent transcript"
        onScroll={(e) => {
          const p = e.currentTarget;
          atBottom.current = p.scrollHeight - p.scrollTop - p.clientHeight < 8;
        }}
      >
        {log || "No messages yet."}
      </pre>
    </div>
  );
}

const Orb = () => <span className="orb" role="img" aria-label="Connected" />;

// A session or sub-agent line in the sidebar; the name truncates, the marks do not.
function AgentLine({
  name,
  working,
  fable,
  closed,
  waiting,
  selected,
  onSelect,
  icon,
}: Pick<Agent, "name" | "working" | "fable" | "closed"> & {
  waiting?: boolean;
  selected: boolean;
  onSelect: () => void;
  icon?: ReactNode;
}) {
  return (
    <button
      className={closed ? "line closed" : "line"}
      aria-current={selected ? "true" : undefined}
      onClick={onSelect}
    >
      {closed ? (
        <span className="ring" role="img" aria-label="Closed" />
      ) : working ? (
        <span className="spinner" role="img" aria-label="Working" />
      ) : waiting ? (
        <span className="hourglass" role="img" aria-label="Waiting for a sub-agent">
          ⏳
        </span>
      ) : (
        <span className="orb" role="img" aria-label="Ready" />
      )}
      <span className="label">{name}</span>
      {fable && (
        <span className="fable" role="img" aria-label="Fable">
          🧠
        </span>
      )}
      {icon}
    </button>
  );
}

// 12px line icons that mark a panel row's type, drawn in the text colour.
function Icon({ children }: { children: ReactNode }) {
  return (
    <svg
      className="icon"
      viewBox="0 0 12 12"
      width="12"
      height="12"
      aria-hidden="true"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      {children}
    </svg>
  );
}

const AgentIcon = () => (
  <Icon>
    <rect x="2" y="4" width="8" height="6" rx="1.5" />
    <path d="M6 4V2" />
    <circle cx="4.5" cy="7" r="0.5" />
    <circle cx="7.5" cy="7" r="0.5" />
  </Icon>
);

const TreeIcon = () => (
  <Icon>
    <path d="M1.5 3h3l1 1.2h5v5.3h-9z" />
  </Icon>
);

const PullIcon = () => (
  <Icon>
    <circle cx="3" cy="2.5" r="1.2" />
    <circle cx="3" cy="9.5" r="1.2" />
    <circle cx="9" cy="9.5" r="1.2" />
    <path d="M3 3.7v4.6M9 8.3V5a1.5 1.5 0 0 0-1.5-1.5H5.5M7 2 5.5 3.5 7 5" />
  </Icon>
);

const BranchIcon = () => (
  <Icon>
    <circle cx="3" cy="2.5" r="1.2" />
    <circle cx="3" cy="9.5" r="1.2" />
    <circle cx="9" cy="3.5" r="1.2" />
    <path d="M3 3.7v4.6M9 4.7c0 2.3-6 1.8-6 3.6" />
  </Icon>
);

type Repo = { worktrees: { path: string }[]; branches: { name: string; current: boolean }[] };
type PullRequest = { number: number; title: string; headRefName: string; url: string };

// Calls `cmd` for `cwd` now, then again `ms` after each answer while `open`, so calls never overlap
// and answer in order. Holds null until the first answer, then the result or the error message;
// keeps the last answer while closed, so the panel slides shut and reopens with it.
function usePoll<T>(cmd: string, cwd: string, open: boolean, ms: number) {
  const [result, setResult] = useState<T | string | null>(null);
  useEffect(() => {
    if (!open) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const load = () =>
      invoke<T>(cmd, { cwd })
        .then((r) => !stopped && setResult(r), (e) => !stopped && setResult(String(e)))
        .then(() => {
          if (!stopped) timer = setTimeout(load, ms);
        });
    load();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [cmd, cwd, open, ms]);
  return result;
}

const None = () => <li className="muted">None</li>;

// Slides open under the selected session: its agents, then the git working trees, pull requests and
// branches of the repository at its folder.
function SessionPanel({
  session,
  open,
  showClosed,
  view,
  onView,
}: {
  session: Session;
  open: boolean;
  showClosed: boolean;
  view: View | null;
  onView: (v: View) => void;
}) {
  const repo = usePoll<Repo>("git_repo", session.cwd, open, 5000);
  // shortcut: one GitHub API call per open panel every 5 s (~720/hour of gh's 5000/hour limit);
  // if that ever matters, use a longer interval or webhooks.
  const prs = usePoll<PullRequest[]>("pull_requests", session.cwd, open, 5000);
  const agents = showClosed ? session.agents : session.agents.filter((a) => !a.closed);
  const row = (key: string | number, label: ReactNode, icon: ReactNode, title?: string, className = "item") => (
    <li key={key} className={className} title={title}>
      <span className="label">{label}</span>
      {icon}
    </li>
  );
  const branchRow = (key: string, name: string, current: boolean, className?: string) =>
    row(
      key,
      <>
        {current && (
          <span className="current" role="img" aria-label="Checked out">
            ✓{" "}
          </span>
        )}
        {name}
      </>,
      <BranchIcon />,
      name,
      className,
    );
  const prBranches = new Set(Array.isArray(prs) ? prs.map((p) => p.headRefName) : []);

  return (
    <div className="slide" data-open={open} inert={!open}>
      <div className="panel">
        <h3>Agents</h3>
        <ul>
          {agents.map((a, i) => (
            <li key={i}>
              <AgentLine
                {...a}
                icon={<AgentIcon />}
                selected={view?.session === session.bridgeSessionId && view.agent === a.name}
                onSelect={() => onView({ session: session.bridgeSessionId, agent: a.name })}
              />
            </li>
          ))}
          {agents.length === 0 && <None />}
        </ul>
        {repo === null || typeof repo === "string" ? (
          <p className="muted">{repo ?? "Loading…"}</p>
        ) : (
          <>
            <h3>Working trees</h3>
            <ul>
              {repo.worktrees.map((w) =>
                row(w.path, w.path.split("/").pop() || w.path, <TreeIcon />, w.path),
              )}
              {repo.worktrees.length === 0 && <None />}
            </ul>
            <h3>Pull requests</h3>
            {prs === null || typeof prs === "string" ? (
              <p className="muted">{prs ?? "Loading…"}</p>
            ) : (
              <ul>
                {prs.map((p) => [
                  row(p.number, `#${p.number} ${p.title}`, <PullIcon />, p.title),
                  branchRow(
                    `${p.number}:branch`,
                    p.headRefName,
                    repo.branches.some((b) => b.current && b.name === p.headRefName),
                    "item sub",
                  ),
                ])}
                {prs.length === 0 && <None />}
              </ul>
            )}
            <h3>Branches</h3>
            <ul>
              {repo.branches.filter((b) => !prBranches.has(b.name)).map((b) => branchRow(b.name, b.name, b.current))}
              {repo.branches.every((b) => prBranches.has(b.name)) && <None />}
            </ul>
          </>
        )}
      </div>
    </div>
  );
}

// Resolves to null on success, or the error message to show.
type Submit = (name: string) => Promise<string | null>;

// Ref callback that focuses its element the next time it mounts after arm(),
// so focus lands somewhere sensible when an inline field or menu closes.
function useRefocus() {
  const armed = useRef(false);
  return {
    arm: () => {
      armed.current = true;
    },
    ref: (el: HTMLElement | null) => {
      if (el && armed.current) {
        armed.current = false;
        el.focus();
      }
    },
  };
}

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

  async function onKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key === "Enter" && !e.nativeEvent.isComposing) {
      e.preventDefault();
      setError(await onSubmit(value));
    } else if (e.key === "Escape") {
      e.preventDefault();
      onCancel();
    }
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
  sessions: Session[];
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
      <button className="close" onClick={() => dialog.current?.close()}>
        Close
      </button>
    </dialog>
  );
}

function ProjectRow({
  project,
  selected,
  linked,
  onSelect,
  onRename,
  onArchive,
  showClosed,
  onToggleClosed,
  view,
  onView,
}: {
  view: View | null;
  onView: (v: View) => void;
  project: Project;
  selected: boolean;
  linked: Session[];
  onSelect: () => void;
  onRename: Submit;
  onArchive: () => Promise<string | null>;
  showClosed: boolean;
  onToggleClosed: () => void;
}) {
  const [renaming, setRenaming] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const nameFocus = useRefocus();
  const errorId = `row-${project.id}-error`;

  useEffect(() => {
    if (menuOpen) menu.current?.querySelector("button")?.focus();
  }, [menuOpen]);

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

  return (
    <li
      className="row"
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
            aria-describedby={error ? errorId : undefined}
            onClick={onSelect}
            onDoubleClick={() => setRenaming(true)}
          >
            {linked.length > 0 && <Orb />}
            {project.name}
          </button>
        )}
        <button
          ref={trigger}
          className="more"
          aria-label={`Actions for ${project.name}`}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          // Keep focus in the open menu so its blur handler does not close it before this click toggles it.
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => (menuOpen ? closeMenu() : setMenuOpen(true))}
        >
          …
        </button>
        {menuOpen && (
          <div
            ref={menu}
            role="menu"
            aria-label={`Actions for ${project.name}`}
            className="menu"
            onKeyDown={onMenuKeyDown}
            // WebKit does not focus buttons on click, so stop mousedown from blurring the menu first.
            onMouseDown={(e) => e.preventDefault()}
            onBlur={(e) => {
              if (!menu.current?.contains(e.relatedTarget as Node | null)) setMenuOpen(false);
            }}
          >
            <button
              role="menuitem"
              tabIndex={-1}
              onClick={() => {
                setMenuOpen(false);
                setRenaming(true);
              }}
            >
              Rename
            </button>
            <button role="menuitem" tabIndex={-1} onClick={archive}>
              Archive
            </button>
            <button
              role="menuitemcheckbox"
              aria-checked={showClosed}
              tabIndex={-1}
              onClick={() => {
                onToggleClosed();
                closeMenu();
              }}
            >
              <span className="check" aria-hidden="true">
                {showClosed ? "✓" : ""}
              </span>
              Show recently closed
            </button>
          </div>
        )}
      </div>
      {linked.length > 0 && (
        <ul className="sessions">
          {linked.map((s) => (
              <li key={s.bridgeSessionId}>
                <AgentLine
                  name={s.name ?? "Untitled session"}
                  working={s.working}
                  fable={s.fable}
                  waiting={s.agents.some((a) => a.working && !a.closed)}
                  selected={view?.session === s.bridgeSessionId && !view.agent}
                  onSelect={() => onView({ session: s.bridgeSessionId })}
                />
                <SessionPanel
                  session={s}
                  open={view?.session === s.bridgeSessionId}
                  showClosed={showClosed}
                  view={view}
                  onView={onView}
                />
              </li>
          ))}
        </ul>
      )}
      {error && (
        <p id={errorId} className="error">
          {error}
        </p>
      )}
    </li>
  );
}

// shortcut: lives in the webview's localStorage, not the database, so it does not follow the
// projects to another machine; move it into the projects table if that matters.
const SHOW_CLOSED_KEY = "showClosed";

function readShowClosed(): string[] {
  try {
    return JSON.parse(localStorage.getItem(SHOW_CLOSED_KEY) ?? "[]");
  } catch {
    return [];
  }
}

// shortcut: same localStorage store as showClosed. A stale id needs no check: the selection is
// looked up in the project and session lists on every render, so it simply matches nothing.
const SELECTION_KEY = "selection";

function readSelection(): { project: string | null; view: View | null } {
  try {
    const s = JSON.parse(localStorage.getItem(SELECTION_KEY) ?? "null");
    return {
      project: typeof s?.project === "string" ? s.project : null,
      view: typeof s?.view?.session === "string" ? s.view : null,
    };
  } catch {
    return { project: null, view: null };
  }
}

export default function App() {
  const [projects, setProjects] = useState<Project[]>([]);
  const [saved] = useState(readSelection);
  const [selectedId, setSelectedId] = useState<string | null>(saved.project);
  const [creating, setCreating] = useState(false);
  const [archivedOpen, setArchivedOpen] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [unarchiveError, setUnarchiveError] = useState<{ id: string; message: string } | null>(null);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [connecting, setConnecting] = useState(false);
  const [showClosed, setShowClosed] = useState(readShowClosed);
  const [view, setView] = useState<View | null>(saved.view);
  const newFocus = useRefocus();

  useEffect(() => {
    try {
      localStorage.setItem(SELECTION_KEY, JSON.stringify({ project: selectedId, view }));
    } catch {}
  }, [selectedId, view]);

  const loadSessions = useCallback(
    () => invoke<Session[]>("list_remote_sessions").then(setSessions, () => setSessions([])),
    [],
  );

  // Poll so the orb goes out when a linked session ends.
  useEffect(() => {
    loadSessions();
    const timer = setInterval(loadSessions, 5000);
    return () => clearInterval(timer);
  }, [loadSessions]);

  const load = useCallback(
    () =>
      invoke<Project[]>("list_projects", { includeArchived: true }).then(
        (p) => {
          setProjects(p);
          setLoadError(null);
        },
        (e) => setLoadError(String(e)),
      ),
    [],
  );

  useEffect(() => {
    load();
  }, [load]);

  async function mutate(
    cmd: string,
    args: Record<string, unknown>,
    then?: (p: Project) => void,
  ): Promise<string | null> {
    try {
      const p = await invoke<Project>(cmd, args);
      then?.(p);
      await load();
      return null;
    } catch (e) {
      return String(e);
    }
  }

  function toggleClosed(id: string) {
    const next = showClosed.includes(id) ? showClosed.filter((x) => x !== id) : [...showClosed, id];
    setShowClosed(next);
    try {
      localStorage.setItem(SHOW_CLOSED_KEY, JSON.stringify(next));
    } catch {}
  }

  function stopCreating() {
    newFocus.arm();
    setCreating(false);
  }

  async function unarchive(id: string) {
    const message = await mutate("unarchive_project", { id });
    setUnarchiveError(message ? { id, message } : null);
  }

  const active = projects.filter((p) => !p.archived);
  const archived = projects.filter((p) => p.archived);
  const selected = active.find((p) => p.id === selectedId);
  const linkedRunning = (p: Project) => sessions.filter((s) => p.session_ids.includes(s.bridgeSessionId));
  // One terminal per linked running session in tmux, opened as soon as it appears.
  const linkedIds = new Set(active.flatMap((p) => p.session_ids));
  const terminals = sessions.filter((s) => s.tmuxSession && linkedIds.has(s.bridgeSessionId));
  const viewSession = selected && view ? linkedRunning(selected).find((s) => s.bridgeSessionId === view.session) : undefined;
  const viewAgent = view?.agent === undefined ? undefined : viewSession?.agents.find((a) => a.name === view.agent);

  function paneContent() {
    if (!viewSession) return <p className="muted">Select a session or sub-agent to show it here.</p>;
    if (!view?.agent) {
      return viewSession.tmuxSession ? null : (
        <p className="muted">This session is not running inside tmux, so it cannot be shown here.</p>
      );
    }
    const key = `${viewSession.bridgeSessionId}/${view.agent}`;
    if (!viewAgent) return <p className="muted">This sub-agent is no longer listed.</p>;
    if (viewAgent.pane && !viewAgent.closed) return <PaneView key={key} pane={viewAgent.pane} />;
    if (viewAgent.transcript && viewSession.sessionId)
      return <LogView key={key} sessionId={viewSession.sessionId} transcript={viewAgent.transcript} />;
    return (
      <p className="muted">
        {viewAgent.closed ? "This agent has closed and left no transcript." : "This agent has no terminal or transcript to show."}
      </p>
    );
  }

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="sidebar-top">
          {creating ? (
            <NameField
              id="new-project"
              label="New project name"
              onSubmit={(name) =>
                mutate("create_project", { name }, (p) => {
                  setSelectedId(p.id);
                  stopCreating();
                })
              }
              onCancel={stopCreating}
            />
          ) : (
            <button ref={newFocus.ref} className="new" onClick={() => setCreating(true)}>
              New project
            </button>
          )}
        </div>
        {loadError && <p className="error">{loadError}</p>}
        <ul className="list" aria-label="Projects">
          {active.map((p) => (
            <ProjectRow
              key={p.id}
              project={p}
              selected={p.id === selectedId}
              linked={linkedRunning(p)}
              onSelect={() => {
                setSelectedId(p.id);
                setView(null);
              }}
              view={p.id === selectedId ? view : null}
              onView={(v) => {
                setSelectedId(p.id);
                setView(v);
              }}
              onRename={(name) => mutate("rename_project", { id: p.id, name })}
              onArchive={() =>
                mutate("archive_project", { id: p.id }, () =>
                  setSelectedId((s) => (s === p.id ? null : s)),
                )
              }
              showClosed={showClosed.includes(p.id)}
              onToggleClosed={() => toggleClosed(p.id)}
            />
          ))}
        </ul>
        <section className="archived">
          <button
            className="disclosure"
            aria-expanded={archivedOpen}
            aria-controls="archived-list"
            onClick={() => setArchivedOpen(!archivedOpen)}
          >
            <span aria-hidden="true">{archivedOpen ? "▾" : "▸"}</span> Archived ({archived.length})
          </button>
          <ul id="archived-list" className="list" hidden={!archivedOpen}>
            {archived.map((p) => (
              <li key={p.id} className="row">
                <div className="row-main">
                  <span className="name">{p.name}</span>
                  <button
                    className="unarchive"
                    aria-label={`Unarchive ${p.name}`}
                    aria-describedby={unarchiveError?.id === p.id ? `unarchive-${p.id}-error` : undefined}
                    onClick={() => unarchive(p.id)}
                  >
                    Unarchive
                  </button>
                </div>
                {unarchiveError?.id === p.id && (
                  <p id={`unarchive-${p.id}-error`} className="error">
                    {unarchiveError.message}
                  </p>
                )}
              </li>
            ))}
            {archived.length === 0 && <li className="muted">No archived projects</li>}
          </ul>
        </section>
      </aside>
      <main className="main">
        {selected ? (
          <>
            <div className="heading">
              <h1>
                {selected.name}
              </h1>
              <button
                className="plus"
                aria-label="Connect to a Remote Control session"
                title="Connect to a Remote Control session"
                onClick={() => {
                  loadSessions();
                  setConnecting(true);
                }}
              >
                +
              </button>
            </div>
            {connecting && (
              <ConnectDialog
                sessions={sessions}
                linked={selected.session_ids}
                onToggle={(sessionId, connected) =>
                  mutate("set_project_session", { id: selected.id, sessionId, connected })
                }
                onClose={() => setConnecting(false)}
              />
            )}
            {paneContent()}
          </>
        ) : (
          <div className="empty">
            <p>No project selected.</p>
            <p className="muted">
              Pick a project from the sidebar, or use <strong>New project</strong> to create one.
            </p>
          </div>
        )}
        <div className="panes">
          {terminals.map((s) => (
            <SessionTerminal
              key={s.bridgeSessionId}
              tmuxSession={s.tmuxSession!}
              shown={!!viewSession && viewSession.bridgeSessionId === s.bridgeSessionId && !view?.agent}
            />
          ))}
        </div>
      </main>
    </div>
  );
}
