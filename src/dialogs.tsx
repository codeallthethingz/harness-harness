import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { invoke } from "./transport";
import { baseName, type Folder, type Project, type Session, useDraft } from "./util";
import { SettingsForm } from "./settings";
import { type DirEntry, useDir } from "./files";

export function ConnectDialog({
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
export function RepoDialog({ onAdd, onClose }: { onAdd: (repo: string) => Promise<string | null>; onClose: () => void }) {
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
export function FolderDialog({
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

// The Important files +: starts at the project's contexts, and steps into folders until a file is picked. Built in
// the page, not the Mac's file picker, so the phone can use it too. The Mac hides what git ignores and dot-folders.
export function FileDialog({ project, onAdd, onClose }: { project: Project; onAdd: (path: string) => Promise<string | null>; onClose: () => void }) {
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
export function CloudDialog({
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
export function ProjectSettingsDialog({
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

// Confirms deleting a project. Cancel comes first, so it has the focus and Enter on opening does not delete.
export function DeleteDialog({ project, onDelete, onClose }: { project: Project; onDelete: () => Promise<string | null>; onClose: () => void }) {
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

export function ArchiveDialog({ project, onArchive, onClose }: { project: Project; onArchive: () => Promise<string | null>; onClose: () => void }) {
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
