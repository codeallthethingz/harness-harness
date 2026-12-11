import { useEffect, useId, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties, type FormEvent, type ReactNode } from "react";
import { checkConnection, connection, invoke, isRemote, poll, WELCOME_KEY } from "./transport";
import { copyText } from "./clipboard";
import { CopyIcon } from "./CopyIcon";
import qrcode from "qrcode-generator";
import { MODELS, openLink, type Persona, type SetupCheck } from "./util";
import { PauseIcon, PlayIcon } from "./icons";
import { SessionTerminal } from "./terminal";

// The method Anthropic's install page marks Recommended for macOS, and that page.
const CLAUDE_INSTALL = "curl -fsSL https://claude.ai/install.sh | bash";
const CLAUDE_INSTALL_DOCS = "https://code.claude.com/docs/en/setup";

const SETUP_LABELS: Record<string, string> = {
  claude: "Claude Code",
  "claude auth login": "Claude Code signed in",
  tmux: "tmux, which keeps sessions running",
  git: "git",
  gh: "GitHub CLI (gh)",
  "gh auth login": "GitHub CLI signed in",
};

// Checklist items the temporary Claude Code session takes care of; the GitHub sign-in comes after it.
const SESSION_ITEMS = ["claude auth login", "tmux", "git", "gh"];

// The first-start setup in the main area of the Mac window, one step at a time, each moved on by the app's own check:
// how to install Claude Code while it is missing; then a temporary Claude Code session, where the user signs in to
// Claude Code and which installs the missing programs; then `gh auth login`. A checklist shows what is found.
function Setup({ check }: { check: SetupCheck }) {
  const [copied, setCopied] = useState(false);
  // The terminal whose program exited (/exit, a crash, or a sign-in that stopped); a new run number starts it again.
  const [ended, setEnded] = useState<string | null>(null);
  const [run, setRun] = useState(0);
  const missing = check.items.filter((i) => !i.found).map((i) => i.name);
  if (missing.includes("claude"))
    return (
      <div className="setup">
        <h2>Install Claude Code</h2>
        <p>Harness runs every session in Claude Code, which is not installed on this Mac.</p>
        <p>Open the Terminal app, paste this command and press Return:</p>
        <div className="setup-command">
          <code>{CLAUDE_INSTALL}</code>
          <button
            aria-label={copied ? "Copied" : "Copy"}
            title={copied ? "Copied" : "Copy"}
            onClick={() => navigator.clipboard.writeText(CLAUDE_INSTALL).then(() => setCopied(true), () => {})}
          >
            <CopyIcon done={copied} />
          </button>
        </div>
        <p className="muted">
          From Anthropic's{" "}
          <a href={CLAUDE_INSTALL_DOCS} onClick={(e) => (e.preventDefault(), invoke("open_url", { url: CLAUDE_INSTALL_DOCS }).catch(() => {}))}>
            Claude Code install page
          </a>
          . This page moves on by itself once Claude Code is installed.
        </p>
      </div>
    );
  const gh = !missing.some((m) => SESSION_ITEMS.includes(m));
  const key = `${gh ? "gh" : "session"}-${run}`;
  return (
    <div className="setup setup-session">
      <div className="setup-head">
        {gh ? (
          <>
            <h2>Sign in to GitHub</h2>
            <p>Answer the questions below, then finish in the browser it opens. This page moves on by itself once you are signed in.</p>
          </>
        ) : (
          <>
            <h2>Finish setting up this Mac</h2>
            <p>
              A temporary Claude Code session installs what Harness still needs. When it asks you to sign in to Claude Code,
              sign in here, and answer its questions yourself. It closes by itself once everything it handles is found.
            </p>
          </>
        )}
        <ul className="setup-list">
          {check.items.map((i) => (
            <li key={i.name} className={i.found ? "found" : undefined}>
              <span aria-hidden>{i.found ? "✓" : "○"}</span> {SETUP_LABELS[i.name] ?? i.name}
              <span className="sr-only">{i.found ? ": found" : ": missing"}</span>
            </li>
          ))}
        </ul>
        {ended === key && (
          <p className="setup-ended">
            {gh ? "The GitHub sign-in ended. If it did not finish, start it again." : "The setup session ended."}{" "}
            <button onClick={() => setRun((r) => r + 1)}>Start it again</button>
          </p>
        )}
      </div>
      <SessionTerminal
        key={key}
        setup={gh ? "gh" : missing}
        shown
        onLink={openLink}
        onExit={() => setEnded(key)}
      />
    </div>
  );
}

type Settings = {
  rules: string;
  model: string;
  relevant_prs_only: boolean;
  folders_location: string;
  notify_mac: boolean;
  auto_update: boolean;
  // How many queue workers run at the same time, across all projects.
  agents_at_once: number;
  // The --permission-mode workers and conversations start with; empty for Claude's default.
  permission_mode: string;
  // How new workers and conversations run: "terminal" (in tmux) or "json" (claude -p, without a terminal).
  agent_mode: string;
  // Saved at once by set_automatic, not with Save.
  automatic: boolean;
  default_rules: string;
  production_rules: string;
  personas: PersonaStore;
  default_personas: Persona[];
};
// The user's personas as saved. newer: defaults that changed in an update after the user edited their copy,
// by name, kept until the user chooses.
type PersonaStore = { personas: Persona[]; newer: Record<string, Persona> };
// The modes `claude --permission-mode` accepts (main.rs PERMISSION_MODES).
const PERMISSION_MODES = ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"];

