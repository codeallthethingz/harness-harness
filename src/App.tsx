import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from "react";
import { invoke } from "@tauri-apps/api/core";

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
  fable: boolean;
  agents: Agent[];
};

type Agent = { name: string; working: boolean; fable: boolean; closed?: boolean };

const Orb = () => <span className="orb" role="img" aria-label="Connected" />;

// A session or sub-agent line in the sidebar; the name truncates, the marks do not.
function AgentLine({ name, working, fable, closed, waiting }: Agent & { waiting?: boolean }) {
  return (
    <div className={closed ? "line closed" : "line"}>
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
}: {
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
          {linked.map((s) => {
            const agents = showClosed ? s.agents : s.agents.filter((a) => !a.closed);
            return (
              <li key={s.bridgeSessionId}>
                <AgentLine
                  name={s.name ?? "Untitled session"}
                  working={s.working}
                  fable={s.fable}
                  waiting={s.agents.some((a) => a.working && !a.closed)}
                />
                {agents.length > 0 && (
                  <ul className="agents">
                    {agents.map((a, i) => (
                      <li key={i}>
                        <AgentLine {...a} />
                      </li>
                    ))}
                  </ul>
                )}
              </li>
            );
          })}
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

export default function App() {
  const [projects, setProjects] = useState<Project[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [archivedOpen, setArchivedOpen] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [unarchiveError, setUnarchiveError] = useState<{ id: string; message: string } | null>(null);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [connecting, setConnecting] = useState(false);
  const [showClosed, setShowClosed] = useState(readShowClosed);
  const [root, setRoot] = useState<string | null>(null);
  const newFocus = useRefocus();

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
    // The root is always <home>/harness-harness/projects, so everything before that is the home directory.
    invoke<string>("projects_root").then(
      (r) => setRoot(r.replace(/^.*(?=[\\/]harness-harness[\\/]projects$)/, "~")),
      () => setRoot(null),
    );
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
  const isConnected = (p: Project) => linkedRunning(p).length > 0;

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
              onSelect={() => setSelectedId(p.id)}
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
                {isConnected(selected) && <Orb />}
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
            {root && <p className="path">{`${root}/${selected.id}`}</p>}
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
            <p className="muted">No panes yet</p>
          </>
        ) : (
          <div className="empty">
            <p>No project selected.</p>
            <p className="muted">
              Pick a project from the sidebar, or use <strong>New project</strong> to create one.
            </p>
          </div>
        )}
      </main>
    </div>
  );
}
