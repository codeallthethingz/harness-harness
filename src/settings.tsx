import { useEffect, useId, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { invoke, isRemote } from "./transport";
import { CopyIcon } from "./CopyIcon";
import { MODELS, openLink, type Persona, type SetupCheck } from "./util";
import { SessionTerminal } from "./terminal";
import { ClaudeAccounts } from "./accounts";
import { PhoneNotifications } from "./phone";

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

export { BreakAlert, HandsOnTime, SettingsDialog, SettingsForm, Setup };
export type { Settings };