// A settings screen: loads its values, lets `children` edit them, and saves them on Save or
// Cmd/Ctrl+Enter. `children` gets null while loading.
function SettingsForm<T>({
  title,
  load,
  save,
  onClose,
  children,
  actions,
}: {
  title: string;
  load: () => Promise<T>;
  save: (values: T) => Promise<unknown>;
  onClose: () => void;
  children: (values: T | null, set: (values: T) => void) => ReactNode;
  // Extra controls at the start of the Cancel/Save row.
  actions?: (values: T | null, set: (values: T) => void) => ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  // Unique, so the app Settings opened over a project's settings (Cmd+,) has its own title.
  const titleId = useId();
  const [values, setValues] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Focus goes back here on close; done by hand because xterm's hidden textarea may not get it back.
  // Read during the first render, so StrictMode's second effect run cannot replace it.
  const [before] = useState(() => document.activeElement as HTMLElement | null);

  useEffect(() => {
    dialog.current?.showModal();
    load().then(setValues, (e) => setError(String(e)));
    return () => before?.focus();
  }, [before]);

  async function submit() {
    if (!values) return;
    try {
      await save(values);
      dialog.current?.close();
    } catch (e) {
      setError(String(e));
    }
  }

  return (
    <dialog
      ref={dialog}
      className="connect settings"
      aria-labelledby={titleId}
      onClose={onClose}
    >
      <h2 id={titleId}>{title}</h2>
      {children(values, setValues)}
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        {actions?.(values, setValues)}
        <button className="close" onClick={() => dialog.current?.close()}>
          Cancel
        </button>
        <button className="close" disabled={!values} data-primary onClick={submit}>
          Save
        </button>
      </div>
    </dialog>
  );
}

// `onSaved` gets the values once they are stored, so the app applies them without a restart.
function SettingsDialog({ onClose, onSaved }: { onClose: () => void; onSaved: (s: Settings) => void }) {
  const [tab, setTab] = useState<SettingsTab>("General");
  const tabsId = useId();
  return (
    <SettingsForm
      title="Settings"
      load={() => invoke<Settings>("get_settings")}
      save={(s) =>
        invoke("save_settings", {
          rules: s.rules,
          model: s.model,
          relevantPrsOnly: s.relevant_prs_only,
          foldersLocation: s.folders_location,
          notifyMac: s.notify_mac,
          autoUpdate: s.auto_update,
          agentsAtOnce: s.agents_at_once,
          permissionMode: s.permission_mode,
          agentMode: s.agent_mode,
          personas: s.personas.personas,
          newerPending: Object.keys(s.personas.newer),
        }).then(() => onSaved(s))
      }
      onClose={onClose}
    >
      {(settings, setSettings) => (
        <>
          <SettingsTabs tab={tab} setTab={setTab} id={tabsId} />
          {/* Every panel stays mounted, so an open persona edit keeps its text when the tab changes. */}
          <div role="tabpanel" id={`${tabsId}-General`} aria-labelledby={`${tabsId}-General-tab`} hidden={tab !== "General"}>
            <div className="settings-row rules-head">
              <h3 id="rules-title">Rules for agents</h3>
              <button
                className="close"
                disabled={!settings}
                onClick={() => settings && setSettings({ ...settings, rules: settings.default_rules })}
              >
                Reset to default
              </button>
            </div>
            <p id="rules-help" className="muted">
              These instructions are given to every agent this app starts for a project's queue and to every
              conversation. Agents that are already running keep the rules they started with.
            </p>
            <textarea
              className="rules"
              aria-labelledby="rules-title"
              aria-describedby="rules-help"
              spellCheck={false}
              readOnly={!settings}
              value={settings?.rules ?? ""}
              onChange={(e) => settings && setSettings({ ...settings, rules: e.target.value })}
            />
            <div className="settings-row">
              <label>
                Model for Meta{" "}
                <select
                  disabled={!settings}
                  value={settings?.model ?? ""}
                  onChange={(e) => settings && setSettings({ ...settings, model: e.target.value })}
                >
                  <option value="">Claude Code's default</option>
                  {MODELS.map((m) => (
                    <option key={m} value={m}>
                      {m}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <div className="settings-row">
              <label>
                <input
                  type="checkbox"
                  aria-describedby="relevant-prs-help"
                  disabled={!settings}
                  checked={settings?.relevant_prs_only ?? true}
                  onChange={(e) => settings && setSettings({ ...settings, relevant_prs_only: e.target.checked })}
                />{" "}
                Only relevant pull requests
              </label>
            </div>
            <p id="relevant-prs-help" className="muted">
              Pull request lists show only those you opened, reviewed, were asked to review or commented on, and those
              whose branch is checked out in a working tree on this computer. "Show all" in a list shows the rest.
            </p>
            {isRemote ? (
              <PhoneNotifications />
            ) : (
              <div className="settings-row">
                <label>
                  <input
                    type="checkbox"
                    disabled={!settings}
                    checked={settings?.notify_mac ?? true}
                    onChange={(e) => settings && setSettings({ ...settings, notify_mac: e.target.checked })}
                  />{" "}
                  Notifications on this Mac
                </label>
              </div>
            )}
            {!isRemote && (
              <div className="settings-row">
                <label>
                  <input
                    type="checkbox"
                    disabled={!settings}
                    checked={settings?.auto_update ?? false}
                    onChange={(e) => settings && setSettings({ ...settings, auto_update: e.target.checked })}
                  />{" "}
                  Restart automatically when a new version is available
                </label>
              </div>
            )}
            <div className="settings-row">
              <label className="folders-location">
                Folders location{" "}
                <input
                  aria-describedby="folders-location-help"
                  autoComplete="off"
                  spellCheck={false}
                  disabled={!settings}
                  value={settings?.folders_location ?? ""}
                  onChange={(e) => settings && setSettings({ ...settings, folders_location: e.target.value })}
                />
              </label>
            </div>
            <p id="folders-location-help" className="muted">
              Add context on your phone lists the folders inside this one.
            </p>
            <div className="settings-row">
              <label className="folders-location">
                Agents at once{" "}
                <input
                  type="number"
                  min={1}
                  aria-describedby="agents-at-once-help"
                  disabled={!settings}
                  value={settings?.agents_at_once ?? 1}
                  onChange={(e) => settings && setSettings({ ...settings, agents_at_once: Math.max(1, Math.floor(Number(e.target.value)) || 1) })}
                />
              </label>
            </div>
            <p id="agents-at-once-help" className="muted">
              How many queue items are worked on at the same time, across all projects. Each runs its own Claude Code.
            </p>
            <div className="settings-row">
              <label className="folders-location">
                Permission mode for workers{" "}
                <select
                  aria-describedby="permission-mode-help"
                  disabled={!settings}
                  value={settings?.permission_mode ?? ""}
                  onChange={(e) => settings && setSettings({ ...settings, permission_mode: e.target.value })}
                >
                  <option value="">Claude's default</option>
                  {PERMISSION_MODES.map((m) => (
                    <option key={m} value={m}>
                      {m}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <p id="permission-mode-help" className="muted">
              The permission mode queue workers and conversations start in.
            </p>
            <div className="settings-row">
              <label className="folders-location">
                How new agents run{" "}
                <select
                  aria-describedby="agent-mode-help"
                  disabled={!settings}
                  value={settings?.agent_mode ?? "json"}
                  onChange={(e) => settings && setSettings({ ...settings, agent_mode: e.target.value })}
                >
                  <option value="json">Without a terminal</option>
                  <option value="terminal">In a terminal</option>
                </select>
              </label>
            </div>
            <p id="agent-mode-help" className="muted">
              How queue workers, conversations and Meta started from now on run. Without a terminal, Claude Code runs in the
              background, answers come from Harness's own question cards, and an agent stopped by a sleep or restart of
              the Mac starts again by itself; "Open in terminal" on its page moves it into a terminal. In a terminal,
              each has a tmux pane you can open.
            </p>
          </div>
          <div role="tabpanel" id={`${tabsId}-Accounts`} aria-labelledby={`${tabsId}-Accounts-tab`} hidden={tab !== "Accounts"}>
            <ClaudeAccounts />
          </div>
          <div role="tabpanel" id={`${tabsId}-Personas`} aria-labelledby={`${tabsId}-Personas-tab`} hidden={tab !== "Personas"}>
            <Personas settings={settings} setSettings={setSettings} />
          </div>
        </>
      )}
    </SettingsForm>
  );
}

const SETTINGS_TABS = ["General", "Accounts", "Personas"] as const;
type SettingsTab = (typeof SETTINGS_TABS)[number];

// The tab row at the top of Settings. Arrow keys, Home and End move between tabs and select them.
function SettingsTabs({ tab, setTab, id }: { tab: SettingsTab; setTab: (t: SettingsTab) => void; id: string }) {
  const row = useRef<HTMLDivElement>(null);
  const go = (t: SettingsTab) => {
    setTab(t);
    row.current?.querySelector<HTMLElement>(`#${CSS.escape(`${id}-${t}-tab`)}`)?.focus();
  };
  return (
    <div
      ref={row}
      className="settings-tabs"
      role="tablist"
      aria-label="Settings"
      onKeyDown={(e) => {
        const i = SETTINGS_TABS.indexOf(tab);
        const n = SETTINGS_TABS.length;
        const to = { ArrowRight: (i + 1) % n, ArrowLeft: (i + n - 1) % n, Home: 0, End: n - 1 }[e.key];
        if (to === undefined) return;
        e.preventDefault();
        go(SETTINGS_TABS[to]);
      }}
    >
      {SETTINGS_TABS.map((t) => (
        <button
          key={t}
          id={`${id}-${t}-tab`}
          role="tab"
          aria-selected={tab === t}
          aria-controls={`${id}-${t}`}
          tabIndex={tab === t ? 0 : -1}
          onClick={() => setTab(t)}
        >
          {t}
        </button>
      ))}
    </div>
  );
}

// A persona's fields as text, to show a newer default next to the user's copy.
const personaText = (p: Persona) =>
  [
    `Description: ${p.description}`,
    `Model: ${p.model || "No model of its own"}`,
    `Tools: ${p.tools || "Every tool"}`,
    "",
    p.body,
  ].join("\n");

// The default that came with an update, below the user's own copy, with the choice between them.
function NewerDefault({ what, text, useNew, keep }: { what: string; text: string; useNew: () => void; keep: () => void }) {
  return (
    <>
      <div className="settings-row">
        <span>An update to Harness brought a new default for {what}. You have changed your copy above, so it was kept. The new default:</span>
      </div>
      <textarea className="rules" aria-label="The new default" readOnly spellCheck={false} value={text} />
      <div className="settings-row">
        <button className="close" onClick={useNew}>
          Use the new default
        </button>
        <button className="close" onClick={keep}>
          Keep mine
        </button>
      </div>
    </>
  );
}

// The Personas section of Settings. An open persona is edited as a draft: its Save puts the draft in the list,
// Cancel drops it. The list is kept with the other settings and stored by the dialog's Save.
function Personas({ settings, setSettings }: { settings: Settings | null; setSettings: (s: Settings) => void }) {
  // open: the persona's place in the list, or -1 for one added and not yet saved.
  const [open, setOpen] = useState<number | null>(null);
  const [draft, setDraft] = useState<Persona | null>(null);
  const [confirming, setConfirming] = useState<number | null>(null);
  if (!settings) return null;
  const store = settings.personas;
  const setStore = (change: Partial<PersonaStore>) => setSettings({ ...settings, personas: { ...store, ...change } });
  const list = store.personas;
  const setList = (personas: Persona[]) => setStore({ personas });
  // Either choice settles the newer default: it is dropped from newer, and the save records the choice.
  const settle = (name: string) => Object.fromEntries(Object.entries(store.newer).filter(([n]) => n !== name));
  const edit = (change: Partial<Persona>) => setDraft((d) => d && { ...d, ...change });
  const close = () => {
    setOpen(null);
    setDraft(null);
  };
  const openPersona = (i: number, p: Persona) => {
    setOpen(i);
    setDraft(p);
  };
  const missing = settings.default_personas.filter((d) => !list.some((p) => p.name === d.name));
  const p = draft;
  return (
    <div className="accounts">
      <h3 id="personas-title">Personas</h3>
      <p className="muted">
        The kinds of agent that work on a project's queue. The agent that sorts a new item picks one for it. Each has its
        own model, its own instructions and a short list of tools, so it starts with less in its context than an agent
        with every tool. Changes take effect when an agent next starts.
      </p>
      <ul className="list accounts-list" aria-labelledby="personas-title">
        {list.map((q, i) => (
          <li key={i} className="settings-row">
            {confirming === i ? (
              <>
                <span>Delete the persona {q.name || "with no name"}?</span>
                <span className="accounts-confirm">
                  <button
                    className="close"
                    onClick={() => {
                      setList(list.filter((_, j) => j !== i));
                      setConfirming(null);
                      close();
                    }}
                  >
                    Delete
                  </button>
                  <button className="close" autoFocus onClick={() => setConfirming(null)}>
                    Cancel
                  </button>
                </span>
              </>
            ) : (
              <>
                <span>
                  <strong>{q.name || "(no name)"}</strong> <span className="muted">{q.description}</span>
                  {store.newer[q.name] && <span className="muted"> (a newer default is available)</span>}
                </span>
                <span className="accounts-confirm">
                  <button className="close" aria-expanded={open === i} disabled={open === i} onClick={() => openPersona(i, q)}>
                    Open
                  </button>
                  <button className="close" aria-label={`Delete ${q.name}`} onClick={() => setConfirming(i)}>
                    Delete
                  </button>
                </span>
              </>
            )}
          </li>
        ))}
      </ul>
      {p && open !== null && (
        <div className="persona-edit">
          <div className="settings-row">
            <label className="folders-location">
              Name{" "}
              <input aria-describedby="persona-name-help" autoComplete="off" spellCheck={false} value={p.name} onChange={(e) => edit({ name: e.target.value })} />
            </label>
            <label>
              Model{" "}
              <select value={p.model} onChange={(e) => edit({ model: e.target.value })}>
                <option value="">No model of its own</option>
                {MODELS.map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <p id="persona-name-help" className="muted">
            Lower-case letters, digits and hyphens.
          </p>
          <div className="settings-row">
            <label className="folders-location">
              Description <input autoComplete="off" value={p.description} onChange={(e) => edit({ description: e.target.value })} />
            </label>
          </div>
          <div className="settings-row">
            <label className="folders-location">
              Tools{" "}
              <input aria-describedby="persona-tools-help" autoComplete="off" spellCheck={false} value={p.tools} onChange={(e) => edit({ tools: e.target.value })} />
            </label>
          </div>
          <p id="persona-tools-help" className="muted">
            Claude Code tool names, separated by commas, for example Bash, Read, Edit. Leave empty for every tool.
          </p>
          <textarea
            className="rules"
            aria-label={`Instructions for ${p.name}`}
            spellCheck={false}
            value={p.body}
            onChange={(e) => edit({ body: e.target.value })}
          />
          {store.newer[p.name] && (
            <NewerDefault
              what="this persona"
              text={personaText(store.newer[p.name])}
              useNew={() => {
                setStore({ personas: list.map((q, j) => (j === open ? store.newer[p.name] : q)), newer: settle(p.name) });
                setDraft(store.newer[p.name]);
              }}
              keep={() => setStore({ newer: settle(p.name) })}
            />
          )}
          <div className="settings-row settings-actions">
            <button className="close" onClick={close}>
              Cancel
            </button>
            <button
              className="close"
              onClick={() => {
                setList(open >= 0 ? list.map((q, j) => (j === open ? p : q)) : [...list, p]);
                close();
              }}
            >
              Save
            </button>
          </div>
        </div>
      )}
      <div className="settings-row">
        <button
          className="close"
          onClick={() => {
            openPersona(-1, { name: "", description: "", model: "opus", tools: "Bash, Read, Edit, Write, SendMessage", body: "" });
          }}
        >
          Add persona
        </button>
        {missing.length > 0 && (
          <button className="close" onClick={() => setList([...list, ...missing])}>
            Restore {missing.map((d) => d.name).join(", ")}
          </button>
        )}
      </div>
    </div>
  );
}

// What this phone is, for the Mac's list of phones getting notifications: "iPhone (Safari)".
function phoneLabel() {
  const ua = navigator.userAgent;
  const device = /iPhone/.test(ua) ? "iPhone" : /Android/.test(ua) ? "Android" : /iPad/.test(ua) || navigator.maxTouchPoints > 1 ? "iPad" : "Phone";
  const browser = /CriOS|Chrome/.test(ua) ? "Chrome" : /FxiOS|Firefox/.test(ua) ? "Firefox" : /Safari/.test(ua) ? "Safari" : "browser";
  return `${device} (${browser})`;
}

type PushState = "loading" | "unsupported" | "insecure" | "home-screen" | "blocked" | "off" | "on";

// On iPhone and iPad, Web Push works only in a page added to the Home Screen; there the page runs standalone.
const ios = /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const standalone = matchMedia("(display-mode: standalone)").matches || (navigator as { standalone?: boolean }).standalone === true;

async function pushState(): Promise<PushState> {
  if (!isSecureContext) return "insecure";
  if (ios && !standalone) return "home-screen";
  if (!("serviceWorker" in navigator) || !("PushManager" in window) || !("Notification" in window)) return "unsupported";
  if (Notification.permission === "denied") return "blocked";
  const sub = await (await navigator.serviceWorker.ready).pushManager.getSubscription();
  const status = sub && (await invoke<{ subscribed: boolean }>("push_status", { endpoint: sub.endpoint }));
  return Notification.permission === "granted" && status?.subscribed ? "on" : "off";
}

// Call straight from a tap: Safari refuses a permission request that is not.
async function turnOnPush() {
  if ((await Notification.requestPermission()) !== "granted") return;
  const { key } = await invoke<{ key: number[] }>("push_status", { endpoint: null });
  const push = (await navigator.serviceWorker.ready).pushManager;
  const sub = (await push.getSubscription()) ?? (await push.subscribe({ userVisibleOnly: true, applicationServerKey: new Uint8Array(key) }));
  const { endpoint, keys } = sub.toJSON();
  // Kept in this browser so the Mac replaces this phone's entry when it subscribes again with a new endpoint.
  let device = localStorage.getItem("pushDevice");
  if (!device) localStorage.setItem("pushDevice", (device = crypto.randomUUID()));
  await invoke("push_subscribe", { endpoint, p256dh: keys?.p256dh, auth: keys?.auth, label: phoneLabel(), device });
}

// The phone's own notifications (src-tauri/src/push.rs), saved at once. Asking for permission must come from a tap,
// so nothing is asked until Turn on notifications is pressed.
function PhoneNotifications() {
  const [state, setState] = useState<PushState>("loading");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const check = async () => setState(await pushState());
  useEffect(() => void check().catch((e) => (setError(String(e)), setState("off"))), []);

  async function run(call: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await call();
      await check();
    } catch (e) {
      setError(String(e));
    }
    setBusy(false);
  }

  const turnOn = () => run(turnOnPush);

  const turnOff = () =>
    run(async () => {
      const sub = await (await navigator.serviceWorker.ready).pushManager.getSubscription();
      if (!sub) return;
      await invoke("push_unsubscribe", { endpoint: sub.endpoint });
      await sub.unsubscribe();
    });

  const text: Record<PushState, string> = {
    loading: "",
    unsupported: "This browser cannot show notifications from Harness.",
    insecure: "Notifications need Harness's https:// address, shown under Pair phone on the Mac. Open that address instead.",
    "home-screen":
      "To get notifications on an iPhone, first add Harness to the Home Screen: tap Share, then Add to Home Screen, and open it from there.",
    blocked: "Notifications are blocked for this page. Allow them in the phone's settings, then come back here.",
    off: "Get a notification on this phone when an agent working on a project asks a question, and when a pull request is ready to merge.",
    on: "Notifications are on for this phone.",
  };
  return (
    <div className="accounts">
      <h3>Notifications</h3>
      <p className="muted" role="status">
        {text[state]}
      </p>
      {state === "off" && (
        <button className="close" disabled={busy} onClick={turnOn}>
          Turn on notifications
        </button>
      )}
      {state === "on" && (
        <button className="close" disabled={busy} onClick={turnOff}>
          Turn off
        </button>
      )}
      {error && <p className="error">{error}</p>}
    </div>
  );
}

// Minutes (since the epoch) in which the Mac window had any mouse or keyboard input, kept for 10 hours across restarts.
// A run of such minutes with no pause longer than BREAK_GAP minutes is continuous use; BREAK_AFTER minutes of it opens
// the Take a break dialog. Closing that dialog starts the run again from there.
const HANDS_ON_KEY = "handsOnMinutes";
const BREAK_KEY = "breakTaken";
const BREAK_MINUTES_KEY = "breakMinutes"; // minutes in which "I took a break" was answered, kept 10 hours
const BREAK_GAP = 5;
const BREAK_AFTER = 120;
const handsOn = (() => {
  const minute = () => Math.floor(Date.now() / 60_000);
  let minutes: number[] = JSON.parse(localStorage.getItem(HANDS_ON_KEY) || "[]");
  let breakTaken = Number(localStorage.getItem(BREAK_KEY)) || 0;
  let breaks: number[] = JSON.parse(localStorage.getItem(BREAK_MINUTES_KEY) || "[]");
  const listeners = new Set<() => void>();
  return {
    subscribe: (l: () => void) => (listeners.add(l), () => void listeners.delete(l)),
    get: () => minutes,
    mark() {
      const now = minute();
      if (minutes[minutes.length - 1] === now) return;
      minutes = [...minutes.filter((m) => m > now - 600), now];
      localStorage.setItem(HANDS_ON_KEY, JSON.stringify(minutes));
      listeners.forEach((l) => l());
    },
    // Minutes from the start of the current run of use to now; 0 once the last input is more than BREAK_GAP ago.
    run() {
      let start = minute();
      if (!minutes.length || start - minutes[minutes.length - 1] > BREAK_GAP) return 0;
      for (let i = minutes.length - 1; i >= 0 && minutes[i] > breakTaken && start - minutes[i] <= BREAK_GAP; i--) start = minutes[i];
      return minute() - start + 1;
    },
    takeBreak() {
      breakTaken = minute();
      localStorage.setItem(BREAK_KEY, String(breakTaken));
    },
    breaks: () => breaks,
    answer(took: boolean) {
      if (!took) return;
      breaks = [...breaks.filter((b) => b > minute() - 600), minute()];
      localStorage.setItem(BREAK_MINUTES_KEY, JSON.stringify(breaks));
      listeners.forEach((l) => l());
    },
  };
})();

// Under the Claude usage rows on the Mac: how many minutes of the last 10 hours had input in this window.
// shortcut: the figure updates only when a new minute of input arrives, so it can stay high while the Mac sits idle.
function HandsOnTime() {
  const minutes = useSyncExternalStore(handsOn.subscribe, handsOn.get);
  const n = minutes.filter((m) => m > Date.now() / 60_000 - 600).length;
  const breaks = handsOn.breaks();
  const text = n >= 60 ? `${Math.floor(n / 60)} h ${n % 60} min` : `${n} min`;
  // One bar per clock hour, the current one last. shortcut: the store keeps 600 minutes, so the oldest bar can be short.
  const thisHour = Math.floor(Date.now() / 3_600_000);
  const hours = Array.from({ length: 10 }, (_, i) => thisHour - 9 + i).map((h) => ({
    h,
    count: minutes.filter((m) => Math.floor(m / 60) === h).length,
    breaks: breaks.filter((b) => Math.floor(b / 60) === h),
  }));
  const clock = (m: number) => new Date(m * 60_000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  return (
    <div className="muted account-usage" title="Minutes in the last 10 hours with any mouse or keyboard input in Harness">
      Hands-on time, last 10 hours: {text}
      <div className="hands-on-bars" role="img" aria-label="Share of each of the last 10 hours with input in Harness">
        {hours.map(({ h, count, breaks }) => (
          <div
            key={h}
            title={`${new Date(h * 3_600_000).toLocaleTimeString([], { hour: "numeric" })}: ${Math.round((count / 60) * 100)}% (${count} min)${breaks.map((b) => `, break at ${clock(b)}`).join("")}`}
          >
            <span style={{ height: `${(count / 60) * 100}%` }} />
            {breaks.map((b) => (
              <i key={b} className="break-line" style={{ left: `${((b % 60) / 60) * 100}%` }} />
            ))}
            <b className="hour-label">{String(new Date(h * 3_600_000).getHours()).padStart(2, "0")}</b>
          </div>
        ))}
      </div>
    </div>
  );
}

// Opens once the current run of use reaches BREAK_AFTER minutes; closing it starts the run again.
function BreakAlert() {
  useSyncExternalStore(handsOn.subscribe, handsOn.get);
  const dialog = useRef<HTMLDialogElement>(null);
  const due = handsOn.run() >= BREAK_AFTER;
  useEffect(() => {
    if (due && !dialog.current?.open) dialog.current?.showModal();
  }, [due]);
  return (
    <dialog ref={dialog} className="connect" aria-labelledby="break-title" onClose={handsOn.takeBreak}>
      <h2 id="break-title">Take a break</h2>
      <p>You have been using Harness for {BREAK_AFTER / 60} hours without a pause of more than {BREAK_GAP} minutes.</p>
      <div className="settings-row settings-actions">
        <button
          type="button"
          className="close"
          onClick={() => {
            handsOn.answer(false);
            dialog.current?.close();
          }}
        >
          Not now, I'm in the zone!
        </button>
        <button
          type="button"
          className="close"
          data-primary
          onClick={() => {
            handsOn.answer(true);
            dialog.current?.close();
          }}
        >
          I took a break, thank you!
        </button>
      </div>
    </dialog>
  );
}

// Tells the Mac app the user is at this window, so it holds phone notifications back (push.rs). Capture phase, so a
// terminal or input that stops an event still counts; at most once every 5 seconds. Never on the phone.
if (!isRemote) {
  let last = 0;
  const using = () => {
    handsOn.mark();
    if (Date.now() - last < 5000) return;
    last = Date.now();
    invoke("mac_in_use").catch(() => {});
  };
  for (const type of ["mousemove", "mousedown", "keydown", "wheel"]) addEventListener(type, using, { capture: true, passive: true });
}

// Chrome on Android offers installing the page through this event, which can fire before the app has drawn; kept
// for the welcome dialog's Install button. Cancelled only while that dialog may still show, so it holds Chrome's own
// install banner back only then.
type InstallPrompt = Event & { prompt: () => Promise<{ outcome: string }> };
let installPrompt: InstallPrompt | null = null;
const installListeners = new Set<() => void>();
if (isRemote)
  addEventListener("beforeinstallprompt", (e) => {
    if (localStorage.getItem(WELCOME_KEY)) return;
    e.preventDefault();
    installPrompt = e as InstallPrompt;
    installListeners.forEach((l) => l());
  });

// Shown once per phone (and once more in an iPhone's Home Screen app, which has its own storage), and again after each
// new pairing: add Harness to the home screen, then turn on notifications. Closing it at any step, Escape included,
// skips the rest until the next pairing. Gone
// while "Can't connect" covers the app, and back at the step it was on once the Mac answers.
function PhoneWelcome() {
  const reachable = useSyncExternalStore(connection.subscribe, connection.reachable);
  const [done, setDone] = useState(() => !!localStorage.getItem(WELCOME_KEY));
  const [push, setPush] = useState<PushState>("loading");
  const [step, setStep] = useState<"home" | "notify">(standalone ? "notify" : "home");
  const [prompt, setPrompt] = useState(installPrompt);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const first = useRef(true);
  const finish = () => (localStorage.setItem(WELCOME_KEY, "1"), setDone(true));

  useEffect(() => {
    if (done) return;
    const l = () => setPrompt(installPrompt);
    installListeners.add(l);
    pushState().then(setPush, () => setPush("off"));
    return () => void installListeners.delete(l);
  }, [done]);
  // Installed already and notifications on (or impossible here): nothing to offer.
  const skipNotify = push === "on" || push === "unsupported";
  useEffect(() => {
    if (!done && push !== "loading" && standalone && skipNotify) finish();
  }, [done, push]);
  const show = !done && reachable && isSecureContext && push !== "loading" && !(standalone && skipNotify);
  useEffect(() => {
    if (show) dialog.current?.showModal();
  }, [show]);
  // A new step's title takes focus, so a screen reader reads the step and its title.
  useEffect(() => {
    if (first.current) first.current = false;
    else title.current?.focus();
  }, [step]);
  if (!show) return null;

  const steps = (standalone ? 0 : 1) + (skipNotify ? 0 : 1);
  const n = step === "home" ? 1 : steps;
  const next = () => (skipNotify ? dialog.current?.close() : setStep("notify"));
  const install = async () => {
    const p = prompt!;
    installPrompt = null;
    setPrompt(null);
    if ((await p.prompt()).outcome === "accepted") next();
  };
  const turnOn = async () => {
    setBusy(true);
    setError(null);
    try {
      await turnOnPush();
      const s = await pushState();
      if (s === "on") return dialog.current?.close();
      setPush(s);
    } catch (e) {
      setError(String(e));
    }
    setBusy(false);
  };

  return (
    <dialog ref={dialog} className="connect welcome" aria-labelledby="welcome-title" onClose={finish}>
      <h2 id="welcome-title" ref={title} tabIndex={-1}>
        {steps > 1 && <span className="welcome-step">{`Step ${n} of ${steps}`}</span>}
        {step === "home" ? "Add Harness to your home screen" : "Notifications"}
      </h2>
      {step === "home" && ios && (
        <>
          <p>Harness then opens from an icon on your Home Screen, like an app, without the browser around it.</p>
          <ol>
            <li>
              Tap the Share button: a square with an arrow pointing up. If you don't see it, tap the button with three
              dots first.
            </li>
            <li>Tap Add to Home Screen. You may need to scroll down, or tap View More, to find it.</li>
            <li>Tap Add, then open Harness from its new icon on your Home Screen.</li>
          </ol>
          <p>
            The Home Screen app keeps its data apart from this browser, so it may ask you to pair again. Enter the
            pairing token shown under Pair phone in Harness on your Mac.
          </p>
        </>
      )}
      {step === "home" && !ios && prompt && (
        <p>Install Harness on this phone so it opens from an icon on your home screen, like an app.</p>
      )}
      {step === "home" && !ios && !prompt && (
        <p>To open Harness from an icon on your home screen, choose Install app or Add to Home Screen in this browser's menu.</p>
      )}
      {step === "notify" && (
        <>
          <p>
            Harness can tell you on this phone when an agent working on a project asks you a question, and when a pull request
            you wrote or review opens or its checks fail or pass.
          </p>
          <p>Nothing else sends one, so routine work in your projects stays quiet.</p>
          {push === "home-screen" ? (
            <p>On an iPhone, notifications work only in Harness opened from the Home Screen. Add it there first, then turn them on in the Home Screen app.</p>
          ) : push === "blocked" ? (
            <p>Notifications are blocked for this page. Allow them in the phone's settings, then turn them on in Settings in Harness.</p>
          ) : (
            <p>You can turn them on or off later in Settings.</p>
          )}
        </>
      )}
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        {step === "home" && (
          <>
            <button type="button" className="close" onClick={() => dialog.current?.close()}>
              Skip
            </button>
            {!ios && prompt && (
              <button type="button" className="close" onClick={install}>
                Install
              </button>
            )}
            <button type="button" className="close" data-primary onClick={next}>
              {skipNotify ? "Done" : "Next"}
            </button>
          </>
        )}
        {step === "notify" && push === "home-screen" && (
          <>
            <button type="button" className="close" onClick={() => setStep("home")}>
              Back
            </button>
            <button type="button" className="close" data-primary onClick={() => dialog.current?.close()}>
              Done
            </button>
          </>
        )}
        {step === "notify" && push === "off" && (
          <>
            <button type="button" className="close" disabled={busy} onClick={() => dialog.current?.close()}>
              Not now
            </button>
            <button type="button" className="close" disabled={busy} data-primary onClick={turnOn}>
              Turn on notifications
            </button>
          </>
        )}
        {step === "notify" && push === "blocked" && (
          <button type="button" className="close" data-primary onClick={() => dialog.current?.close()}>
            Done
          </button>
        )}
      </div>
    </dialog>
  );
}

// Saved at once, not with Settings' Save. The token goes from the password box to the Keychain and is never kept
// in React state; only names come back.
function ClaudeAccounts() {
  const [names, setNames] = useState<string[]>([]);
  const [name, setName] = useState("");
  const token = useRef<HTMLInputElement>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [automatic, setAutomatic] = useState<boolean | null>(null);
  const [paused, setPaused] = useState<string[]>([]);
  const reload = () =>
    Promise.all([invoke<string[]>("list_claude_accounts"), invoke<string[]>("list_paused_claude_accounts")]).then(
      ([n, p]) => {
        setNames(n);
        setPaused(p);
      },
      (e) => setError(String(e)),
    );
  useEffect(() => void reload(), []);
  useEffect(() => void invoke<Settings>("get_settings").then((s) => setAutomatic(s.automatic), (e) => setError(String(e))), []);

  const automaticSwitch = (
    <>
      <div className="settings-row">
        <label>
          <input
            type="checkbox"
            aria-describedby="automatic-help"
            disabled={automatic === null || busy}
            checked={automatic ?? true}
            onChange={(e) => {
              const on = e.target.checked;
              run(() => invoke("set_automatic", { on }).then(() => setAutomatic(on)));
            }}
          />{" "}
          Automatic
        </label>
      </div>
      <p id="automatic-help" className="muted">
        Projects run on Main login, then move to the next account below when one reaches its usage limit, and back once
        it has usage again. A project's settings or its menu can turn this on or off for that project alone.
      </p>
    </>
  );

  async function run(call: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await call();
      await reload();
    } catch (e) {
      setError(String(e));
    }
    setBusy(false);
  }

  function add(e: FormEvent) {
    e.preventDefault();
    run(async () => {
      await invoke("add_claude_account", { name, token: token.current?.value ?? "" });
      if (token.current) token.current.value = "";
      setName("");
    });
  }

  if (isRemote)
    return (
      <div className="accounts">
        <h3>Multiple Claude accounts</h3>
        {automaticSwitch}
        <ul className="list accounts-list">
          <li className="settings-row">
            <span>Main login (the account signed in on this Mac)</span>
          </li>
          {names.map((n) => (
            <li key={n} className="settings-row">
              <span>
                {n}
                {paused.includes(n) && <span className="muted"> (paused: Automatic skips it)</span>}
              </span>
            </li>
          ))}
        </ul>
        {error && <p className="error">{error}</p>}
        <p className="muted">For security reasons, you can only add or remove Claude accounts in Harness on your Mac.</p>
      </div>
    );

  return (
    <div className="accounts">
      <h3>Multiple Claude accounts</h3>
      {automaticSwitch}
      <p className="muted">With Automatic off, a project's sessions run on the account chosen in its settings.</p>
      <details className="muted">
        <summary>How to add another Claude account (Pro, Max, Team or Enterprise)</summary>
        <ol>
          <li>In your web browser, sign in to claude.ai with that account.</li>
          <li>
            In Terminal, run <code>claude setup-token</code>. It opens the browser: approve access there with that account.
          </li>
          <li>Copy the token it prints and paste it below with a short name.</li>
        </ol>
        <p>
          The token lasts one year and is stored only in this Mac's Keychain. The account signed in on this Mac stays as it
          is. Sessions on an added account cannot use Remote Control or the claude.ai connectors.
        </p>
      </details>
      <ul className="list accounts-list">
        <li className="settings-row">
          <span>Main login (the account signed in on this Mac)</span>
        </li>
        {names.map((n) => (
          <li key={n} className="settings-row">
            {confirming === n ? (
              <>
                <span>Remove {n} and delete its token from the Keychain?</span>
                <span className="accounts-confirm">
                  <button className="close" disabled={busy} onClick={() => run(() => invoke("remove_claude_account", { name: n }))}>
                    Remove
                  </button>
                  <button className="close" autoFocus disabled={busy} onClick={() => setConfirming(null)}>
                    Cancel
                  </button>
                </span>
              </>
            ) : (
              <>
                <span>
                  {n}
                  {paused.includes(n) && <span className="muted"> (paused: Automatic skips it)</span>}
                </span>
                <span className="accounts-confirm">
                  <button
                    className="close"
                    aria-label={`${paused.includes(n) ? "Resume" : "Pause"} ${n}`}
                    title={`${paused.includes(n) ? "Resume" : "Pause"} ${n}`}
                    disabled={busy}
                    onClick={() => run(() => invoke("set_claude_account_paused", { name: n, paused: !paused.includes(n) }))}
                  >
                    {paused.includes(n) ? <PlayIcon /> : <PauseIcon />}
                  </button>
                  <button className="close" aria-label={`Remove ${n}`} onClick={() => setConfirming(n)}>
                    Remove
                  </button>
                </span>
              </>
            )}
          </li>
        ))}
      </ul>
      <form className="settings-row accounts-form" onSubmit={add}>
        <input aria-label="Account name" placeholder="Name" maxLength={32} value={name} onChange={(e) => setName(e.target.value)} />
        <input ref={token} type="password" aria-label="Token" placeholder="Token" autoComplete="off" spellCheck={false} />
        <button className="close" type="submit" disabled={busy || !name.trim()}>
          Add account
        </button>
      </form>
      {error && <p className="error">{error}</p>}
    </div>
  );
}

type UpdateReport = {
  // The running version.
  version: string;
  status:
    | { state: "unchecked" | "up_to_date" | "dev" }
    // Not downloaded yet. notes: what is new in each version after the running one, newest first; empty when the
    // releases say nothing. failed: why the last click could not finish.
    | { state: "available"; version: string; notes: ReleaseNotes[]; failed: string | null }
    // After a click on the upgrade button. downloaded of size bytes; size is null when GitHub does not list it.
    | { state: "updating"; version: string; downloaded: number; size: number | null }
    | { state: "restarting"; version: string };
};

// published: an ISO date, only in the About dialog's list. items is empty for releases before 0.4.0, which the dialog leaves out.
// latest: only on a group made by byMinor, the newest real version in it (the group's own version is the .0 tag, which may never have been published).
type ReleaseNotes = { version: string; items: string[]; published?: string; latest?: string };

// One entry per major.minor, newest first in and out; items are newest patch first.
export function byMinor(notes: ReleaseNotes[]): ReleaseNotes[] {
  const groups = new Map<string, ReleaseNotes>();
  for (const n of notes) {
    const key = n.version.split(".").slice(0, 2).join(".");
    const g = groups.get(key);
    if (!g) groups.set(key, { version: `${key}.0`, items: [...n.items], published: n.published, latest: n.version });
    else {
      g.items.push(...n.items);
      // Oldest release in the group, or the .0 release, which is the oldest.
      g.published = n.published ?? g.published;
    }
  }
  return [...groups.values()];
}

// Each item is a pull request title; its Conventional Commit prefix picks the icon. No prefix: no icon.
const KIND_ICONS = {
  bug: { label: "Bug fix", d: "M4 4l1 1M8 4L7 5M3 7h6M6 5v6M4 9l-1 1M8 9l1 1M4.5 5h3a1 1 0 011 1v2a2.5 2.5 0 01-5 0V6a1 1 0 011-1z" },
  feature: { label: "Feature", d: "M6 1.5l1.3 3 3.2.3-2.4 2.1.7 3.1L6 8.4 3.2 10l.7-3.1L1.5 4.8l3.2-.3z" },
  chore: { label: "Chore", d: "M2 3h8M2 6h8M2 9h8" },
};
function WhatsNewItem({ item }: { item: string }) {
  const m = /^(\w+)(?:\([^)]*\))?!?:\s*(.*)$/.exec(item);
  if (!m) return <li>{item}</li>;
  const kind = m[1] === "fix" ? "bug" : m[1] === "feat" ? "feature" : "chore";
  const { label, d } = KIND_ICONS[kind];
  return (
    <li className={`whats-new-item whats-new-${kind}`}>
      <svg viewBox="0 0 12 12" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" strokeLinejoin="round" role="img" aria-label={label}>
        <title>{label}</title>
        <path d={d} />
      </svg>
      <span>{m[2]}</span>
    </li>
  );
}

// Plain text from the release pages (see whats_new in update.rs), never rendered as HTML or Markdown.
function WhatsNewList({ notes }: { notes: ReleaseNotes[] }) {
  return (
    <div className="whats-new">
      {notes.map((n) => (
        <section key={n.version}>
          <h3>
            Version {n.version}
            <span className="whats-new-meta muted">
              {n.published && <> · {new Date(n.published).toLocaleDateString()}</>} ·{" "}
              <a
                href={`https://github.com/codeallthethingz/harness-harness/releases/tag/v${n.latest ?? n.version}`}
                onClick={(e) => (e.preventDefault(), invoke("open_url", { url: e.currentTarget.href }).catch(() => {}))}
              >
                Release notes on GitHub
              </a>
            </span>
          </h3>
          <ul>
            {n.items.map((item, i) => (
              <WhatsNewItem key={i} item={item} />
            ))}
          </ul>
        </section>
      ))}
    </div>
  );
}

// The page people are sent to; it always shows the newest release and its download.
const SHARE_LINK = "https://github.com/codeallthethingz/harness-harness/releases/latest";

// Opened from the version line. The notes are fetched from GitHub each time it opens (see history in update.rs).
// Restart is off while an update is under way, which restarts by itself.
function AboutDialog({ version, updating, onClose }: { version: string; updating: boolean; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [notes, setNotes] = useState<ReleaseNotes[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const [restarting, setRestarting] = useState(false);
  const [restartError, setRestartError] = useState<string | null>(null);
  // Focus goes back here on close, as in SettingsForm.
  const [before] = useState(() => document.activeElement as HTMLElement | null);
  useEffect(() => {
    dialog.current?.showModal();
    invoke<ReleaseNotes[]>("release_history").then(setNotes, (e) => setError(String(e)));
    return () => before?.focus();
  }, [before]);
  async function copy() {
    if (!(await copyText(SHARE_LINK, dialog.current!))) return setCopied("Could not copy the link.");
    setCopied("Copied");
    setTimeout(() => setCopied(null), 2000);
  }
  const shown = notes && byMinor(notes.filter((n) => n.items.length > 0));
  return (
    <dialog ref={dialog} className="connect about" aria-labelledby="about-title" onClose={onClose}>
      <h2 id="about-title">Harness {version}</h2>
      <p className="muted about-tagline">Your projects and their Claude Code sessions in one window, on your Mac and your phone.</p>
      <label id="share-link-label">Share link</label>
      <div className="settings-row about-link" role="group" aria-labelledby="share-link-label">
        <span className="about-url">{SHARE_LINK}</span>
        <button className="close" aria-label="Copy link" title="Copy link" onClick={copy}>
          <CopyIcon done={copied === "Copied"} />
        </button>
      </div>
      <p role="status" className="muted about-copied">
        {copied}
      </p>
      <h3>Release notes</h3>
      {error ? (
        <p className="error">Could not load the release notes: {error}</p>
      ) : shown?.length ? (
        <WhatsNewList notes={shown} />
      ) : shown ? (
        <p className="muted">No release notes yet.</p>
      ) : (
        <p className="muted">Loading release notes…</p>
      )}
      {restartError && <p className="error">Could not restart: {restartError}</p>}
      <div className="settings-row settings-actions">
        <button
          className="close"
          disabled={restarting || updating}
          aria-label={isRemote ? "Restart Harness on your Mac" : "Restart Harness"}
          onClick={() => {
            setRestarting(true);
            setRestartError(null);
            invoke("restart_app").catch(async (e) => {
              // From the phone, the Mac quitting can cut off its answer: the "Can't connect" screen covers that.
              if (isRemote && (await checkConnection("restart button"), !connection.reachable())) return;
              setRestarting(false);
              setRestartError(String(e));
            });
          }}
        >
          {restarting ? "Restarting…" : "Restart"}
        </button>
        <button className="close" data-primary onClick={() => dialog.current?.close()}>
          Close
        </button>
      </div>
    </dialog>
  );
}

// Downloading and restarting are left to the user, who may be typing in a terminal.
// The sidebar's upgrade button, labelled with the new version number; a failure shows on the version line.
// notes, when given, show while the button is hovered or focused from the keyboard; a phone has no hover, so there a
// "?" beside it toggles them. Escape, a tap outside or focus leaving closes them.
// progress: the share of the download done, from 0 to 1; null when it is not known.
function RestartToUpdate({ version, state, notes, progress }: { version: string; state: string; notes: ReleaseNotes[]; progress: number | null }) {
  const [clicked, setClicked] = useState(false);
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLSpanElement>(null);
  const busy = clicked || state !== "available";
  const hasNotes = !busy && notes.length > 0;
  useEffect(() => {
    if (!open) return;
    // Also while only hovered, when focus is elsewhere.
    const escape = (e: globalThis.KeyboardEvent) => e.key === "Escape" && setOpen(false);
    const outside = (e: PointerEvent) => box.current?.contains(e.target as Node) || setOpen(false);
    document.addEventListener("keydown", escape);
    document.addEventListener("pointerdown", outside);
    return () => (document.removeEventListener("keydown", escape), document.removeEventListener("pointerdown", outside));
  }, [open]);
  return (
    <span
      ref={box}
      onPointerEnter={(e) => e.pointerType === "mouse" && setOpen(true)}
      onPointerLeave={(e) => e.pointerType === "mouse" && setOpen(false)}
      onKeyDown={(e) => {
        // Prevented, so the phone's sidebar drawer stays open (see closeNav).
        if (open && hasNotes && e.key === "Escape") (e.preventDefault(), setOpen(false));
      }}
      onBlur={(e) => box.current?.contains(e.relatedTarget as Node) || setOpen(false)}
    >
      <button
        className="update-restart"
        disabled={busy}
        style={progress === null ? undefined : ({ "--progress": `${progress * 100}%` } as CSSProperties)}
        aria-label={!busy ? `Update${isRemote ? " Harness on your Mac" : ""} to ${version} and restart` : undefined}
        aria-describedby={hasNotes ? "whats-new" : undefined}
        onFocus={(e) => e.currentTarget.matches(":focus-visible") && setOpen(true)}
        onClick={() => {
          setClicked(true);
          invoke("restart_to_update").catch(async () => {
            // From the phone, the Mac quitting can cut off its answer: the "Can't connect" screen covers that.
            if (isRemote && (await checkConnection("update button"), !connection.reachable())) return;
            setClicked(false);
          });
        }}
      >
        {state === "restarting" ? "Restarting…" : busy ? "Downloading…" : `↑ ${version}`}
      </button>
      {isRemote && hasNotes && (
        <button
          className="update-notes"
          aria-label={`What's new in ${version}`}
          aria-expanded={open}
          aria-controls="whats-new"
          onClick={() => setOpen((o) => !o)}
        >
          ?
        </button>
      )}
      {hasNotes && (
        // Always in the page, hidden while closed, so screen readers read it as the button's description.
        // Focusable so a click or a scroll inside does not count as focus leaving.
        <div id="whats-new" className="whats-new-popover" role="region" aria-label={`What's new in ${version}`} tabIndex={-1} hidden={!open}>
          <WhatsNewList notes={notes} />
        </div>
      )}
    </span>
  );
}

// A problem with the Mac, from health in main.rs; resets_at is when it clears by itself.
type Warning = { title: string; description: string; resets_at: number | null };

// The orb beside the version: green with no warnings, flashing red with some, grey when the Mac could not be asked
// (the phone has lost it). A click lists the warnings.
function StatusOrb() {
  // undefined until the first answer; a string when the last check failed.
  const [warnings, setWarnings] = useState<Warning[] | string>();
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const load = () => document.hidden || poll<Warning[]>("health").then(setWarnings, (e) => setWarnings(String(e)));
    load();
    const timer = setInterval(load, 30_000);
    return () => clearInterval(timer);
  }, []);
  const n = Array.isArray(warnings) ? warnings.length : 0;
  const label = Array.isArray(warnings)
    ? n
      ? `Status: ${n} warning${n === 1 ? "" : "s"}`
      : "Status: all good"
    : warnings === undefined
      ? "Status: checking"
      : "Status: could not be checked";
  return (
    <>
      <button className="status-open" aria-label={label} title={label} onClick={() => setOpen(true)}>
        <span className={`orb${!Array.isArray(warnings) ? " unknown" : n ? " warning" : ""}`} />
        {n > 0 && <span aria-hidden="true">{n}</span>}
      </button>
      {open && <StatusDialog warnings={warnings} onClose={() => setOpen(false)} />}
    </>
  );
}

function StatusDialog({ warnings, onClose }: { warnings: Warning[] | string | undefined; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  // Focus goes back here on close, as in SettingsForm.
  const [before] = useState(() => document.activeElement as HTMLElement | null);
  useEffect(() => {
    dialog.current?.showModal();
    return () => before?.focus();
  }, [before]);
  const when = (secs: number) => new Date(secs * 1000).toLocaleString([], { weekday: "long", hour: "2-digit", minute: "2-digit" });
  return (
    <dialog ref={dialog} className="connect" aria-labelledby="status-title" onClose={onClose}>
      <h2 id="status-title">Status</h2>
      {typeof warnings === "string" ? (
        <p className="error">Could not check the Mac: {warnings}</p>
      ) : warnings === undefined ? (
        <p className="muted">Checking…</p>
      ) : warnings.length === 0 ? (
        <p>Everything is fine: no problems found.</p>
      ) : (
        warnings.map((w) => (
          <section key={w.title}>
            <h3>{w.title}</h3>
            <p>
              {w.description}
              {w.resets_at ? ` It resets ${when(w.resets_at)}.` : null}
            </p>
          </section>
        ))
      )}
      <div className="settings-row settings-actions">
        <button className="close" data-primary onClick={() => dialog.current?.close()}>
          Close
        </button>
      </div>
    </dialog>
  );
}

// One Claude account's limits, from account_usage in main.rs: [percent used, reset time] for the five-hour window,
// then the weekly one; null when not reported yet or already reset.
// active: the account Automatic starts new sessions on now.
type AccountUsage = { account: string; windows: [[number, number] | null, [number, number] | null]; active: boolean };

// "7pm", or "7:30pm" off the hour.
const hourText = (d: Date) =>
  `${d.getHours() % 12 || 12}${d.getMinutes() ? `:${String(d.getMinutes()).padStart(2, "0")}` : ""}${d.getHours() < 12 ? "am" : "pm"}`;
// "4th".
const dayText = (n: number) => `${n}${[11, 12, 13].includes(n % 100) ? "th" : ["th", "st", "nd", "rd"][n % 10] ?? "th"}`;

// Above the version line: one row per Claude account with its five-hour and weekly usage, when each resets, and a 2px
// bar per figure.
function AccountUsageRows() {
  const [rows, setRows] = useState<AccountUsage[]>([]);
  useEffect(() => {
    const load = () => document.hidden || poll<AccountUsage[]>("account_usage").then(setRows, () => {});
    load();
    const timer = setInterval(load, 30_000);
    return () => clearInterval(timer);
  }, []);
  if (!rows.length) return null;
  const cell = (w: [number, number] | null, weekly: boolean, label: string) => {
    if (!w) return <div className="account-usage-cell" role="group" aria-label={`${label}: no figures yet`}>–</div>;
    const [used, resets] = w;
    const d = new Date(resets * 1000);
    const when = weekly ? `${dayText(d.getDate())} ${hourText(d)}` : hourText(d);
    const pct = Math.min(100, Math.round(used));
    return (
      <div className="account-usage-cell" role="group" aria-label={`${label}: ${pct}% used, resets ${when}`}>
        {when}
        <div className="account-usage-bar">
          <span style={{ width: `${pct}%` }} />
        </div>
      </div>
    );
  };
  return (
    <div className="muted account-usage" title="Claude usage: the five-hour limit, then the weekly limit, and when each resets">
      {rows.map((r) => {
        const name = r.account === "@main" ? "Main" : r.account;
        return (
          <div key={r.account} className="account-usage-row">
            <span aria-hidden="true">{r.active ? "→" : ""}</span>
            <span className="account-usage-name">
              {name}
              {r.active && <span className="sr-only">, new sessions start here</span>}
            </span>
            {cell(r.windows[0], false, `${name}, five-hour limit`)}
            {cell(r.windows[1], true, `${name}, weekly limit`)}
          </div>
        );
      })}
    </div>
  );
}

// The sidebar's version line, which follows the update check (see update.rs), with an upgrade button once a newer
// version is found; checks go on after that, and a newer one replaces it. Nothing is downloaded before a click.
function Updates() {
  const [report, setReport] = useState<UpdateReport | null>(null);
  const [about, setAbout] = useState(false);
  const downloading = report?.status.state === "updating";
  useEffect(() => {
    // Not while hidden, so a phone in a pocket does not wake its radio.
    const load = () => document.hidden || poll<UpdateReport>("update_status").then(setReport, () => {});
    load();
    // Often enough to follow a check and an update as they happen; update_status only reads a lock.
    // Faster while downloading, so the upgrade button's fill moves smoothly.
    const timer = setInterval(load, downloading ? 500 : 2000);
    return () => clearInterval(timer);
  }, [downloading]);
  const s = report?.status;
  if (!report || !s) return null;
  const busy = s.state === "updating" || s.state === "restarting";
  const reason = s.state === "available" ? s.failed : null;
  const failure = reason ? `Could not update: ${reason}` : null;
  // Shown only when it is a failure; otherwise read out by screen readers alone.
  const text =
    failure ??
    (s.state === "up_to_date"
      ? "Up to date"
      : s.state === "updating"
        ? `Downloading ${s.version}…`
        : s.state === "restarting"
          ? `Restarting into ${s.version}…`
          : s.state === "available"
            ? `Version ${s.version} is available${isRemote ? " for your Mac" : ""}`
            : "");
  return (
    <div className="muted version" aria-busy={busy}>
      <StatusOrb />
      <button className={`about-open${busy ? " busy" : ""}`} aria-label={`About Harness ${report.version}`} onClick={() => setAbout(true)}>
        Harness {report.version}
      </button>
      {about && <AboutDialog version={report.version} updating={busy} onClose={() => setAbout(false)} />}
      {(s.state === "available" || s.state === "updating" || s.state === "restarting") && (
        <>
          <RestartToUpdate
            key={s.version}
            version={s.version}
            state={s.state}
            notes={s.state === "available" ? s.notes : []}
            progress={s.state === "updating" && s.size ? Math.min(s.downloaded / s.size, 1) : null}
          />
        </>
      )}
      <span role="status" className={failure ? "update-failed" : "sr-only"}>
        {text}
      </span>
    </div>
  );
}

// A phone getting notifications (push.rs); its push address and keys stay on the Mac.
type PushPhone = { id: number; label: string; added_at: string };

type RemoteStatus = {
  on: boolean;
  url: string | null;
  https_url: string | null;
  https_error: string | null;
  token: string;
  error: string | null;
};

// Phone access (see remote.rs). Changes apply at once rather than on Save, since the address and token shown come
// from the server that switching it on starts. Checked again every few seconds, so Tailscale starting shows up.
function PairPhoneDialog({ onClose }: { onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [phones, setPhones] = useState<PushPhone[]>([]);
  const [error, setError] = useState<string | null>(null);
  const url = status?.https_url ?? status?.url;
  const run = (call: Promise<RemoteStatus>) =>
    call.then((s) => (setStatus(s), setError(null)), (e) => setError(String(e))).then(() => invoke<PushPhone[]>("push_phones").then(setPhones, () => {}));
  // Focus goes back here on close, as in SettingsForm.
  const [before] = useState(() => document.activeElement as HTMLElement | null);
  useEffect(() => {
    dialog.current?.showModal();
    const check = () => run(invoke<RemoteStatus>("remote_access"));
    check();
    const timer = setInterval(check, 5000);
    return () => (clearInterval(timer), before?.focus());
  }, [before]);
  return (
    <dialog ref={dialog} className="connect pair" aria-labelledby="pair-title" onClose={onClose}>
      <h2 id="pair-title">Pair phone</h2>
      <p>Use Harness from your phone. Both need Tailscale on, signed in to the same network.</p>
      {status && !status.on && (
        <div className="pair-main">
          <button className="primary" data-primary onClick={() => run(invoke<RemoteStatus>("set_remote_access", { on: true }))}>
            Turn on phone access
          </button>
        </div>
      )}
      {status?.on &&
        (url ? (
          <div className="pair-main">
            <PairingCode link={`${url}#${status.token}`} />
            <div>
              <p>Scan with the phone's camera, or open this on the phone:</p>
              <p>
                <strong>{url}</strong>
              </p>
              <p>
                and enter the pairing token: <code>{status.token}</code>
              </p>
              {status.https_url ? (
                <p className="muted">
                  Android: to keep it on the home screen, open the address in Chrome and choose Install app from the menu.
                </p>
              ) : (
                <p className="muted" role="status">
                  Not HTTPS, so it cannot be installed as an app on the phone. {status.https_error}
                </p>
              )}
            </div>
          </div>
        ) : (
          <p className="error" role="status">
            {status.error ?? "Tailscale is not running on this Mac, so the phone cannot connect. Start it; this updates within seconds."}
          </p>
        ))}
      {error && <p className="error">{error}</p>}
      <div className="pair-more">
        {status?.on && (
          <div className="settings-row">
            <label>
              Allow access from my phone over Tailscale
              <input
                type="checkbox"
                role="switch"
                className="switch"
                aria-describedby="phone-help"
                checked
                onChange={() => run(invoke<RemoteStatus>("set_remote_access", { on: false }))}
              />
            </label>
          </div>
        )}
        <p id="phone-help" className="muted">
          The phone's browser can then do all this window does, including typing into terminals. Only devices on your
          Tailscale network that enter the pairing token can reach it. Applies at once.
        </p>
        {status?.on && url && (
          <>
            <div className="settings-row">
              <button className="close" onClick={() => run(invoke<RemoteStatus>("new_remote_token"))}>
                Make a new token
              </button>
              <span className="muted">
                Anyone who sees or photographs the code or token can pair a phone. A new token unpairs phones using the old
                one and stops their notifications.
              </span>
            </div>
            <h3>Phones getting notifications</h3>
            {phones.length ? (
              <ul className="list accounts-list">
                {phones.map((p) => (
                  <li key={p.id} className="settings-row">
                    <span>
                      <span className="orb" role="img" aria-label="Connected" />
                      {p.label}, added {new Date(p.added_at).toLocaleDateString()}
                    </span>
                    <button
                      className="close"
                      aria-label={`Remove ${p.label}`}
                      onClick={() => run(invoke("remove_push_phone", { id: p.id }).then(() => invoke<RemoteStatus>("remote_access")))}
                    >
                      Remove
                    </button>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="muted">None. On the phone, in Harness: Settings, then Turn on notifications.</p>
            )}
            {import.meta.env.DEV && (
              <p className="muted">
                This is a development build, so the phone gets the page in <code>dist/</code>, which{" "}
                <code>npm run dev</code> rebuilds whenever the UI changes. Reload the phone's page after a change.
              </p>
            )}
          </>
        )}
      </div>
      <div className="settings-row settings-actions">
        <button className="close" data-primary onClick={() => dialog.current?.close()}>
          Close
        </button>
      </div>
    </dialog>
  );
}

// The pairing link as a QR code. The token rides in the fragment (after #), which the browser never sends to the
// server; the pairing page reads it from there (PAIR_PAGE in remote.rs). Encoded here, so the token goes nowhere else.
function PairingCode({ link }: { link: string }) {
  const { size, path } = useMemo(() => {
    const qr = qrcode(0, "M");
    qr.addData(link);
    qr.make();
    const n = qr.getModuleCount();
    let path = "";
    for (let r = 0; r < n; r++) for (let c = 0; c < n; c++) if (qr.isDark(r, c)) path += `M${c + 4} ${r + 4}h1v1h-1z`;
    return { size: n + 8, path }; // 4 modules of quiet zone on each side
  }, [link]);
  // A whole number of CSS pixels per module keeps the edges sharp: about 160 to 200 px for this link's length.
  const px = size * Math.max(3, Math.round(170 / size));
  return (
    <svg className="pairing-code" role="img" aria-label="QR code for pairing your phone" width={px} height={px} viewBox={`0 0 ${size} ${size}`} shapeRendering="crispEdges">
      <rect width={size} height={size} fill="#fff" />
      <path d={path} fill="#000" />
    </svg>
  );
}

export { AccountUsageRows, BreakAlert, HandsOnTime, PairPhoneDialog, PhoneWelcome, SettingsDialog, SettingsForm, Setup, Updates };
export type { Settings };
