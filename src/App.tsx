import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ClipboardEvent, type CSSProperties, type FormEvent, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { Channel, checkConnection, connection, invoke, isRemote, poll, shown, UNREACHABLE, WELCOME_KEY } from "./transport";
import { copyText } from "./clipboard";
import { CopyIcon } from "./CopyIcon";
import { Terminal, type ILinkProvider, type ITerminalOptions } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { createPortal } from "react-dom";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeRaw from "rehype-raw";
import rehypeSanitize from "rehype-sanitize";
import { createLowlight, common } from "lowlight";
import { toJsxRuntime } from "hast-util-to-jsx-runtime";
import { Fragment, jsx, jsxs } from "react/jsx-runtime";
import qrcode from "qrcode-generator";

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

const usagePercent = (u: number) => (u === 0 ? "none" : u < 1 ? "less than 1%" : `about ${Math.round(u)}%`);
const usageText = ([fiveHour, week]: [number, number]) =>
  `Estimated use by this project: ${usagePercent(fiveHour)} of the Claude account's 5-hour limit and ${usagePercent(week)} of its weekly limit`;

// The faded line under a project's name, short, and the full sentence for its tooltip: its fixed account; none on
// Automatic or the main login.
function accountTag(project: Project): [string, string] | null {
  return !project.automatic && project.account ? [project.account, `On the Claude account ${project.account}`] : null;
}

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
  agents: Agent[];
  cold?: Cold | null;
};

// Set when a session has been idle longer than its prompt cache lasts (an hour) with more than 100,000 tokens of
// context: its next message re-sends all of them at the price of writing the cache again.
type Cold = { minutes: number; tokens: number };

type Agent = {
  name: string;
  working: boolean;
  closed?: boolean;
  // The model of its last assistant turn, and the tokens that turn sent; null with no transcript.
  model?: string | null;
  tokens?: number | null;
  // Passed back to transcript_log to read the agent's transcript.
  transcript?: string | null;
  // While working: the working tree (or a folder in it) its transcript last named.
  worktree?: string | null;
  // The agent's own tmux pane (`%<number>`) while tmux lists it, where the message field types; null otherwise.
  pane?: string | null;
  cold?: Cold | null;
  // What it was last given to do, in a few words.
  intent?: string | null;
  // Its persona (coder, researcher, ...), from the agent type it was started with.
  persona?: string | null;
  // Waiting on the user, as a session's `asking`.
  asking?: boolean;
  asked?: Asked | null;
};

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

// What the main area shows: a row (by its key), or one of its session's agents by name, or one of
// the pull requests of the repository at the folder `cwd` by number, or one of the Markdown files
// of the folder `cwd`. `file` is an important file's absolute path and `label` its row label.
// `tree`: `file` was picked in a file tree in the session panel, so it is read with read_file, not read_markdown.
// `metrics`: the selected project's Metrics, shown in place of the queue.
type View = { session: string; agent?: string; pr?: number; cwd?: string; file?: string; tree?: boolean; artifact?: string; label?: string; metrics?: boolean };

const baseName = (path: string) => path.split("/").pop() || path;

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

// The http(s) addresses printed in a terminal as clickable links, also one that wraps onto the next lines.
// A click that ends a drag-selection is not taken as a click on the link.
// shortcut: counts one cell per character, so a wide character (CJK, some emoji) earlier on the line shifts the
// underline off the address; map through the line's cells if that shows up.
function addressLinks(term: Terminal, open: (url: string) => void): ILinkProvider {
  return {
    provideLinks(y, callback) {
      const buf = term.buffer.active;
      let first = y - 1;
      while (first > 0 && buf.getLine(first)?.isWrapped) first--;
      let last = y - 1;
      while (buf.getLine(last + 1)?.isWrapped) last++;
      let text = "";
      for (let i = first; i <= last; i++) text += buf.getLine(i)?.translateToString(i === last) ?? "";
      const at = (o: number) => ({ x: (o % term.cols) + 1, y: first + Math.floor(o / term.cols) + 1 });
      const links = [...text.matchAll(/https?:\/\/[^\s"'<>`]+/g)].flatMap((m) => {
        const url = m[0].replace(/[.,;:!?)\]]+$/, "");
        const range = { start: at(m.index), end: at(m.index + url.length - 1) };
        if (range.start.y > y || range.end.y < y) return [];
        return [{ range, text: url, activate: () => term.hasSelection() || open(url) }];
      });
      callback(links.length ? links : undefined);
    },
  };
}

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

// `onLink` gets the http(s) address of a link clicked in it: a printed one or an OSC 8 hyperlink.
function mountTerminal(el: HTMLElement, onLink: (url: string) => void) {
  // xterm drops OSC 8 links that are not http(s) before calling `linkHandler`, since allowNonHttpProtocols is off.
  const term = new Terminal({ ...TERMINAL_OPTIONS, linkHandler: { activate: (_e, url) => term.hasSelection() || onLink(url) } });
  term.registerLinkProvider(addressLinks(term, onLink));
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(el);
  // xterm sends Shift+Enter as a bare CR, same as Enter; ESC CR is what Claude Code takes as a new line.
  // shortcut: programs other than Claude Code see Alt+Enter, until xterm supports the kitty keyboard protocol.
  term.attachCustomKeyEventHandler((e) => {
    if (e.key !== "Enter" || !e.shiftKey || e.ctrlKey || e.altKey || e.metaKey || e.isComposing) return true;
    if (e.type === "keydown") term.input("\x1b\r");
    return false;
  });
  // xterm has no touch scrolling, so a one-finger vertical drag becomes a line-sized wheel event per row dragged,
  // which xterm handles as it does the Mac's wheel: a mouse report if the app asked for them, else Up/Down on the alternate screen.
  let touchY = 0;
  const touch = new AbortController();
  el.addEventListener("touchstart", (e) => (touchY = e.touches[0].clientY), { passive: true, signal: touch.signal });
  el.addEventListener(
    "touchmove",
    (e) => {
      if (e.touches.length !== 1) return;
      e.preventDefault(); // no page scroll or bounce behind the terminal
      const { clientX, clientY } = e.touches[0];
      const row = el.clientHeight / term.rows;
      while (Math.abs(clientY - touchY) >= row) {
        const back = clientY > touchY; // finger moving down shows earlier lines, as with natural scrolling
        touchY += back ? row : -row;
        term.element?.dispatchEvent(new WheelEvent("wheel", { deltaY: back ? -1 : 1, deltaMode: WheelEvent.DOM_DELTA_LINE, clientX, clientY }));
      }
    },
    { passive: false, signal: touch.signal },
  );
  // A phone keyboard edits xterm's hidden textarea as a document: Gboard types each word as a composition, reopens the
  // last word to backspace into it, and replaces it to autocorrect; iOS rewrites "  " to ". ". xterm assumes the text
  // only grows, so it resends or loses text and the line drifts from what the keyboard shows. On a touch screen the
  // textarea is the line instead: each change to it goes to the terminal as a backspace per character from the first
  // change on, then the new text. xterm never sees a key that types text, even one with a real key code (iOS letters,
  // Gboard's space, a paired keyboard), since it would send the character itself and the correction would be lost.
  // Keys that do not type text (Enter, Backspace, arrows, Ctrl) and paste stay xterm's. A desktop keyboard keeps xterm's.
  if (matchMedia("(pointer: coarse)").matches) {
    const ta = term.textarea!;
    // Corrections and suggestions on; capitals stay off, since a command, a path or a "y" should not start with one.
    ta.setAttribute("autocorrect", "on");
    ta.setAttribute("spellcheck", "true");
    let line = ""; // the textarea's text as the terminal has it
    let composing = false;
    let sending = false;
    const own = { capture: true, signal: touch.signal };
    const compose = (e: Event) => (e.stopPropagation(), (composing = e.type !== "compositionend"));
    for (const type of ["compositionstart", "compositionupdate", "compositionend"]) el.addEventListener(type, compose, own);
    const types = (e: globalThis.KeyboardEvent) => e.keyCode === 229 || e.key === "Unidentified" || (/^.$/u.test(e.key) && !e.ctrlKey && !e.altKey && !e.metaKey);
    for (const type of ["keydown", "keypress"]) el.addEventListener(type as "keydown", (e) => types(e) && e.stopPropagation(), own);
    ta.addEventListener("blur", () => (composing = false), { signal: touch.signal });
    const send = (data: string) => ((sending = true), term.input(data), (sending = false));
    // Backspace on an empty textarea changes nothing, so no input event follows.
    el.addEventListener("beforeinput", (e) => !ta.value && (e as InputEvent).inputType === "deleteContentBackward" && send("\x7f"), own);
    el.addEventListener(
      "input",
      (e) => {
        const after = ta.value;
        if (!/Paste|Drop/.test((e as InputEvent).inputType)) {
          e.stopPropagation();
          let same = 0;
          while (same < line.length && line[same] === after[same]) same++;
          const edit = "\x7f".repeat(line.length - same) + after.slice(same);
          if (edit) send(edit.replace(/\n/g, "\r"));
        }
        line = ta.value; // "" if a line break just reset it
      },
      own,
    );
    // Enter, Backspace, a key bar key or a line break leaves the terminal's line out of step with the textarea, so both start
    // afresh. Not while a word is being composed: xterm's replies to the program (cursor position, focus and mouse reports)
    // come through here too, and emptying the textarea under a composition can make the keyboard resend the whole word.
    term.onData((d) => /[\0-\x1f\x7f]/.test(d) && (d.includes("\r") || (!sending && !composing)) && (ta.value = line = ""));
  }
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
      touch.abort();
      term.dispose();
    },
  };
}

// The phone layout's key bar (see .keybar in styles.css): keys a phone keyboard lacks, as the bytes xterm sends for them.
// The kind, if any, is a class on the button: the arrows tinted as a group, Ctrl+C red at the end.
const KEY_BAR: [label: string, name: string, bytes: string, kind?: "arrow" | "danger"][] = [
  ["Esc", "Escape", "\x1b"],
  ["Tab", "Tab", "\t"],
  ["⇧Tab", "Shift+Tab", "\x1b[Z"],
  ["←", "Left", "\x1b[D", "arrow"],
  ["↑", "Up", "\x1b[A", "arrow"],
  ["↓", "Down", "\x1b[B", "arrow"],
  ["→", "Right", "\x1b[C", "arrow"],
  ["^C", "Ctrl+C", "\x03", "danger"],
];

// A live, typeable terminal attached to a tmux session. Stays mounted while hidden so switching is instant. With `setup`
// instead, the first-start setup's Claude Code, told to install those missing items (read once, when it opens), or with
// "gh", the setup's `gh auth login`.
function SessionTerminal({
  tmuxSession,
  setup,
  shown,
  onLink,
  onExit,
}: {
  tmuxSession?: string;
  setup?: string[] | "gh";
  shown: boolean;
  onLink: (url: string) => void;
  onExit?: () => void;
}) {
  const el = useRef<HTMLDivElement>(null);
  // Read at click time, so the terminal is not remounted when the handler changes.
  const link = useRef(onLink);
  link.current = onLink;
  const term = useRef<Terminal | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [imageNote, setImageNote] = useState<{ text: string; error?: true } | null>(null);
  const imageInput = useRef<HTMLInputElement>(null);

  // Images from "Add image" or pasted at the Mac: each is saved on the Mac and its path pasted into the terminal,
  // followed by a space and no Enter, so the user goes on typing and sends it.
  async function addImages(files: File[]) {
    for (const [n, file] of files.entries()) {
      const name = file.name || "the pasted image";
      setImageNote({ text: `Uploading ${name}${files.length > 1 ? ` (${n + 1} of ${files.length})` : ""}…` });
      try {
        const path = await saveImage(await sendableImage(file));
        term.current?.paste(path);
        term.current?.input(" ");
        setImageNote({ text: `Added ${name}; send your message to include it.` });
      } catch (e) {
        return setImageNote({ text: `Not added: ${name}: ${String(e)}`, error: true });
      }
    }
  }
  const addRef = useRef(addImages);
  addRef.current = addImages;

  useEffect(() => {
    const { term: t, dispose } = mountTerminal(el.current!, (url) => link.current(url));
    term.current = t;
    // A fresh id per mount, so a quick remount cannot close the terminal it just opened. The setup terminal's id is
    // fixed in the app, which replaces an open one, so a remount cannot leave a second Claude Code running.
    const id = setup ? "setup" : crypto.randomUUID();
    const output = new Channel<ArrayBuffer>();
    let live = true;
    // An empty chunk is the end of output: the program in the terminal exited.
    output.onmessage = (bytes) => {
      const b = new Uint8Array(bytes);
      if (live) b.length ? t.write(b) : onExit?.();
    };
    const fail = (e: unknown) => setError(String(e));
    const size = { rows: t.rows, cols: t.cols, onOutput: output };
    (setup === "gh"
      ? invoke("open_gh_login", size)
      : setup
        ? invoke("open_setup_terminal", { missing: setup, ...size })
        : invoke("open_terminal", { id, session: tmuxSession, ...size })
    ).then(
      () => {
        // Catch up on any refit that happened while it was opening.
        invoke("resize_terminal", { id, rows: t.rows, cols: t.cols }).catch(fail);
      },
      fail,
    );
    const data = t.onData((d) => invoke("write_terminal", { id, data: d }).catch(fail));
    const resize = t.onResize(({ rows, cols }) => invoke("resize_terminal", { id, rows, cols }).catch(() => {}));
    // Before xterm's own paste handler, which would paste only the clipboard's text.
    const onPaste = (e: globalThis.ClipboardEvent) => {
      const files = [...(e.clipboardData?.files ?? [])].filter((f) => f.type.startsWith("image/"));
      if (!files.length) return;
      e.preventDefault();
      e.stopPropagation();
      addRef.current(files);
    };
    el.current!.addEventListener("paste", onPaste, true);
    const host = el.current!;
    return () => {
      host.removeEventListener("paste", onPaste, true);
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

  // Through term.input, so the bytes take the typed keys' path to tmux. Arrows follow the application cursor mode as xterm's do.
  const press = (bytes: string) => {
    const t = term.current;
    t?.input(t.modes.applicationCursorKeysMode && /^\x1b\[[A-D]$/.test(bytes) ? bytes.replace("[", "O") : bytes);
  };

  return (
    <div className="pane" hidden={!shown}>
      {error && <p className="error">{error}</p>}
      <div ref={el} className="term" />
      {imageNote && (
        <p className={`term-note ${imageNote.error ? "error" : "muted"}`} role={imageNote.error ? "alert" : "status"}>
          {imageNote.text}
        </p>
      )}
      <div className="keybar" role="toolbar" aria-label="Terminal keys">
        {KEY_BAR.map(([label, name, bytes, kind], i) => [
          // Away from Esc and Ctrl+C, so a missed tap cannot interrupt Claude.
          i === 3 && (
            <button key="image" aria-label="Add image" title="Add image" onClick={() => imageInput.current?.click()}>
              <ImageIcon />
            </button>
          ),
          // Mousedown would move focus off the terminal and close the on-screen keyboard.
          <button key={name} className={kind} aria-label={name} onMouseDown={(e) => e.preventDefault()} onClick={() => press(bytes)}>
            {label}
          </button>,
        ])}
        <input
          ref={imageInput}
          type="file"
          accept="image/*"
          multiple
          hidden
          onChange={(e) => {
            addImages([...(e.target.files ?? [])].slice(0, MAX_IMAGES));
            e.target.value = "";
            term.current?.focus();
          }}
        />
      </div>
    </div>
  );
}

// What `setup_check` returns: each thing Harness needs on the Mac, and whether some of it was installed after the app
// started, so the app can run it only after a restart.
type SetupCheck = { items: { name: string; found: boolean }[]; restart: boolean };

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

// One piece of an agent's log, as `transcript_log` returns it.
type Entry = { key: string; time: string | null } & (
  | { kind: "task" | "message"; from: string | null; text: string }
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

// Files and transcripts keep raw HTML as text (react-markdown's default without rehype-raw). A pull
// request description renders its HTML through rehype-sanitize's GitHub allow-list. An image shows
// as its alt text so nothing remote loads (a description's images: see PrImage), and only http(s) links do anything, opening
// in the default browser instead of the app window.
const MD_PLUGINS = [remarkGfm];
const MD_HTML_PLUGINS = [rehypeRaw, rehypeSanitize];

// Syntax colouring as a tree turned into React elements, so no HTML string is ever injected.
const lowlight = createLowlight(common);
const highlight = (lang: string, code: string): ReactNode =>
  toJsxRuntime(lowlight.highlight(lang, code), { Fragment, jsx, jsxs });

const MD_COMPONENTS: Components = {
  code: ({ className, children }) => {
    const lang = /language-(\S+)/.exec(className ?? "")?.[1];
    return (
      <code className={className}>
        {lang && typeof children === "string" && lowlight.registered(lang) ? highlight(lang, children) : children}
      </code>
    );
  },
  // A code block gets its own copy buttons, holding only its code.
  pre: ({ node, children }) => {
    const code = node?.children[0];
    const text = (code?.type === "element" && code.children[0]?.type === "text" ? code.children[0].value : "").replace(/\n$/, "");
    return (
      <CopyBox text={text}>
        <pre>{children}</pre>
      </CopyBox>
    );
  },
  img: ({ alt }) => <>{alt}</>,
  a: ({ href, children }) =>
    /^https?:\/\//.test(href ?? "") ? (
      <a href={href} onClick={(e) => (e.preventDefault(), openLink(href!))}>{children}</a>
    ) : (
      <>{children}</>
    ),
};

// A description's images, by folder and link, kept for the life of the page so a refresh or a return to the
// pull request shows them at once; a failure is forgotten, so the next view asks again.
const prImages = new Map<string, { image: Promise<string>; url?: string }>();

// An image in a pull request description. The Mac fetches it with `gh` (src-tauri/src/git.rs `pull_request_image`)
// and refuses anything but an image file in this repository, so the page never loads a remote address itself.
function PrImage({ cwd, src, alt }: { cwd: string; src?: string; alt?: string }) {
  const key = `${cwd}\n${src}`;
  const [shown, setShown] = useState<{ url?: string; error?: string }>(() => ({ url: prImages.get(key)?.url }));
  useEffect(() => {
    if (!src) return;
    let entry = prImages.get(key);
    if (!entry) {
      const e: { image: Promise<string>; url?: string } = { image: invoke<string>("pull_request_image", { cwd, url: src }) };
      e.image.then((url) => (e.url = url), () => prImages.delete(key));
      prImages.set(key, (entry = e));
    }
    let live = true;
    entry.image.then((url) => live && setShown({ url }), (e) => live && setShown({ error: String(e) }));
    return () => void (live = false);
  }, [cwd, src, key]);
  if (shown.url) return <ZoomImage src={shown.url} alt={alt} loading="lazy" />;
  if (!shown.error) return <>{alt}</>;
  return (
    <>
      {/^https:\/\//.test(src ?? "") ? <a href={src} onClick={(e) => (e.preventDefault(), invoke("open_url", { url: src }))}>{alt || src}</a> : alt}
      <span className="muted"> (image not shown: {shown.error})</span>
    </>
  );
}

// A sent message's images: Claude Code records each pasted one as `[Image: source: <path>]`, and a queue worker's
// prompt lists them under IMAGES_HEADING as `- <path>`. Only a file name in Harness's attachments folder counts.
const IMAGES_HEADING = "Images that come with it; Read each one:";
const ATTACHMENT_LINE = /^(?:- |\[Image: source: )?\/.*\/dev\.harness\.desktop\/attachments\/([\w-]+\.(?:png|jpg|gif|webp))\]?$/;
const splitImages = (text: string) => {
  const names: string[] = [];
  const rest = text.split("\n").filter((l) => {
    const name = ATTACHMENT_LINE.exec(l.trim())?.[1];
    if (name) names.push(name);
    return !name;
  });
  const out = rest.join("\n");
  return { text: (names.length ? out.replace(IMAGES_HEADING, "") : out).trim(), names };
};

// Saved images by file name, kept for the life of the page; a failure is forgotten, so the next view asks again.
const attachmentImages = new Map<string, Promise<string>>();

// One image sent with a message, read back from the Mac (src-tauri/src/attachments.rs `read`).
function AttachmentImage({ name }: { name: string }) {
  const [shown, setShown] = useState<{ url?: string; error?: string }>({});
  useEffect(() => {
    let image = attachmentImages.get(name);
    if (!image) {
      image = invoke<string>("read_attachment", { name });
      image.catch(() => attachmentImages.delete(name));
      attachmentImages.set(name, image);
    }
    let live = true;
    image.then((url) => live && setShown({ url }), (e) => live && setShown({ error: String(e) }));
    return () => void (live = false);
  }, [name]);
  if (shown.url) return <ZoomImage className="log-image" src={shown.url} alt="Sent image" />;
  return <span className="muted">{shown.error ? `Image not shown: ${shown.error}` : "Image"}</span>;
}

// `cwd`: the repository of a pull request whose description this is; only then are images shown.
function Markdown({ text, html, cwd }: { text: string; html?: boolean; cwd?: string }) {
  const components = useMemo<Components>(
    () => (cwd ? { ...MD_COMPONENTS, img: ({ src, alt }) => <PrImage cwd={cwd} src={typeof src === "string" ? src : undefined} alt={alt} /> } : MD_COMPONENTS),
    [cwd],
  );
  return (
    <div className="md">
      <ReactMarkdown remarkPlugins={MD_PLUGINS} rehypePlugins={html ? MD_HTML_PLUGINS : undefined} components={components}>{text}</ReactMarkdown>
    </div>
  );
}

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
          <div className="log-from">{e.kind === "task" ? "Task" : "Message"}{e.from && ` from ${e.from}`}</div>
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

// Copies one transcript entry or code block (its .copy-box parent); the icon turns to a tick for a second.
function CopyButton({ text, pos }: { text: string; pos: "top" | "bottom" }) {
  const [done, setDone] = useState(false);
  return (
    <button
      className={`log-copy ${pos}`}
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

// A box at least this tall (px) gets a second copy button at its bottom; a shorter one has them too close together.
const TALL_BOX_PX = 120;

// One transcript entry or code block with its copy buttons; `tall` follows the rendered height, which changes as the entry grows or the pane resizes.
function CopyBox({ text, children }: { text?: string | null; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = ref.current!;
    const ro = new ResizeObserver(() => el.classList.toggle("tall", el.offsetHeight >= TALL_BOX_PX));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  return (
    <div className="copy-box" ref={ref}>
      {text != null && <CopyButton text={text} pos="top" />}
      {text != null && <CopyButton text={text} pos="bottom" />}
      {children}
    </div>
  );
}

function Time({ iso }: { iso: string }) {
  const d = new Date(iso);
  return (
    <time className="log-time" dateTime={iso} title={d.toLocaleString()}>
      {d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" })}
    </time>
  );
}

// An agent's unanswered question at the end of its log: a button per choice and, for a single choice, a field for
// another answer. Answering presses the keys in its terminal (`answer_question`); a lone single choice answers on click.
export function AskCard({ asked, pane }: { asked: Asked; pane: string | null | undefined }) {
  const questions = asked.questions;
  const [picks, setPicks] = useState<number[][]>(() => questions.map(() => []));
  const [other, setOther] = useState<string[]>(() => questions.map(() => ""));
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const sendAnswers = (chosen: number[][], typed: string[]) => {
    if (!pane) return;
    setSending(true);
    setError(null);
    // Stays disabled once answered, until the card goes with the next poll: a second answer could land on a later prompt.
    invoke("answer_question", { pane, answers: buildAnswers(questions, chosen, typed, asked.screen) }).catch((e) => {
      setError(String(e));
      setSending(false);
    });
  };
  const lone = questions.length === 1 && !questions[0].multiSelect;
  const pick = (i: number, n: number) => {
    const nextPicks = replaceAt(picks, i, pickChoice(picks[i], n, questions[i].multiSelect));
    const nextOther = questions[i].multiSelect ? other : replaceAt(other, i, "");
    setPicks(nextPicks);
    setOther(nextOther);
    if (lone) sendAnswers(nextPicks, nextOther);
  };
  const typeOther = (i: number, text: string) => {
    setOther(replaceAt(other, i, text));
    setPicks(replaceAt(picks, i, []));
  };
  const ready = isAllAnswered(questions, picks, other);
  const locked = sending || !pane;
  return (
    <div className="log-message ask">
      {questions.map((q, i) => (
        <AskFieldset
          key={i}
          question={q}
          picked={picks[i]}
          other={other[i]}
          disabled={locked}
          screen={asked.screen}
          onPick={(n) => pick(i, n)}
          onOther={(text) => typeOther(i, text)}
          onEnter={() => ready && sendAnswers(picks, other)}
        />
      ))}
      <AskAnswerButton lone={lone} typed={other[0]} ready={ready} sending={sending} locked={locked} onClick={() => sendAnswers(picks, other)} />
      {!pane && <p className="muted">This agent has no terminal of its own, so the question cannot be answered here.</p>}
      {error && <p className="error" role="alert">{error}</p>}
    </div>
  );
}

type AskQuestion = Asked["questions"][number];

// What `answer_question` presses for each question. An answer typed in the field is the choice after the listed ones,
// Claude Code's "Type something." line.
function buildAnswers(questions: AskQuestion[], picks: number[][], other: string[], screen: boolean | undefined) {
  return questions.map((q, i) => (!q.multiSelect && other[i].trim() ? { picks: [q.options.length + 1], text: other[i] } : { picks: picks[i], multi: q.multiSelect, screen }));
}

// `xs` with item `i` replaced by `x`.
function replaceAt<T>(xs: T[], i: number, x: T) {
  return xs.map((y, j) => (j === i ? x : y));
}

// Whether every question has a choice or, for a single choice, an answer typed in the field.
function isAllAnswered(questions: AskQuestion[], picks: number[][], other: string[]) {
  return questions.every((q, i) => picks[i].length > 0 || (!q.multiSelect && other[i].trim()));
}

// The card's Answer button. A lone single choice answers on click, so it has the button only for an answer typed in
// the field (`typed`, the first question's).
function AskAnswerButton({ lone, typed, ready, sending, locked, onClick }: {
  lone: boolean;
  typed: string;
  ready: boolean;
  sending: boolean;
  locked: boolean;
  onClick: () => void;
}) {
  if (lone && !typed.trim()) return null;
  return (
    <button className="close" disabled={(!lone && !ready) || locked} onClick={onClick}>
      {sending ? "Answering…" : "Answer"}
    </button>
  );
}

// A question's choices after choice `n` is clicked: toggled in a multiple choice question, the only one in a single one.
function pickChoice(picked: number[], n: number, multi: boolean) {
  if (!multi) return [n];
  return picked.includes(n) ? picked.filter((c) => c !== n) : [...picked, n];
}

// One question of an AskCard: its choices and, for a single choice not shown on screen, the field for another answer.
function AskFieldset({ question, picked, other, disabled, screen, onPick, onOther, onEnter }: {
  question: AskQuestion;
  picked: number[];
  other: string;
  disabled: boolean;
  screen: boolean | undefined;
  onPick: (n: number) => void;
  onOther: (text: string) => void;
  onEnter: () => void;
}) {
  return (
    <fieldset disabled={disabled}>
      <legend className="log-from">{question.header || "Question"}</legend>
      <Markdown text={question.question} />
      <div className="ask-choices">
        {question.options.map((c, n) => (
          <AskChoice key={n} choice={c} multi={question.multiSelect} pressed={picked.includes(n + 1)} onClick={() => onPick(n + 1)} />
        ))}
      </div>
      {!question.multiSelect && !screen && (
        <input
          aria-label={`Other answer to: ${question.question}`}
          placeholder="Other"
          value={other}
          onChange={(e) => onOther(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing) onEnter();
          }}
        />
      )}
    </fieldset>
  );
}

// A choice's button: a box to tick in a multiple choice question, its description after the label and as its tooltip.
function AskChoice({ choice, multi, pressed, onClick }: { choice: AskQuestion["options"][number]; multi: boolean; pressed: boolean; onClick: () => void }) {
  return (
    <button className="close" aria-pressed={pressed} title={choice.description || undefined} onClick={onClick}>
      {multi && (pressed ? "☑ " : "☐ ")}
      {choice.label}
      {choice.description && <span className="muted"> — {choice.description}</span>}
    </button>
  );
}

// An agent's transcript as a log, newest at the bottom, refreshed every second.
// On a touch screen Return adds a line, as in the Conversation box, and the Send button sends.
const touch = matchMedia("(pointer: coarse)").matches;

// `assistant`: the Assistant's page (see AssistantView), a conversation with these parts; the field stays while it has no pane.
type AssistantParts = { intro: ReactNode; notice: ReactNode; bar: ReactNode };

// Images added to a message (ImageField): each is saved on the Mac as soon as it is added (attachments.rs), and
// the message ends with the saved files' paths, one per line, which Claude Code reads as images.
const MAX_IMAGE = 10 * 1024 * 1024;
const MAX_IMAGES = 6;
// What Claude Code reads; anything else that the browser can show (HEIC from an iPhone) is redrawn as JPEG.
const SENDABLE = ["image/png", "image/jpeg", "image/gif", "image/webp"];
// A redrawn image's longest side; Claude scales larger images down to about this anyway.
const MAX_SIDE = 2048;
type Image = { id: number; name: string; url?: string; path?: string; error?: string };
let imageIds = 0;

const withImages = (text: string, images: Image[]) =>
  [text, ...images.flatMap((i) => (i.path ? [i.path] : []))].filter(Boolean).join("\n\n");

const saveImage = async (blob: Blob) => invoke<string>("save_attachment", new Uint8Array(await blob.arrayBuffer()));

async function sendableImage(file: File): Promise<Blob> {
  if (SENDABLE.includes(file.type) && file.size <= MAX_IMAGE) return file;
  if (file.type && !file.type.startsWith("image/")) throw "This file is not an image. Add a PNG, JPEG, GIF, WebP or HEIC image.";
  const url = URL.createObjectURL(file);
  try {
    const img = new Image();
    img.src = url;
    await img.decode().catch(() => {
      throw file.size > MAX_IMAGE ? "This image is larger than 10 MB." : "This image's format cannot be read here. Add a PNG, JPEG, GIF or WebP image.";
    });
    const scale = Math.min(1, MAX_SIDE / Math.max(img.naturalWidth, img.naturalHeight));
    const canvas = document.createElement("canvas");
    canvas.width = Math.round(img.naturalWidth * scale);
    canvas.height = Math.round(img.naturalHeight * scale);
    canvas.getContext("2d")!.drawImage(img, 0, 0, canvas.width, canvas.height);
    const blob = await new Promise<Blob | null>((r) => canvas.toBlob(r, "image/jpeg", 0.85));
    if (!blob || blob.size > MAX_IMAGE) throw "This image is larger than 10 MB.";
    return blob;
  } finally {
    URL.revokeObjectURL(url);
  }
}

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

function useImages(box: RefObject<HTMLTextAreaElement | null>) {
  const [images, setImages] = useState<Image[]>([]);
  const [note, setNote] = useState<string | null>(null);
  const update = (id: number, change: Partial<Image>) => setImages((list) => list.map((i) => (i.id === id ? { ...i, ...change } : i)));
  function add(files: File[]) {
    box.current?.focus();
    const room = MAX_IMAGES - images.length;
    setNote(files.length > room ? `A message can carry at most ${MAX_IMAGES} images${room > 0 ? `; only the first ${room} were added` : ""}.` : null);
    for (const file of files.slice(0, Math.max(room, 0))) {
      const id = ++imageIds;
      setImages((list) => [...list, { id, name: file.name || "Pasted image" }]);
      sendableImage(file)
        .then(async (blob) => {
          update(id, { url: URL.createObjectURL(blob) });
          update(id, { path: await saveImage(blob) });
        })
        .catch((e) => update(id, { error: String(e) }));
    }
  }
  function remove(id: number) {
    const url = images.find((i) => i.id === id)?.url;
    if (url) URL.revokeObjectURL(url);
    setImages((list) => list.filter((i) => i.id !== id));
    setNote(null);
  }
  // Images pasted from the clipboard; text pastes as usual.
  function onPaste(e: ClipboardEvent) {
    const files = [...e.clipboardData.files].filter((f) => f.type.startsWith("image/"));
    if (!files.length) return;
    e.preventDefault();
    add(files);
  }
  return {
    images,
    note,
    add,
    remove,
    onPaste,
    uploading: images.some((i) => !i.path && !i.error),
    ready: images.some((i) => i.path),
    clear: () => (images.forEach((i) => i.url && URL.revokeObjectURL(i.url)), setImages([]), setNote(null)),
  };
}

// An image that opens full-window on click, fit to the window; a click on it switches to its original size and back
// when it is larger than shown. A click outside it, the X or Escape closes it.
function ZoomImage({ src, alt, className, loading }: { src: string; alt?: string; className?: string; loading?: "lazy" }) {
  const [open, setOpen] = useState(false);
  const [full, setFull] = useState(false);
  const [canZoom, setCanZoom] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (open) dialog.current?.showModal();
  }, [open]);
  return (
    <>
      <button type="button" className="zoom-open" aria-label="Show image full size" onClick={() => setOpen(true)}>
        <img className={className} src={src} alt={alt} loading={loading} />
      </button>
      {open && (
        <dialog ref={dialog} className={full ? "zoom full" : "zoom"} aria-label={alt} onClose={() => (setOpen(false), setFull(false))} onClick={(e) => e.target === e.currentTarget && dialog.current?.close()}>
          <img
            src={src}
            alt={alt}
            className={canZoom ? "can-zoom" : undefined}
            onLoad={(e) => setCanZoom(e.currentTarget.naturalWidth > e.currentTarget.width || e.currentTarget.naturalHeight > e.currentTarget.height)}
            onClick={(e) => (e.stopPropagation(), canZoom && setFull((f) => !f))}
          />
          <button type="button" className="zoom-close" aria-label="Close" onClick={() => dialog.current?.close()}>
            ×
          </button>
        </dialog>
      )}
    </>
  );
}

// The images added to a message, above its field; AddImageButton adds them.
function ImageField({ state, disabled }: { state: ReturnType<typeof useImages>; disabled?: boolean }) {
  if (!state.images.length && !state.note) return null;
  return (
    <div className="images">
      {state.images.map((i, n) => (
        <div key={i.id} className="image">
          {i.url && !i.error ? <ZoomImage src={i.url} alt={`Image ${n + 1}: ${i.name}`} /> : <span className="image-empty" role="img" aria-label={`Image ${n + 1}: ${i.name}`} />}
          <span className={i.error ? "error" : "muted"} role={i.error ? "alert" : undefined}>
            {i.error ? `Not added: ${i.error}` : i.path ? "Ready" : "Uploading…"}
          </span>
          <button type="button" aria-label={`Remove image ${n + 1}`} disabled={disabled} onClick={() => state.remove(i.id)}>
            Remove
          </button>
        </div>
      ))}
      {state.note && (
        <p className="error" role="alert">
          {state.note}
        </p>
      )}
    </div>
  );
}

// A picture icon: below a multi-line box, or at the left of a one-row field.
function AddImageButton({ state, disabled }: { state: ReturnType<typeof useImages>; disabled?: boolean }) {
  const input = useRef<HTMLInputElement>(null);
  return (
    <>
      <input
        ref={input}
        type="file"
        accept="image/*"
        multiple
        hidden
        onChange={(e) => {
          state.add([...(e.target.files ?? [])]);
          e.target.value = "";
        }}
      />
      <button
        type="button"
        className="close add-image"
        aria-label="Add image"
        title="Add image"
        disabled={disabled || state.images.length >= MAX_IMAGES}
        onClick={() => input.current?.click()}
      >
        <ImageIcon />
      </button>
    </>
  );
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
  agent: Agent;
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
  // shortcut: same localStorage store as showClosed.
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
            {agent.cold && <p className="muted">{coldNote(agent.cold)}</p>}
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
                spellCheck
                autoCorrect="on"
                autoCapitalize="sentences"
                onChange={(e) => {
                  recall.current = null;
                  setText(e.target.value);
                }}
                onPaste={pictures.onPaste}
                onKeyDown={(e) => {
                  const up = e.key === "ArrowUp";
                  if ((up || e.key === "ArrowDown") && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey && !e.nativeEvent.isComposing) {
                    const sent = (log ?? []).flatMap((x) => ((x.kind === "task" || x.kind === "message") && x.from === null ? [x.text] : []));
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
            {agent.closed
              ? "This agent has closed, so messages cannot be sent to it."
              : "This agent has no terminal of its own, so messages cannot be typed to it."}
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
  checks: PullRequest["checks"] & { runs?: { name: string; state: "running" | "passed" | "failed"; result?: RunResult; step: string }[] };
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
// `onAgent` opens an agent's pane, `onWorker` a queue worker's agent log, as the Agents list does.
function DiffView({ project, cwd, number, workers, agents, multi, onMerged, onSent, onAgent, onWorker }: { project: string; cwd: string; number: number; workers: QueueItem[]; agents: Agent[]; multi: boolean; onMerged: () => void; onSent: () => void; onAgent: (name: string) => void; onWorker: (id: number) => void }) {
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
  const worktrees = useSyncExternalStore(subscribeWorktrees, () => worktreesOf)[cwd];

  // Three seconds on the merged screen, then back to the session's terminal.
  const merged = merge === "merged" || (pr !== null && typeof pr === "object" && pr.state === "MERGED");
  useEffect(() => {
    if (!merged) return;
    const timer = setTimeout(onMerged, 3000);
    return () => clearTimeout(timer);
  }, [merged]);

  const mergeAt = (head: string) => {
    setMerge("merging");
    setMergeError(null);
    invoke<{ reviewer: string; note: string; conflicts: Conflict[] }>("merge_pull_request", { cwd, number, head }).then(
      ({ reviewer, note, conflicts }) => {
        // The session is told only about the clean-up; the reviewer step is the user's.
        if (pr !== null && typeof pr === "object" && (pr.mine || pr.reviewRequested)) queueMergeNotice(cwd, number, pr.title, pr.headRefName, note);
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

  if (pr === null) return <p className="muted">Loading…</p>;
  if (typeof pr === "string") return <p className="muted">{pr}</p>;
  if (merged) return <p className="muted">This pull request was merged. {mergeNote}</p>;
  if (pr.state !== "OPEN") return <p className="muted">This pull request is no longer open.</p>;

  // UNKNOWN mergeability (GitHub still computing it after a push) leaves the button enabled.
  const blocked = pr.isDraft
    ? "Draft"
    : pr.mergeable === "CONFLICTING" || pr.mergeStateStatus === "DIRTY"
      ? "Has conflicts"
      : pr.mergeStateStatus === "BLOCKED"
        ? "Blocked by branch rules"
        : null;
  const context = `In pull request ${ref} (${pr.title}, branch ${pr.headRefName})`;
  // To the worker kept for this pull request while its checks run, else a new item at the front of the queue.
  const holder = workers.find((w) => w.state === "checks" && w.branch === pr.headRefName && w.worker_pane);
  const request = (instruction: string) =>
    holder
      ? invoke("send_to_pane", { pane: holder.worker_pane, text: `${context}: ${instruction}` }).then(() => "Sent to the agent working on it.")
      : invoke("add_finishing_item", { cwd, kind: "change", number, title: pr.title, branch: pr.headRefName, note: instruction }).then(
          () => "Added to the front of the queue.",
        );
  const busy = workOn(agents, workers, cwd, worktrees ?? [], pr.headRefName);
  const runs = (pr.checks.runs ?? []).filter((r) => r.result !== "skipped");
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
          if (pr.mine || pr.reviewRequested) queueMergeNotice(cwd, number, pr.title, pr.headRefName, r.note ?? "");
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
                {blocked === "Has conflicts" && (
                  <button
                    className="open"
                    disabled={resolveAsked === pr.headRefOid}
                    onClick={() => {
                      setResolveAsked(pr.headRefOid);
                      setMergeError(null);
                      request("Resolve conflicts.")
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
              <div key={w.agent ?? `worker-${w.item}`} className="muted busy-row">
                <button
                  className="busy-icon"
                  aria-label={w.agent ? `Open ${w.name}` : "Open the queue worker's log"}
                  title={w.name}
                  onClick={() => (w.agent ? onAgent(w.agent) : w.item !== undefined && onWorker(w.item))}
                >
                  <AgentIcon />
                </button>
                <span className="spinner" role="img" aria-label="Working" />
                {w.text && <span>{w.text}</span>}
              </div>
            ))}
            {runs.length > 0 && (
              <div className="muted busy-row checks-row">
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

// A small dot on the row that needs the user: red where something waits on them, blue where something changed that they have not opened.
const DOT_LABELS = { asking: "Waiting for your answer", ready: "Ready to merge", unread: "Unread" };
const Dot = ({ kind }: { kind: keyof typeof DOT_LABELS }) => (
  <span className={kind === "unread" ? "dot unread" : "dot"} role="img" aria-label={DOT_LABELS[kind]} title={DOT_LABELS[kind]} />
);

// Keys of what can turn blue: a session row, an agent, a queue item, a queue worker's row under Agents, a pull
// request row (`row` is a Row's key).
// `soleTarget` in App reads the session, agent, item and worker keys back by splitting on the newlines.
const unreadKey = {
  session: (row: string) => `s\n${row}`,
  agent: (row: string, name: string) => `a\n${row}\n${name}`,
  item: (id: number) => `q\n${id}`,
  worker: (id: number) => `w\n${id}`,
  pr: (cwd: string, number: number) => `pr\n${cwd}\n${number}`,
};

// A session or agent line in the sidebar; the name truncates, the marks do not. An agent's persona, model
// and tokens sit after its name on the top row.
function AgentLine({
  name,
  working,
  fable,
  closed,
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
}: Pick<Agent, "name" | "working" | "closed" | "intent"> & {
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
      className={closed ? "line closed" : "line"}
      aria-current={selected ? "true" : undefined}
      aria-expanded={expanded}
      onClick={onSelect}
    >
      {kind}
      {mark ?? (closed ? (
        <span className="ring" role="img" aria-label="Closed" />
      ) : working ? (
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
        {/* An idle or closed agent's intent is stale, so the grey line shows only while it works. */}
        {intent && working && !closed && (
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

// 12px line icons drawn in the icon colour (--icon): a panel group's type on its heading, or, with a `label`
// (read out and shown on hover), what a pull request row says about you.
function Icon({ children, label }: { children: ReactNode; label?: string }) {
  return (
    <svg
      className="icon"
      viewBox="0 0 12 12"
      width="12"
      height="12"
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : "true"}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      {label && <title>{label}</title>}
      {children}
    </svg>
  );
}

const PauseIcon = () => (
  <Icon>
    <path d="M4 2.5v7M8 2.5v7" />
  </Icon>
);

const PlayIcon = () => (
  <Icon>
    <path d="M3.5 2.2v7.6L9.5 6z" />
  </Icon>
);

const ReviewIcon = () => (
  <Icon label="You are a reviewer">
    <circle cx="5" cy="5" r="3.2" />
    <path d="M7.4 7.4 10.5 10.5" />
  </Icon>
);

const CommentIcon = () => (
  <Icon label="You have commented">
    <path d="M1.5 2.5h9v5.5H6l-2.5 2v-2h-2z" />
  </Icon>
);

const AgentIcon = ({ label }: { label?: string }) => (
  <Icon label={label}>
    <rect x="2" y="4" width="8" height="6" rx="1.5" />
    <path d="M6 4V2" />
    <circle cx="4.5" cy="7" r="0.5" />
    <circle cx="7.5" cy="7" r="0.5" />
  </Icon>
);

const ConversationIcon = () => (
  <Icon label="Research">
    <path d="M1.5 2.5h9v5.5H6l-2.5 2v-2h-2z" />
  </Icon>
);

const QrIcon = () => (
  <Icon>
    <path d="M1.5 1.5h3v3h-3zM7.5 1.5h3v3h-3zM1.5 7.5h3v3h-3zM7.5 7.5h1M10 7.5v1M7.5 10h3" />
  </Icon>
);

const TreeIcon = () => (
  <Icon>
    <path d="M1.5 3h3l1 1.2h5v5.3h-9z" />
  </Icon>
);

// A book: a context is reference material, not a working folder.
const ContextIcon = () => (
  <Icon>
    <path d="M2.5 10V2.5a1 1 0 0 1 1-1h6v8h-6a1 1 0 0 0 0 2h6" />
  </Icon>
);

const TrashIcon = () => (
  <Icon>
    <path d="M2 3h8M5 3V2h2v1M3 3l.5 7h5L9 3M5 5v3M7 5v3" />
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

const FileIcon = () => (
  <Icon>
    <path d="M3 1.5h4l2.5 2.5v6.5h-6.5zM7 1.5V4h2.5" />
  </Icon>
);

const ArtifactIcon = () => (
  <Icon>
    <rect x="1.5" y="2" width="9" height="8" rx="1" />
    <path d="M1.5 4.5h9M6 6v2.6M4.7 7.3h2.6" />
  </Icon>
);

// The GitHub mark is a filled shape drawn on a 16px grid, so it overrides the line style and scales down.
const GitHubIcon = () => (
  <Icon>
    <path
      transform="scale(.75)"
      fill="currentColor"
      stroke="none"
      d="M8 0c4.42 0 8 3.58 8 8a8.013 8.013 0 0 1-5.45 7.59c-.4.08-.55-.17-.55-.38 0-.27.01-1.13.01-2.2 0-.75-.25-1.23-.54-1.48 1.78-.2 3.65-.88 3.65-3.95 0-.88-.31-1.59-.82-2.15.08-.2.36-1.02-.08-2.12 0 0-.67-.22-2.2.82-.64-.18-1.32-.27-2-.27-.68 0-1.36.09-2 .27-1.53-1.03-2.2-.82-2.2-.82-.44 1.1-.16 1.92-.08 2.12-.51.56-.82 1.28-.82 2.15 0 3.06 1.86 3.75 3.64 3.95-.23.2-.44.55-.51 1.07-.46.21-1.61.55-2.33-.66-.15-.24-.6-.83-1.23-.82-.67.01-.27.38.01.53.34.19.73.9.82 1.13.16.45.68 1.31 2.69.94 0 .67.01 1.3.01 1.49 0 .21-.15.45-.55.38A7.995 7.995 0 0 1 0 8c0-4.42 3.58-8 8-8Z"
    />
  </Icon>
);

const ExternalIcon = () => (
  <Icon>
    <path d="M5 2H2v8h8V7M7 2h3v3M10 2 5.5 6.5" />
  </Icon>
);

const ImageIcon = () => (
  <Icon>
    <rect x="1.5" y="2" width="9" height="8" rx="1" />
    <circle cx="4.2" cy="4.7" r="0.9" />
    <path d="m1.5 9 3-3 2 2 1.5-1.5 2.5 2.5" />
  </Icon>
);

const PlusIcon = () => (
  <Icon>
    <path d="M6 2v8M2 6h8" />
  </Icon>
);

const TalkIcon = () => (
  <Icon>
    <path d="M1.5 2.5h9v5.5H6l-2.5 2v-2h-2z" />
  </Icon>
);

const QueueIcon = () => (
  <Icon>
    <path d="M2 3h8M2 6h8M2 9h5" />
  </Icon>
);

const ListIcon = () => (
  <Icon>
    <path d="M2 3h8M2 6h8M2 9h8" />
  </Icon>
);

const GridIcon = () => (
  <Icon>
    <rect x="1.5" y="1.5" width="3.5" height="3.5" rx="0.5" />
    <rect x="7" y="1.5" width="3.5" height="3.5" rx="0.5" />
    <rect x="1.5" y="7" width="3.5" height="3.5" rx="0.5" />
    <rect x="7" y="7" width="3.5" height="3.5" rx="0.5" />
  </Icon>
);

const ArchiveIcon = () => (
  <Icon>
    <rect x="1" y="1.5" width="10" height="3" rx="0.5" />
    <path d="M2 4.5v6h8v-6M4.5 7h3" />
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

// A slot of the pool (`agent-<n>`, as git.rs's `is_slot`) by the branch it holds, or "free" when detached; any other
// working tree by its folder's name.
const treeLabel = (w: Repo["worktrees"][number]) => (/^agent-\d+$/.test(baseName(w.path)) ? (w.branch ?? "free") : baseName(w.path));

type Repo = { worktrees: { path: string; branch: string | null }[]; branches: { name: string }[] };

// The agents working in a linked working tree (never the repository's own folder `cwd`) that has
// `branch` checked out: the folder their transcript last named is that tree or inside it.
// shortcut: a slot of the pool can be retaken while an agent that named it for an earlier branch still works (a
// conversation that moved to another slot), and that agent then counts toward the new branch; compare the time it named
// the slot with the time the slot was taken if that shows up.
const agentsOn = (agents: Agent[], cwd: string, worktrees: Repo["worktrees"], branch: string) =>
  agents.filter(
    (a) => a.working && !a.closed && worktrees.some((w) => w.path !== cwd && w.branch === branch && (a.worktree === w.path || a.worktree?.startsWith(w.path + "/"))),
  );

// Queue workers are their own Claude sessions, never in a session's agents: those whose item is on `branch`, whatever slot
// of the pool holds it. "checks" too: once its pull request opens, the worker is kept on it while the checks run, as the
// Agents list shows.
const workersOn = (workers: QueueItem[], branch: string) => workers.filter((i) => ["working", "checks"].includes(i.state) && i.branch === branch);

// One row for each agent and queue worker working on a pull request's branch: who (`agent` names an agent,
// `item` is a queue worker's item id) and `text`, what it is doing.
type Work = { name: string; text: string; agent?: string; item?: number };
const workOn = (agents: Agent[], workers: QueueItem[], cwd: string, worktrees: Repo["worktrees"], branch: string): Work[] => [
  ...agentsOn(agents, cwd, worktrees, branch).map((a) => ({ name: a.name, text: a.intent ?? "", agent: a.name })),
  ...workersOn(workers, branch).map((i) => ({ name: itemTitle(i), text: i.step ?? "", item: i.id })),
];

// Each repository's working trees as the open session panel last polled them, so the pull request
// page can call workOn without polling git a second time.
let worktreesOf: Record<string, Repo["worktrees"]> = {};
const worktreesListeners = new Set<() => void>();
function setWorktrees(cwd: string, worktrees: Repo["worktrees"]) {
  if (JSON.stringify(worktreesOf[cwd]) === JSON.stringify(worktrees)) return;
  worktreesOf = { ...worktreesOf, [cwd]: worktrees };
  worktreesListeners.forEach((l) => l());
}
function subscribeWorktrees(l: () => void) {
  worktreesListeners.add(l);
  return () => worktreesListeners.delete(l);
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

// The state of a pull request's CI checks, in the agent marks' column; a blank of the same width
// when it has none but another pull request in the list has a mark, so the titles line up.
// Pull requests shown before the "N more…" button.
const PR_ROWS = 5;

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
  setCollapsed(collapsed.includes(name) ? collapsed.filter((n) => n !== name) : [...collapsed, name]);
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

// Folder and pull request number -> the head commit whose failed checks were last queued for fixing, so the 5 s
// poll adds one item per push. Entries go once their pull request leaves the list.
const CHECKS_TOLD_KEY = "checksTold";
const checksTold: Record<string, string> = (() => {
  try {
    const v = JSON.parse(localStorage.getItem(CHECKS_TOLD_KEY) ?? "{}");
    return v && typeof v === "object" && !Array.isArray(v) ? v : {};
  } catch {
    return {};
  }
})();

// Called by both the Merge button and the pull request list for a merge in folder `cwd`: an item at the front of
// its project's queue does the rest of the clean-up and the release (queue.rs `add_finishing`), once per pull
// request. `note` is what Harness's clean-up left undone, empty if nothing.
const queueMergeNotice = (cwd: string, number: number, title: string, branch: string, note: string) =>
  void invoke("add_finishing_item", { cwd, kind: "merged", number, title, branch, note }).catch(() => {});

// The open pull requests a merge's clean-up found in conflict with their base branch (git.rs `update_open`); the others
// it updated itself.
type Conflict = { number: number; title: string; headRefName: string; baseRefName: string };

// An item at the front of the queue for each conflicting pull request, to merge the base branch in and resolve it.
const queueConflicts = (cwd: string, conflicts: Conflict[] | undefined) => {
  for (const c of conflicts ?? [])
    void invoke("add_finishing_item", { cwd, kind: "conflict", number: c.number, title: c.title, branch: c.headRefName, note: c.baseRefName }).catch(() => {});
};

// The idle sessions and agents of the last sessions poll, by pane, so every send button can warn without new props.
let coldPanes = new Map<string, Cold>();
function noteCold(sessions: Session[]) {
  coldPanes = new Map(
    sessions.flatMap((s) => [s, ...s.agents].flatMap((a) => {
      const pane = "tmuxPane" in a ? a.tmuxPane : a.pane;
      return pane && a.cold ? [[pane, a.cold] as const] : [];
    })),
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
// Cancel comes first, so Enter on opening does not send.
function ColdDialog() {
  const [, render] = useState(0);
  useEffect(() => {
    const l = () => render((n) => n + 1);
    coldListeners.add(l);
    return () => void coldListeners.delete(l);
  }, []);
  const ask = coldAsk;
  return ask && <ColdWarning key={ask.id} cold={ask.cold} answer={ask.answer} />;
}
function ColdWarning({ cold, answer }: { cold: Cold; answer: (send: boolean) => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const send = useRef(false);
  useEffect(() => dialog.current?.showModal(), []);
  return (
    <dialog ref={dialog} className="connect" aria-labelledby="cold-title" aria-describedby="cold-text" onClose={() => answer(send.current)}>
      <h2 id="cold-title">Send to an idle session?</h2>
      <p id="cold-text">
        {coldNote(cold)} Claude keeps a session's context ready for one hour; after that the whole context is sent and
        paid for again.
      </p>
      <p>Send anyway, or cancel and keep your text.</p>
      <div className="settings-row settings-actions">
        <button type="button" className="close" onClick={() => dialog.current?.close()}>
          Cancel
        </button>
        <button type="button" className="close" data-primary onClick={() => ((send.current = true), dialog.current?.close())}>
          Send anyway
        </button>
      </div>
    </dialog>
  );
}

// A secret an agent asked for with `harness secret request` (src-tauri/src/secrets.rs). The value goes to the Mac and
// into a file only; it is never shown, and the field is cleared once it is sent.
type SecretRequest = { id: string; name: string; reason: string };
function SecretDialog() {
  const [requests, setRequests] = useState<SecretRequest[]>([]);
  const [saved, setSaved] = useState(false);
  useEffect(() => {
    const load = () => poll<SecretRequest[]>("secret_requests").then(setRequests, () => {});
    load();
    const timer = setInterval(load, 2000);
    return () => clearInterval(timer);
  }, []);
  const first = requests[0];
  if (saved) return <SecretSaved onClose={() => setSaved(false)} />;
  return first ? (
    <SecretPaste
      key={first.id}
      request={first}
      onDone={(sent) => {
        setRequests((r) => r.filter((x) => x.id !== first.id));
        if (sent && isRemote) setSaved(true);
      }}
    />
  ) : null;
}
function SecretPaste({ request, onDone }: { request: SecretRequest; onDone: (sent: boolean) => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const value = useRef<HTMLInputElement>(null);
  const sent = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => dialog.current?.showModal(), []);
  async function save(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await invoke("save_secret", { id: request.id, value: value.current?.value ?? "" });
      sent.current = true;
      dialog.current?.close();
    } catch (err) {
      setError(String(err));
    }
    if (value.current) value.current.value = "";
    setBusy(false);
  }
  return (
    <dialog
      ref={dialog}
      className="connect"
      aria-labelledby="secret-title"
      onClose={() => {
        if (!sent.current) invoke("cancel_secret", { id: request.id }).catch(() => {});
        onDone(sent.current);
      }}
    >
      <h2 id="secret-title">An agent needs a secret: {request.name}</h2>
      <p>{request.reason}</p>
      <p className="muted">
        Harness saves it to a file on the Mac that only your user can read, gives the agent only the file's path, and
        deletes the file within 10 minutes. It never appears in the chat.
      </p>
      <form className="settings-row accounts-form" onSubmit={save}>
        <input ref={value} type="password" aria-label="Secret" placeholder="Paste the secret" autoComplete="off" spellCheck={false} autoFocus />
        <button className="close" type="submit" disabled={busy} data-primary>
          Save
        </button>
        <button type="button" className="close" disabled={busy} onClick={() => dialog.current?.close()}>
          Cancel
        </button>
      </form>
      {error && <p className="error">{error}</p>}
    </dialog>
  );
}
function SecretSaved({ onClose }: { onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => dialog.current?.showModal(), []);
  return (
    <dialog ref={dialog} className="connect" aria-labelledby="secret-saved-title" onClose={onClose}>
      <h2 id="secret-saved-title">Secret sent to the Mac</h2>
      <p>Now clear it from this phone's clipboard: copy some other text, so the secret is not pasted somewhere by mistake.</p>
      <div className="settings-row settings-actions">
        <button type="button" className="close" data-primary onClick={() => dialog.current?.close()}>
          OK
        </button>
      </div>
    </dialog>
  );
}


// Checks passed (or the repository has none), not a draft, no conflict with the default branch, and no agent or queue worker working on it.
// Running checks, failed checks, a conflict, a draft or an agent on it end it: there is nothing to act on.
const readyToMerge = (p: PullRequest, agents: Agent[], workers: QueueItem[], cwd: string, worktrees: Repo["worktrees"]) =>
  !(p.checks.state === "failed" || p.checks.state === "pending" || p.isDraft || p.mergeable === "CONFLICTING" || workOn(agents, workers, cwd, worktrees, p.headRefName).length > 0);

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

// Slides open under the selected row: its session's agents, the project's folders (for the project row),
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
  showClosed,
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
  showClosed: boolean;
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
                    queueMergeNotice(cwd, old.number, old.title, old.headRefName, r.note);
                    queueConflicts(cwd, r.conflicts);
                  },
                  (e) => !stopped && setError(cwd, String(e)),
                );
              }
              // Failed checks on a pull request I opened: an item at the front of the queue fixes them, unless a queue
              // worker already has the pull request (queue.rs `add_finishing`).
              // shortcut: only while a panel for the folder is fetching, like the merge clean-up above.
              const key = (n: number) => `${cwd}\n${n}`;
              for (const k of Object.keys(checksTold)) if (k.startsWith(`${cwd}\n`) && !r.some((p) => key(p.number) === k)) delete checksTold[k];
              for (const p of r) {
                if (!p.mine || p.checks.state !== "failed" || !p.headRefOid || checksTold[key(p.number)] === p.headRefOid) continue;
                checksTold[key(p.number)] = p.headRefOid;
                void invoke("add_finishing_item", { cwd, kind: "checks", number: p.number, title: p.title, branch: p.headRefName, note: p.checks.failing.join(", ") }).catch(() => {});
              }
              try {
                localStorage.setItem(CHECKS_TOLD_KEY, JSON.stringify(checksTold));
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
  const allAgents = session?.agents ?? [];
  const agents = showClosed ? allAgents : allAgents.filter((a) => !a.closed);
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
  const agentsOnPr = (p: FolderPr) => {
    const r = repoList.find((r) => r.cwd === p.cwd);
    return r ? workOn(allAgents, workers, r.cwd, r.worktrees, p.headRefName) : [];
  };
  const agentOn = (p: FolderPr) => agentsOnPr(p).length > 0;
  const ready = (p: FolderPr) => relevant(p) && readyToMerge(p, allAgents, workers, p.cwd, repoList.find((r) => r.cwd === p.cwd)?.worktrees ?? []);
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
  const worktreeCount = repoList.reduce((n, r) => n + r.worktrees.length, 0);
  const treeRows = repoList.flatMap((r) =>
    r.worktrees.flatMap((w) => [
      <li key={w.path} className="item tree" title={w.path}>
        {expandLabel(w.path, `${pre(r.cwd)}${treeLabel(w)}`)}
      </li>,
      fileTree(w.path),
    ]),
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
                        <span className="spinner" role="img" aria-label={spinnerLabel(p)} title={spinnerLabel(p)} />
                      ) : (
                        <ChecksMark checks={p.checks} conflict={p.mergeable === "CONFLICTING"} gap={markGap} locked={p.mergeStateStatus === "BLOCKED"} />
                      )}
                      <span className="label">{`${pre(p.cwd)}#${p.number} ${p.title}`}</span>
                      {(() => {
                        const verdict = verdicts.find((v) => v.yes && v.folder === p.cwd && v.number === p.number && v.head === p.headRefOid);
                        return verdict && <RobotHead title={`Merges by itself: ${verdict.reason}`} />;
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
          count={agents.length + workers.length}
          alert={agents.some((a) => a.asking && !a.closed)}
        >
          <ul>
            {/* Queue workers, from Harness's own record of each item's pane and transcript. */}
            {workers.map((w) => (
              <li key={`worker-${w.id}`} className="agent-row">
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
                  dot={unread.has(unreadKey.worker(w.id)) && <Dot kind="unread" />}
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
            ))}
            {agents.map((a, i) => (
              <li key={i} className="agent-row">
                <AgentLine
                  {...a}
                  kind={a.name.startsWith("research-") ? <ConversationIcon /> : <AgentIcon label="Worker" />}
                  dot={<>{a.asking && !a.closed && <Dot kind="asking" />}{unread.has(unreadKey.agent(rowKey, a.name)) && <Dot kind="unread" />}</>}
                  selected={view?.session === rowKey && view.agent === a.name}
                  onSelect={() => {
                    onView({ session: rowKey, agent: a.name });
                    focusMessageBox();
                  }}
                />
                {/* Only an agent in its own pane can be ended; closing the pane sends it nothing, so it spends no tokens. */}
                {a.pane && !a.closed && (
                  <button
                    className="remove"
                    aria-label={`End ${a.name}`}
                    title="End this agent"
                    onClick={() => invoke("end_agent", { pane: a.pane }).catch((e) => console.error("Ending an agent:", e))}
                  >
                    <TrashIcon />
                  </button>
                )}
              </li>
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
          <ul>{treeRows}</ul>
        </Group>
      </div>
    </div>
  );
}

// Resolves to null on success, or the error message to show.
type Submit = (name: string) => Promise<string | null>;

// Ref callback that focuses its element the next time it mounts after arm(),
// so focus lands somewhere sensible when an inline field or menu closes.
// A drag handle on the edge between two panes; side says which side of the handle the resized pane is on.
// The pane's width is the pointer's distance from the window edge on that side. done runs when a drag or key press ends.
function ResizeHandle({ label, side, value, min, max, set, done }: {
  label: string;
  side: "left" | "right";
  value: number;
  min: number;
  max: number;
  set: (width: number) => void;
  done?: () => void;
}) {
  const clamp = (w: number) => Math.min(max, Math.max(min, Math.round(w)));
  return (
    <div
      className={`resize-handle ${side}`}
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuenow={value}
      aria-valuemin={min}
      aria-valuemax={max}
      tabIndex={0}
      onPointerDown={(e) => {
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        document.body.classList.add("resizing");
      }}
      onPointerMove={(e) =>
        e.currentTarget.hasPointerCapture(e.pointerId) && set(clamp(side === "left" ? e.clientX : innerWidth - e.clientX))
      }
      onLostPointerCapture={() => (document.body.classList.remove("resizing"), done?.())}
      onKeyDown={(e) => {
        const step = { ArrowRight: 10, ArrowLeft: -10 }[e.key];
        if (!step) return;
        e.preventDefault();
        set(clamp(value + (side === "left" ? step : -step)));
        done?.();
      }}
    />
  );
}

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

// An agent type queue workers and conversations run as (see personas.rs). tools: comma-separated, empty for all.
type Persona = { name: string; description: string; model: string; tools: string; body: string };
// The user's personas as saved. newer: defaults that changed in an update after the user edited their copy,
// by name, kept until the user chooses.
type PersonaStore = { personas: Persona[]; newer: Record<string, Persona> };

const MODELS = ["fable", "opus", "sonnet", "haiku"];
const SIZES = ["paper cut", "small", "large", "x-large"];
// The modes `claude --permission-mode` accepts (main.rs PERMISSION_MODES).
const PERMISSION_MODES = ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"];
const isMac = navigator.platform.startsWith("Mac");
const SETTINGS_SHORTCUT = isMac ? "⌘," : "Ctrl+,";

// Ranges for every case-insensitive match of `query` in the page's visible text, skipping the find bar itself.
// shortcut: text inside xterm terminals is drawn on a canvas and is not found; covering it needs @xterm/addon-search,
// a new dependency, once terminal text needs finding.
function findRanges(query: string, bar: HTMLElement): Range[] {
  const q = query.toLowerCase();
  const ranges: Range[] = [];
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => {
      const el = n.parentElement;
      if (!el || bar.contains(el) || el.closest("script, style, .xterm-helpers, .xterm-accessibility")) return NodeFilter.FILTER_REJECT;
      return el.checkVisibility() ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
    },
  });
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    const text = n.textContent!.toLowerCase();
    for (let i = text.indexOf(q); i >= 0; i = text.indexOf(q, i + q.length)) {
      const r = new Range();
      r.setStart(n, i);
      r.setEnd(n, i + q.length);
      ranges.push(r);
    }
  }
  return ranges;
}

// Cmd/Ctrl+F: highlights matching on-screen text in yellow with the CSS Custom Highlight API, which leaves the DOM alone.
// `focus` changes each time the shortcut is pressed, to focus the input again.
function FindBar({ focus, onClose }: { focus: number; onClose: () => void }) {
  const barRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [ranges, setRanges] = useState<Range[]>([]);
  const [current, setCurrent] = useState(-1);
  const highlight = useRef<Highlight | null>(null);
  // Empty the Highlight before removing it, so the yellow goes even if WebKit misses the removal alone.
  const clearMarks = () => {
    highlight.current?.clear();
    highlight.current = null;
    CSS.highlights.delete("find");
  };
  useEffect(() => {
    inputRef.current?.focus();
    inputRef.current?.select();
  }, [focus]);
  useEffect(() => {
    if (!query) {
      clearMarks();
      setRanges([]);
      return;
    }
    let stopped = false;
    const run = () => {
      if (stopped) return;
      clearMarks();
      const found = findRanges(query, barRef.current!);
      highlight.current = new Highlight(...found);
      CSS.highlights.set("find", highlight.current);
      setRanges(found);
    };
    run();
    // New transcript text arrives while the bar is open; find again once it settles.
    let timer = 0;
    const observer = new MutationObserver((records) => {
      // The bar's own count changing is not new text.
      if (records.every((r) => barRef.current?.contains(r.target))) return;
      clearTimeout(timer);
      timer = window.setTimeout(run, 150);
    });
    observer.observe(document.body, { childList: true, subtree: true, characterData: true });
    return () => {
      stopped = true;
      observer.disconnect();
      clearTimeout(timer);
    };
  }, [query]);
  useEffect(() => clearMarks, []);
  const step = (by: number) => {
    if (!ranges.length) return;
    const i = (current + by + ranges.length) % ranges.length;
    setCurrent(i);
    ranges[i].startContainer.parentElement?.scrollIntoView({ block: "center" });
  };
  return (
    <div ref={barRef} className="find-bar" role="search">
      <input
        ref={inputRef}
        aria-label="Find on screen"
        placeholder="Find on screen"
        value={query}
        onChange={(e) => (setQuery(e.target.value), setCurrent(-1))}
        onKeyDown={(e) => {
          if (e.key === "Escape") onClose();
          else if (e.key === "Enter") step(e.shiftKey ? -1 : 1);
        }}
      />
      <span className="muted" aria-live="polite">
        {query && (current >= 0 ? `${current + 1} of ${ranges.length}` : `${ranges.length} ${ranges.length === 1 ? "match" : "matches"}`)}
      </span>
      <button aria-label="Close find" onClick={onClose}>✕</button>
    </div>
  );
}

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
const BREAK_ANSWERS_KEY = "breakAnswers"; // { took, skipped }: how the dialog was answered; Esc counts as neither
const BREAK_GAP = 5;
const BREAK_AFTER = 120;
const handsOn = (() => {
  const minute = () => Math.floor(Date.now() / 60_000);
  let minutes: number[] = JSON.parse(localStorage.getItem(HANDS_ON_KEY) || "[]");
  let breakTaken = Number(localStorage.getItem(BREAK_KEY)) || 0;
  let answers: { took: number; skipped: number } = { took: 0, skipped: 0, ...JSON.parse(localStorage.getItem(BREAK_ANSWERS_KEY) || "{}") };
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
    answers: () => answers,
    answer(took: boolean) {
      const key = took ? "took" : "skipped";
      answers = { ...answers, [key]: answers[key] + 1 };
      localStorage.setItem(BREAK_ANSWERS_KEY, JSON.stringify(answers));
      listeners.forEach((l) => l());
    },
  };
})();

// Under the Claude usage rows on the Mac: how many minutes of the last 10 hours had input in this window.
// shortcut: the figure updates only when a new minute of input arrives, so it can stay high while the Mac sits idle.
function HandsOnTime() {
  const minutes = useSyncExternalStore(handsOn.subscribe, handsOn.get);
  const n = minutes.filter((m) => m > Date.now() / 60_000 - 600).length;
  const answers = handsOn.answers();
  const answered = answers.took + answers.skipped;
  const text = n >= 60 ? `${Math.floor(n / 60)} h ${n % 60} min` : `${n} min`;
  // One bar per clock hour, the current one last. shortcut: the store keeps 600 minutes, so the oldest bar can be short.
  const thisHour = Math.floor(Date.now() / 3_600_000);
  const hours = Array.from({ length: 10 }, (_, i) => thisHour - 9 + i).map((h) => ({
    h,
    count: minutes.filter((m) => Math.floor(m / 60) === h).length,
  }));
  return (
    <div className="muted account-usage" title="Minutes in the last 10 hours with any mouse or keyboard input in Harness">
      Hands-on time, last 10 hours: {text}
      <div className="hands-on-bars" role="img" aria-label="Share of each of the last 10 hours with input in Harness">
        {hours.map(({ h, count }) => (
          <div
            key={h}
            title={`${new Date(h * 3_600_000).toLocaleTimeString([], { hour: "numeric" })}: ${Math.round((count / 60) * 100)}% (${count} min)`}
          >
            <span style={{ height: `${(count / 60) * 100}%` }} />
          </div>
        ))}
      </div>
      {answered > 0 && (
        <div>
          Break reminders: took {answers.took} of {answered}
        </div>
      )}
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

const QUALITY_HELP =
  "Production adds three rules for new work: run the code clean-up skill (deklonk) on it, keep pull request descriptions short and factual, and attach before and after screenshots of screen changes.";

// Prototype, the drawn switch, Production; the word for the state that is not chosen is muted.
function QualityLabel({ production }: { production: boolean }) {
  return (
    <>
      <span className={production ? "off" : undefined}>Prototype</span>
      <span className="switch" aria-hidden="true" />
      <span className={production ? undefined : "off"}>Production</span>
    </>
  );
}

// onTalk and onAct: open the New research and New action dialogs.
type AskProps = { onTalk: () => void; onAct: () => void; production: boolean; onToggleProduction: () => void };

// The selected project's name, its Research and Action buttons and the Production switch, over every view of the
// project (the phone layout hides all three for AskMenu).
function AskControls({ name, onTalk, onAct, production, onToggleProduction }: AskProps & { name: string }) {
  return (
    <div className="ask-bar" role="group" aria-label="Research or action">
      <strong className="ask-project">{name}</strong>
      <button className="ask-open" title={TALK_HINT} onClick={onTalk}>
        Research
      </button>
      <button className="ask-open" title={ACT_HINT} onClick={onAct}>
        Action
      </button>
      <div className="quality-row">
        <button role="switch" className="quality-switch" aria-checked={production} aria-label="Production quality" aria-describedby="quality-help-bar" onClick={onToggleProduction}>
          <QualityLabel production={production} />
        </button>
        <button className="help" aria-label="What does this switch do?" aria-describedby="quality-help-bar">
          ?
        </button>
        <span id="quality-help-bar" role="tooltip" className="tip">
          {QUALITY_HELP}
        </span>
      </div>
    </div>
  );
}

// The phone layout's Production switch: a "⋯" button at the right of the top bar. The menu is portalled to the body, as the sticky top bar's stacking context sits under the terminal's layers.
function AskMenu({ production, onToggleProduction }: Pick<AskProps, "production" | "onToggleProduction">) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!open) return;
    const r = trigger.current!.getBoundingClientRect();
    menu.current!.style.top = `${r.bottom}px`;
    menu.current!.style.right = `${window.innerWidth - r.right}px`;
    menu.current!.querySelector("button")?.focus();
  }, [open]);
  const close = () => {
    setOpen(false);
    trigger.current?.focus();
  };
  return (
    <>
      <button
        ref={trigger}
        className="ask-menu-button"
        aria-label="More"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen(true)}
      >
        ⋯
      </button>
      {open &&
        createPortal(
          <>
            <div className="menu-backdrop" onClick={close} />
            <div ref={menu} role="menu" aria-label="More" className="menu" onKeyDown={(e) => e.key === "Escape" && close()}>
              {/* Stays open on a flip, so the new state shows. */}
              <button role="menuitemcheckbox" className="quality-switch" aria-checked={production} aria-label="Production quality" aria-describedby="quality-help-menu" onClick={onToggleProduction}>
                <QualityLabel production={production} />
              </button>
              <p id="quality-help-menu" role="none" className="quality-note muted">
                {QUALITY_HELP}
              </p>
            </div>
          </>,
          document.body,
        )}
    </>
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

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
const waitingLabel = ({ questions, prs }: { questions: number; prs: number }) =>
  `${plural(questions + prs, "thing", "things")} waiting for you: ${[
    questions && plural(questions, "question", "questions"),
    prs && plural(prs, "pull request ready to merge", "pull requests ready to merge"),
  ]
    .filter(Boolean)
    .join(", ")}`;

const unreadLabel = (n: number) => `${plural(n, "thing", "things")} you have not opened`;
const queueLabel = (n: number) => `${n} ${n === 1 ? "item is" : "items are"} in the queue`;

// An item of a project's queue (queue.rs): the user's text and images, and the brief its triager wrote.
type QueueItem = {
  id: number;
  project_id: string;
  // "hold": the user is writing what to change; "failed": the triager stopped, `error` says why;
  // "working": a worker (its own Claude Code in tmux pane `worker_pane`) is doing the brief;
  // "work_failed": its worker failed to start or stopped without a report too often, `error` says why;
  // "stopped": the user ended its worker; "checks": its pull request is open and its worker is kept while the checks run;
  // "talking": a conversation from the Research or Action button, never in the queue;
  // "proposed": a conversation proposed it, and nothing happens until the user adds or discards it.
  state: "triaging" | "queued" | "hold" | "failed" | "working" | "checks" | "work_failed" | "stopped" | "talking" | "proposed";
  text: string;
  images: string[];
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

// How far a queue item has come, for its blue dot: 1 once it is briefed, 2 once its pull request is open.
const itemRank = (i: QueueItem) => (i.state === "checks" ? 2 : ["queued", "working", "work_failed", "stopped"].includes(i.state) ? 1 : 0);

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

// The 🤖 for Fable's work: an item a Fable conversation added, or a pull request the judge lets merge by itself.
function RobotHead({ title }: { title: string }) {
  return (
    <span className="robot-head" title={title} aria-label={title} role="img">
      🤖
    </span>
  );
}

const CATEGORY_LABEL = { bug: "Bug", feature: "Feature", chore: "Chore" };

// A working queue item as the Agents panel lists it: `label` names its project.
type Worker = QueueItem & { label: string };

const QUEUE_LABEL: Record<QueueItem["state"], string> = {
  triaging: "Triaging",
  queued: "Queued",
  hold: "Changing",
  failed: "Triage failed",
  working: "Working",
  checks: "Checks running",
  work_failed: "Work failed",
  stopped: "Stopped",
  talking: "Research",
  proposed: "Proposed",
};

// An item's state as shown: an Action conversation (persona "actor") says Action, not Research.
const stateLabel = (i: QueueItem) => (i.state === "talking" && i.persona === "actor" ? "Action" : QUEUE_LABEL[i.state]);

// What a row and the brief's heading call an item: the triager's description, else the start of the user's text.
// An item whose worker runs: working, or kept while its pull request's checks run.
const hasWorker = (i: QueueItem) => i.state === "working" || i.state === "checks";

const itemTitle = (i: QueueItem) => i.description || i.text.split("\n")[0] || "Images only";

type QueueCall = (cmd: string, args: Record<string, unknown>) => Promise<boolean>;

const TALK_HINT = "A conversation with its own Claude, outside the queue, that reads and searches but changes no files. It is listed under Agents until you end it.";
const ACT_HINT = "A conversation with its own Claude, outside the queue, that may edit files, run commands, commit and open pull requests. It is listed under Agents until you end it.";

// Adds an item at the bottom of a project's queue, where a triager then writes its brief; with talk, starts a
// research conversation instead, and with act an action one.
function NewItemDialog({ project, name, talk, act, error, onAdd, onClose }: { project: string; name: string; talk?: boolean; act?: boolean; error: string | null; onAdd: (text: string, images: string[], model?: string) => Promise<boolean>; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const box = useRef<HTMLTextAreaElement>(null);
  talk ||= act;
  const [text, setText] = useDraft(project, act ? "act" : talk ? "talk" : "item");
  const [sending, setSending] = useState(false);
  // The first model is the one a conversation starts on when none is sent.
  const [model, setModel] = useState(MODELS[0]);
  const pictures = useImages(box);
  const canAdd = (!!text.trim() || pictures.ready) && !pictures.uploading && !sending;
  useEffect(() => dialog.current?.showModal(), []);

  async function add() {
    if (!canAdd) return;
    setSending(true);
    if (await onAdd(text.trim(), pictures.images.flatMap((i) => (i.path ? [i.path] : [])), talk && model !== MODELS[0] ? model : undefined)) (setText(""), dialog.current?.close());
    else setSending(false);
  }

  return (
    <dialog
      ref={dialog}
      className="connect settings request ask"
      aria-labelledby="new-item-title"
      onClose={onClose}
    >
      <h2 id="new-item-title">{act ? "New action" : talk ? "New research" : "New item"}</h2>
      <p className="muted">{talk ? `${act ? ACT_HINT : TALK_HINT} It works in ${name}.` : `Added to the bottom of the queue of ${name}. Harness then reads a little of the code and writes a brief for it.`}</p>
      <ImageField state={pictures} disabled={sending} />
      <textarea
        ref={box}
        aria-labelledby="new-item-title"
        placeholder={act ? "What should be done?" : talk ? "What do you want to talk through?" : "What should be done?"}
        value={text}
        readOnly={sending}
        autoFocus
        spellCheck
        onChange={(e) => setText(e.target.value)}
        onPaste={pictures.onPaste}
      />
      <div className="add-image-row">
        <AddImageButton state={pictures} disabled={sending} />
        {talk && (
          <select aria-label="Model" value={model} disabled={sending} onChange={(e) => setModel(e.target.value)}>
            {MODELS.map((m) => (
              <option key={m}>{m}</option>
            ))}
          </select>
        )}
      </div>
      {error && !sending && (
        <p className="error" role="alert">
          Not added: {error} Your text is kept.
        </p>
      )}
      <div className="settings-row settings-actions">
        <button className="close" onClick={() => dialog.current?.close()}>
          Cancel
        </button>
        <button className="close" disabled={!canAdd} data-primary onClick={add}>
          {sending ? (talk ? "Starting…" : "Adding…") : pictures.uploading ? "Uploading…" : talk ? "Start" : "Add"}
        </button>
      </div>
    </dialog>
  );
}

// Confirms deleting a queue item. Cancel comes first, so Enter on opening does not delete.
function DeleteItemDialog({ item, error, onDelete, onClose }: { item: QueueItem; error: string | null; onDelete: () => Promise<boolean>; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [deleting, setDeleting] = useState(false);
  useEffect(() => dialog.current?.showModal(), []);
  return (
    <dialog ref={dialog} className="connect" aria-labelledby="delete-item-title" onClose={onClose} onCancel={(e) => deleting && e.preventDefault()}>
      <h2 id="delete-item-title">Delete “{itemTitle(item)}”?</h2>
      <p>This removes the item and its brief from the queue and cannot be undone.</p>
      {error && !deleting && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        <button type="button" className="close" disabled={deleting} onClick={() => dialog.current?.close()}>
          Cancel
        </button>
        <button
          type="button"
          className="close"
          disabled={deleting}
          data-primary
          onClick={async () => {
            setDeleting(true);
            if (await onDelete()) dialog.current?.close();
            else setDeleting(false);
          }}
        >
          {deleting ? "Deleting…" : "Delete item"}
        </button>
      </div>
    </dialog>
  );
}

// An item's model, persona and size, each a menu that changes it in place, and `children` after them.
function ItemBadges({ item, personas, call, children }: { item: QueueItem; personas: Persona[] | null; call: QueueCall; children?: ReactNode }) {
  const set = (field: string, value: string) => call("set_queue_item", { id: item.id, field, value });
  return (
    <span className="queue-badges">
      <select className="queue-badge model" aria-label="Model" title={item.model_reason ?? "Model"} value={item.model ?? ""} onChange={(e) => set("model", e.target.value)}>
        {!item.model && <option value="">No model</option>}
        {MODELS.map((m) => (
          <option key={m} value={m}>
            {m}
          </option>
        ))}
      </select>
      <select className="queue-badge" aria-label="Persona" value={item.persona ?? ""} onChange={(e) => set("persona", e.target.value)}>
        <option value="">No persona</option>
        {(personas ?? []).map((p) => (
          <option key={p.name} value={p.name}>
            {p.name}
          </option>
        ))}
        {item.persona && !personas?.some((p) => p.name === item.persona) && <option value={item.persona}>{item.persona}</option>}
      </select>
      {item.size && (
        <select className="queue-badge" aria-label="Size" value={item.size} onChange={(e) => set("size", e.target.value)}>
          {SIZES.map((s) => (
            <option key={s} value={s}>
              {s}
            </option>
          ))}
        </select>
      )}
      {children}
    </span>
  );
}

// A checks item's pull request: opens in Harness when the folder is on this Mac, else in the browser.
function QueuePrLink({ item, onPr }: { item: QueueItem; onPr: (number: number, cwd: string) => void }) {
  return (
    <a
      className="queue-pr"
      href={item.pr_url ?? undefined}
      onClick={(e) => {
        e.preventDefault();
        if (item.pr_folder && !isRemote) onPr(item.pr_number!, item.pr_folder);
        else if (item.pr_url) invoke("open_url", { url: item.pr_url }).catch(() => {});
      }}
    >
      Pull request #{item.pr_number}
    </a>
  );
}

// The project's queue, at the right of the window, or a panel from the right on the phone. Queued, triaging and failed items move by
// dragging within Next, or on the phone by Move to top and Move to bottom. Dragging
// one to Working starts it as soon as a place is free. A selected (clicked) queued item does not start until a click
// elsewhere lets it go.
function QueueColumn({
  project,
  name,
  items,
  error,
  personas,
  phone,
  width,
  open,
  ahead,
  paused,
  limit,
  call,
  added,
  onOpen,
  onDelete,
  onPr,
  unread,
  target,
  onTargetShown,
  onNewItem,
}: {
  // An archived item a link was clicked to: the column switches to the archive and opens it there.
  target: ArchiveTarget | null;
  onTargetShown: () => void;
  // Keys (`unreadKey`) of the items the user has not opened, for the blue dots.
  unread: Set<string>;
  // The id of the project whose queue this is.
  project: string;
  name: string;
  items: QueueItem[];
  error: string | null;
  personas: Persona[] | null;
  phone: boolean;
  open: number | null;
  ahead: [string, number] | null;
  paused: boolean;
  // How many items may be worked on at a time, and the "Agents at once" setting that bounds it.
  limit: [number, number] | null;
  call: QueueCall;
  // Bumped once per item the user adds: the list scrolls to the bottom when the new item arrives.
  added: number;
  onOpen: (id: number, brief?: boolean) => void;
  onDelete: (item: QueueItem) => void;
  onPr: (number: number, cwd: string) => void;
  onNewItem: () => void;
  // The dragged desktop width, or null where the queue is an overlay.
  width: number | null;
}) {
  // The item being dragged and where it would land: before the row `before`, or at the bottom of section `to`.
  const [drag, setDrag] = useState<{ id: number; before: number | null; to: string } | null>(null);
  const dragStart = useRef<{ id: number; x: number; y: number } | null>(null);
  // The grid of tiles, remembered per device; the phone starts on the grid, other devices on the list.
  const [gridOn, setGridOn] = useState(() => (localStorage.getItem("queueView") ?? (phone ? "grid" : "list")) === "grid");
  useEffect(() => localStorage.setItem("queueView", gridOn ? "grid" : "list"), [gridOn]);
  const [archive, setArchive] = useState(false);
  useEffect(() => void (target && setArchive(true)), [target]);
  // A narrow queue shows the grid without saving it, so the saved view returns when it is widened.
  const fit = width !== null && width < QUEUE_BREAKS.grid;
  const grid = (gridOn || fit) && !archive;
  const verdicts = useVerdicts();
  const dragged = useRef(false);
  const listEl = useRef<HTMLElement>(null);
  const seenAdded = useRef(added);
  // The list length when an add happened, until the new item arrives and the list has scrolled to it.
  const pendingLen = useRef<number | null>(null);
  useEffect(() => {
    if (seenAdded.current !== added) {
      seenAdded.current = added;
      pendingLen.current = items.length;
    }
    if (pendingLen.current !== null && items.length > pendingLen.current && listEl.current) {
      listEl.current.scrollTop = listEl.current.scrollHeight;
      pendingLen.current = null;
    }
  }, [added, items.length]);
  // The pointer during a drag and the frame that scrolls the pane while it is near the top or bottom edge.
  const edge = useRef<{ el: HTMLElement; x: number; y: number; frame: number }>({ el: null!, x: 0, y: 0, frame: 0 });
  useEffect(() => () => cancelAnimationFrame(edge.current.frame), []);
  const move = (id: number, before: number | null) => call("move_queue_item", { id, before });
  const working = items.filter(hasWorker);
  const [held, setHeld] = useState<number | null>(null);
  useEffect(() => {
    if (held === null) return;
    invoke("select_queue_item", { id: held, on: true }).catch(() => {});
    // Capture phase, so a click in a terminal, which stops its events, still lets the item go.
    const away = (e: PointerEvent) => !(e.target as Element).closest?.(`li.queue-item[data-id="${held}"]`) && setHeld(null);
    document.addEventListener("pointerdown", away, true);
    return () => {
      document.removeEventListener("pointerdown", away, true);
      invoke("select_queue_item", { id: held, on: false }).catch(() => {});
    };
  }, [held]);
  // An item that started, moved to another state, or belongs to another project is no longer held.
  useEffect(() => {
    if (held !== null && !items.some((i) => i.id === held && i.state === "queued")) setHeld(null);
  }, [items, held]);

  // The running items a queued item waits for, as pick-up decides it (queue.rs `to_start`): their briefs change the
  // same part of a file. The back end works this out each time the list is read. Empty when nothing blocks it.
  function blockers(item: QueueItem) {
    const by = items.filter((b) => item.overlaps.includes(b.id) && b.state === "working");
    return by.length ? `Waiting for ${by.map((b) => `${b.id}: ${itemTitle(b)}`).join("; ")}` : "";
  }

  // A row of Next under the pointer puts the item before it; the rest of a section, at its bottom.
  function dropAt(x: number, y: number, id: number) {
    const el = document.elementFromPoint(x, y);
    const li = el?.closest<HTMLElement>("li.queue-item[data-to]");
    if (li) return { id, before: Number(li.dataset.id), to: li.dataset.to! };
    const sec = el?.closest<HTMLElement>(".queue-section[data-to]");
    return sec ? { id, before: null, to: sec.dataset.to! } : { id, before: null, to: "" };
  }
  // Pointer capture stops the browser scrolling the pane, so scroll it here, faster the nearer the edge.
  function scrollEdge() {
    const e = edge.current;
    const start = dragStart.current;
    const r = e.el.getBoundingClientRect();
    const close = (d: number) => Math.min(40, Math.max(0, 40 - d)); // 0 at 40 px from the edge, 40 at it or past it
    const near = close(r.bottom - e.y) - close(e.y - r.top);
    if (!start || !near) return (e.frame = 0);
    const before = e.el.scrollTop;
    e.el.scrollTop += (near / 40) * 15;
    if (e.el.scrollTop === before) return (e.frame = 0);
    setDrag(dropAt(e.x, Math.min(Math.max(e.y, r.top + 1), r.bottom - 1), start.id));
    e.frame = requestAnimationFrame(scrollEdge);
  }
  function endDrag() {
    cancelAnimationFrame(edge.current.frame);
    edge.current.frame = 0;
    dragStart.current = null;
    setDrag(null);
  }

  function row(item: QueueItem, section: QueueItem[], n: number, to?: string) {
    // A triaging item moves too: it still holds every item below it from agents wherever it lands. So does a failed one.
    const canMove = item.state === "queued" || item.state === "triaging" || item.state === "failed";
    const movable = !phone && canMove;
    const into = !hasWorker(item);
    const blocked = item.state === "queued" ? blockers(item) : "";
    const openPr = () => {
      if (item.pr_folder && !isRemote) onPr(item.pr_number!, item.pr_folder);
      else if (item.pr_url) invoke("open_url", { url: item.pr_url }).catch(() => {});
    };
    const state = (
      <div className="queue-state">
        {unread.has(unreadKey.item(item.id)) && <Dot kind="unread" />}
        #{item.id}{" "}
        {item.state === "triaging" && <span className="spinner" aria-hidden="true" />}
        {item.state === "queued" && held !== item.id && item.wait ? `Paused for analysis for ${item.wait} s` : stateLabel(item)}
        {item.state === "queued" && held === item.id && ": held while selected"}
        {item.state === "triaging" && item.step && <span className="queue-step">: {item.step}</span>}
        {item.category && <span className={`queue-kind kind-${item.category}`}>{CATEGORY_LABEL[item.category]}</span>}
        {item.overnight && <span className="queue-kind kind-overnight">Overnight</span>}
      </div>
    );
    const className = `queue-item ${item.state}${item.model === "fable" ? " fable" : ""}${held === item.id ? " held" : item.state === "queued" && item.wait ? " delayed" : ""}${movable ? " movable" : ""}${drag?.id === item.id ? " dragging" : ""}${drag && drag.id !== item.id && drag.before === item.id ? " drop" : ""}${open === item.id ? " open" : ""}`;
    // A tile: the title only; the hover text and the brief carry the rest.
    if (grid)
      return (
        <li
          key={item.id}
          className={className}
          data-id={item.id}
          data-to={into ? to : undefined}
          data-movable={movable || undefined}
          title={[`#${item.id}`, unread.has(unreadKey.item(item.id)) && "Unread", stateLabel(item), item.category && CATEGORY_LABEL[item.category], item.model, item.persona, item.size].filter(Boolean).join(", ")}
          onClick={() => (hasWorker(item) ? onOpen(item.id, true) : onOpen(item.id))}
        >
          {unread.has(unreadKey.item(item.id)) && <Dot kind="unread" />}
          {itemTitle(item)}
        </li>
      );
    return (
      <li
        key={item.id}
        className={className}
        data-id={item.id}
        data-to={into ? to : undefined}
        data-movable={movable || undefined}
        onClick={(e) => {
          if (item.state !== "queued") return;
          // On the phone a second tap releases; taps on the row's buttons and links do not count.
          const release = phone && !(e.target as Element).closest("button, a");
          setHeld((h) => (release && h === item.id ? null : item.id));
        }}
      >
        {hasWorker(item) ? (
          <div className="queue-meta">
            <span className="queue-lead">
              {state}
              <span className="queue-badges">
                {[item.model, item.persona, item.size].filter(Boolean).map((t) => (
                  <span key={t} className={t === item.model ? "queue-badge model" : "queue-badge"}>
                    {t}
                  </span>
                ))}
              </span>
            </span>
            <span className="queue-badges">
              <button className="queue-brief" onClick={() => onOpen(item.id, true)}>
                Brief
              </button>
              <button className="queue-brief" onClick={() => onOpen(item.id)}>
                Agent
              </button>
              {item.pr_number && (
                <button className="queue-brief" onClick={openPr}>
                  PR #{item.pr_number}
                </button>
              )}
            </span>
          </div>
        ) : item.state === "queued" || item.state === "hold" ? (
          <div className="queue-meta">
            <span className="queue-lead">
              {state}
              <ItemBadges item={item} personas={personas} call={call}>
                {blocked && (
                  <span className="queue-blocked" title={blocked} aria-label={blocked} role="img">
                    ⏳
                  </span>
                )}
              </ItemBadges>
            </span>
            <button className="queue-brief" onClick={() => onOpen(item.id)}>
              Brief
            </button>
          </div>
        ) : (
          state
        )}
        <button
          className="queue-title"
          onClick={() => (item.pr_number ? openPr() : onOpen(item.id))}
          title={item.pr_number ? "Show the pull request" : "Show the brief"}
        >
          {/* Only Fable conversations get `harness queue cleanup`, the one way an item gets added_by. */}
          {(() => {
            const verdict = verdicts.find((v) => v.yes && v.number === item.pr_number && v.folder === item.pr_folder);
            const why = [item.added_by && "Added by Fable", verdict && `Merges by itself: ${verdict.reason}`].filter(Boolean).join(". ");
            return why && <RobotHead title={why} />;
          })()}
          {itemTitle(item)}
        </button>
        {item.state === "failed" && (
          <>
            {item.error && <p className="error">{item.error}</p>}
            <div className="queue-actions">
              <button onClick={() => call("retry_queue_item", { id: item.id })}>Retry</button>
              <button onClick={() => onDelete(item)}>Delete</button>
            </div>
          </>
        )}
        {item.state === "proposed" && (
          <div className="queue-actions">
            <button onClick={() => call("confirm_queue_item", { id: item.id })}>Add</button>
            <button onClick={() => call("delete_queue_item", { id: item.id })}>Discard</button>
          </div>
        )}
        {(item.state === "work_failed" || item.state === "stopped") && (
          <>
            {item.error && item.state === "work_failed" && <p className="error">{item.error}</p>}
            <div className="queue-actions">
              <button onClick={() => call("retry_work", { id: item.id })}>Retry</button>
              <button onClick={() => onDelete(item)}>Delete</button>
            </div>
          </>
        )}
        {phone && canMove && (
          <div className="queue-actions">
            <button disabled={n === 0} onClick={() => move(item.id, section[0].id)}>
              Move to top
            </button>
            <button disabled={n === section.length - 1} onClick={() => move(item.id, null)}>
              Move to bottom
            </button>
          </div>
        )}
      </li>
    );
  }

  // An overnight item that has started has a worker, so it is under Working.
  const overnight = items.filter((i) => i.overnight && !hasWorker(i));
  const next = items.filter((i) => !i.overnight && !hasWorker(i));

  return (
    <aside
      id="queue"
      ref={listEl}
      className={["queue", grid && "grid", grid && fit && "fit", grid && width !== null && width < QUEUE_BREAKS.oneCol && "one-col"].filter(Boolean).join(" ")}
      aria-label={`Queue of ${name}`}
      tabIndex={-1}
      // Pointer events, not HTML drag and drop: Tauri's window takes drag events for dropped files. Mouse only.
      onPointerDown={(e) => {
        const li = (e.target as Element).closest<HTMLElement>("li.queue-item[data-movable]");
        if (e.button === 0 && e.pointerType === "mouse" && li && !(e.target as Element).closest("select, input, a"))
          dragStart.current = { id: Number(li.dataset.id), x: e.clientX, y: e.clientY };
      }}
      onPointerMove={(e) => {
        const start = dragStart.current;
        if (start && !(e.buttons & 1)) return endDrag(); // released outside the queue before the drag began
        if (!start || (!drag && Math.abs(e.clientX - start.x) < 5 && Math.abs(e.clientY - start.y) < 5)) return;
        if (!drag) e.currentTarget.setPointerCapture(e.pointerId);
        setDrag(dropAt(e.clientX, e.clientY, start.id));
        Object.assign(edge.current, { el: e.currentTarget, x: e.clientX, y: e.clientY });
        if (!edge.current.frame) edge.current.frame = requestAnimationFrame(scrollEdge);
      }}
      onPointerUp={() => {
        dragged.current = !!drag;
        setTimeout(() => (dragged.current = false));
        // A failed item has no brief to start: dropping it on Working does nothing.
        if (drag?.to === "working") {
          if (items.find((i) => i.id === drag.id)?.state !== "failed") call("start_queue_item", { id: drag.id });
        }
        else if (drag?.to) {
          // Dropping into Overnight marks the item overnight; dropping it from there into Next unmarks it.
          const was = items.find((i) => i.id === drag.id)?.overnight;
          if (drag.to === "overnight" && !was) call("set_queue_item_overnight", { id: drag.id, on: true });
          if (drag.to === "next" && was) call("set_queue_item_overnight", { id: drag.id, on: false });
          if (drag.before !== drag.id) move(drag.id, drag.before);
        }
        endDrag();
      }}
      onPointerCancel={endDrag}
      // The click that ends a drag does not open the item.
      onClickCapture={(e) => {
        if (dragged.current) e.stopPropagation();
      }}
    >
      <div className="queue-head">
        <h2>Queue</h2>
        <button className="queue-new" title="Add an item to the project's queue." onClick={onNewItem}>
          New item
        </button>
        <span className="queue-badges">
          <span className="queue-view">
            <button aria-label="List view" aria-pressed={!gridOn && !archive} onClick={() => (setGridOn(false), setArchive(false))}>
              <ListIcon />
            </button>
            <button aria-label="Grid view" aria-pressed={grid} onClick={() => (setGridOn(true), setArchive(false))}>
              <GridIcon />
            </button>
            <button aria-label="Archive" title="Archive" aria-pressed={archive} onClick={() => setArchive(true)}>
              <ArchiveIcon />
            </button>
          </span>
          <button
            className="queue-brief"
            aria-label={paused ? "Resume the queue" : "Pause the queue"}
            title={paused ? "Resume the queue" : "Pause the queue"}
            aria-pressed={paused}
            onClick={() => call("set_queue_paused", { project, on: !paused })}
          >
            {paused ? <PlayIcon /> : <PauseIcon />}
          </button>
        </span>
      </div>
      {paused && <p className="muted queue-ahead">Paused: no new item starts. Items already working carry on.</p>}
      {!paused && ahead && (
        <p className="muted queue-ahead">
          Waiting for {ahead[0]}: {plural(ahead[1], "item", "items")} ahead
        </p>
      )}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {archive ? (
        <QueueArchive project={project} target={target} onTargetShown={onTargetShown} />
      ) : (
        <>
      <section className={drag?.to === "working" ? "queue-section drop" : "queue-section"} data-to="working">
        <div className="queue-section-head">
          <h3>Working</h3>
          {limit && (
            <select aria-label="Items worked on at a time" title="Items worked on at a time" value={limit[0]} onChange={(e) => call("set_queue_working_limit", { n: Number(e.target.value) })}>
              {Array.from({ length: limit[1] + 1 }, (_, n) => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
          )}
        </div>
        {working.length ? <ol className="list">{working.map((i, n) => row(i, working, n))}</ol> : <p className="muted queue-empty">Nothing is being worked on.</p>}
      </section>
      <section className={drag?.to === "next" && drag.before === null ? "queue-section drop" : "queue-section"} data-to="next">
        <h3>Next</h3>
        {next.length ? <ol className="list">{next.map((i, n) => row(i, next, n, "next"))}</ol> : <p className="muted queue-empty">Nothing here.</p>}
      </section>
      <section className={drag?.to === "overnight" && drag.before === null ? "queue-section drop" : "queue-section"} data-to="overnight">
        <h3>Overnight</h3>
        {overnight.length ? (
          <ol className="list">{overnight.map((i, n) => row(i, overnight, n, "overnight"))}</ol>
        ) : (
          <p className="muted queue-empty">Nothing here.</p>
        )}
      </section>
        </>
      )}
    </aside>
  );
}

// When an ISO time was, as a short local date and time.
const at = (iso: string | null) => (iso ? new Date(iso).toLocaleString([], { dateStyle: "medium", timeStyle: "short" }) : "");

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

// The usage of a group's items added together.
function sumUsage(us: Usage[]): Usage {
  const sum = (k: "input" | "output" | "cache_read" | "cache_write" | "agent_secs" | "sessions") => us.reduce((n, u) => n + u[k], 0);
  return {
    models: [...new Set(us.flatMap((u) => u.models))],
    input: sum("input"),
    output: sum("output"),
    cache_read: sum("cache_read"),
    cache_write: sum("cache_write"),
    agent_secs: sum("agent_secs"),
    sessions: sum("sessions"),
  };
}

// The times of a group's items added together.
function sumTimes(ts: Times[]): Times {
  const sum = (k: "total" | "queued" | "working" | "waiting" | "conflict" | "checks" | "checks_runs" | "checks_failed" | "fixing") =>
    ts.reduce((n, t) => n + t[k], 0);
  const touches: Record<string, number> = {};
  for (const t of ts) for (const [k, n] of Object.entries(t.touches)) touches[k] = (touches[k] ?? 0) + n;
  return {
    total: sum("total"),
    queued: sum("queued"),
    working: sum("working"),
    waiting: sum("waiting"),
    conflict: sum("conflict"),
    questions: ts.flatMap((t) => t.questions),
    checks: sum("checks"),
    checks_runs: sum("checks_runs"),
    checks_failed: sum("checks_failed"),
    fixing: sum("fixing"),
    touches,
  };
}

// Archived items by group, in the order of each group's newest item; the group's first item leads it.
function archiveGroups(items: ArchivedItem[]) {
  const groups = new Map<number, ArchivedItem[]>();
  for (const i of items) {
    const g = i.group_id ?? i.id;
    groups.set(g, [...(groups.get(g) ?? []), i]);
  }
  return [...groups.values()].map((g) => g.sort((a, b) => a.id - b.id));
}

const spawnLabel: Record<string, string> = {
  proposed: "Proposed",
  cleanup: "Clean-up",
  checks: "Failed checks",
  conflict: "Conflict",
  change: "Requested change",
  merged: "After merge",
};

type ToolCount = { tool: string; program: string; calls: number; items: number };

// How often the project's archived items called each tool (Bash by program), narrowed by mode, model and dates.
function ToolCounts({ project, models }: { project: string; models: string[] }) {
  const [mode, setMode] = useState("");
  const [model, setModel] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [rows, setRows] = useState<ToolCount[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    const or = (v: string) => v || null;
    invoke<ToolCount[]>("queue_tool_counts", { project, mode: or(mode), model: or(model), from: or(from), to: or(to) }).then(
      (r) => live && (setRows(r), setError(null)),
      (e) => live && setError(String(e)),
    );
    return () => void (live = false);
  }, [project, mode, model, from, to]);
  return (
    <details className="queue-archive-tools">
      <summary>Tool calls</summary>
      <div className="queue-archive-filters">
        <select aria-label="Mode" value={mode} onChange={(e) => setMode(e.target.value)}>
          <option value="">Any mode</option>
          <option value="production">Production</option>
          <option value="prototype">Prototype</option>
        </select>
        <select aria-label="Model" value={model} onChange={(e) => setModel(e.target.value)}>
          <option value="">Any model</option>
          {models.map((m) => (
            <option key={m}>{m}</option>
          ))}
        </select>
        <input type="date" aria-label="Archived from" value={from} onChange={(e) => setFrom(e.target.value)} />
        <input type="date" aria-label="Archived until" value={to} onChange={(e) => setTo(e.target.value)} />
      </div>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {rows?.length === 0 && <p className="muted">No tool calls recorded.</p>}
      {!!rows?.length && (
        <table>
          <thead>
            <tr>
              <th>Tool</th>
              <th>Calls</th>
              <th>Items</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={`${r.tool} ${r.program}`}>
                <td>{r.program ? `${r.tool}: ${r.program}` : r.tool}</td>
                <td>{r.calls}</td>
                <td>{r.items}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </details>
  );
}

type Metrics = {
  items: number;
  finished: number;
  discarded: number;
  conversations: number;
  times: Record<string, number>;
  touches: { kind: string; count: number; items: number }[];
  tokens: { model: string; input: number; output: number; cache_read: number; cache_write: number }[];
  tools: ToolCount[];
  spawned: { before_pr?: number; follow_up?: number };
  models: string[];
  daily: { day: string; finished: number; queued: number; checks: number }[];
};

const timeLabels: [string, string][] = [
  ["queued", "Through the queue"],
  ["working", "Working"],
  ["total", "Total to complete"],
  ["agent", "Agent"],
  ["waiting", "Waiting for you"],
  ["questions", "Questions answered"],
  ["checks", "GitHub Actions"],
  ["conflict", "Resolving conflicts"],
];

type Slice = { key: string; label: string; value: number };

// A slice or bar that opens the archived items behind it, by click or by Enter or Space.
const press = (go: () => void) => ({
  role: "button",
  tabIndex: 0,
  onClick: go,
  onKeyDown: (e: KeyboardEvent) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), go()),
});

// A donut of `slices` in series colours, with a legend of buttons naming each slice and its value.
function Donut({ slices, open, small }: { slices: Slice[]; open: (key: string, label: string) => void; small?: boolean }) {
  const total = slices.reduce((a, s) => a + s.value, 0);
  let start = 0;
  return (
    <div className={small ? "metrics-donut small" : "metrics-donut"}>
      {/* r gives a circumference of 100, so a slice's dash length is its percentage. */}
      <svg viewBox="0 0 42 42" aria-hidden={total === 0}>
        <circle cx="21" cy="21" r="15.915" className="metrics-donut-track" />
        {total > 0 &&
          slices.map((s, i) => {
            const pct = (s.value / total) * 100;
            const at = start;
            start += pct;
            if (!s.value) return null;
            // A gap of 0.6 between slices, none when one slice is the whole ring.
            const len = pct === 100 ? 100 : Math.max(pct - 0.6, 0.1);
            return (
              <circle
                key={s.key}
                cx="21"
                cy="21"
                r="15.915"
                className="metrics-slice"
                style={{ stroke: `var(--series-${i + 1})` }}
                strokeDasharray={`${len} ${100 - len}`}
                strokeDashoffset={25 - at}
                aria-label={`${s.label}: ${s.value}`}
                {...press(() => open(s.key, s.label))}
              >
                <title>{`${s.label}: ${s.value}`}</title>
              </circle>
            );
          })}
        <text x="21" y="21" className="metrics-donut-total">
          {total.toLocaleString()}
        </text>
      </svg>
      <ul className="metrics-legend">
        {slices.map((s, i) => (
          <li key={s.key}>
            <button type="button" onClick={() => open(s.key, s.label)}>
              <span className="metrics-swatch" style={{ background: `var(--series-${i + 1})` }} />
              {s.label} <strong>{s.value.toLocaleString()}</strong>
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
}

// Horizontal bars, one button per row; `text` is the value shown beside the bar.
function Bars({ rows, open }: { rows: (Slice & { text: string })[]; open: (key: string, label: string) => void }) {
  const max = Math.max(...rows.map((r) => r.value), 0);
  return (
    <ul className="metrics-bars">
      {rows.map((r) => (
        <li key={r.key}>
          <button type="button" aria-label={`${r.label}: ${r.text}`} title={`${r.label}: ${r.text}`} onClick={() => open(r.key, r.label)}>
            <span className="metrics-bar-label">{r.label}</span>
            <span className="metrics-bar-track">
              <span className="metrics-bar" style={{ width: `${max ? (r.value / max) * 100 : 0}%` }} />
            </span>
            <span className="metrics-bar-value">{r.text}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

// One vertical bar per day, sized to the largest value, with the first and last days under it; a bar opens that day's items.
function Timeline({ days, value, text, series, open }: { days: Metrics["daily"]; value: (d: Metrics["daily"][number]) => number; text: (n: number) => string; series: number; open: (key: string, label: string) => void }) {
  const max = Math.max(...days.map(value), 0);
  return (
    <div className="metrics-timeline">
      <span className="metrics-timeline-max">{text(max)}</span>
      {/* One unit of width per day; the bars stretch to the card. */}
      <svg viewBox={`0 0 ${days.length} 100`} preserveAspectRatio="none">
        {days.map((d, i) => {
          const v = value(d);
          const label = `${d.day}: ${text(v)}`;
          return (
            <g key={d.day} aria-label={label} {...press(() => open(`day:${d.day}`, `Finished ${d.day}`))}>
              <rect x={i} y={0} width={1} height={100} className="metrics-timeline-hit" />
              <rect x={i + 0.1} y={100 - (max ? (v / max) * 100 : 0)} width={0.8} height={max ? (v / max) * 100 : 0} style={{ fill: `var(--series-${series})` }} />
              <title>{label}</title>
            </g>
          );
        })}
      </svg>
      <div className="metrics-timeline-axis">
        <span>{days[0].day}</span>
        {days.length > 1 && <span>{days[days.length - 1].day}</span>}
      </div>
    </div>
  );
}

const tokenParts = [
  ["input", "Input"],
  ["output", "Output"],
  ["cache_read", "Cache read"],
  ["cache_write", "Cache write"],
] as const;

// A project's archived items as charts, narrowed by filters; each slice or bar lists the archived items behind it.
function MetricsPane({ project, onClose }: { project: Project; onClose: () => void }) {
  const [filters, setFilters] = useState({ from: "", to: "", mode: "", model: "", kind: "" });
  const [m, setM] = useState<Metrics | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [figure, setFigure] = useState<string | null>(null);
  const [list, setList] = useState<ArchivedItem[] | null>(null);
  const args = { project: project.id, filters: Object.fromEntries(Object.entries(filters).map(([k, v]) => [k, v || null])) };

  useEffect(() => {
    let live = true;
    invoke<Metrics>("project_metrics", args).then(
      (r) => live && (setM(r), setError(null)),
      (e) => live && setError(String(e)),
    );
    return () => void (live = false);
  }, [project.id, filters]);

  async function open(key: string, label: string) {
    setFigure(label);
    setList(null);
    try {
      setList(await invoke<ArchivedItem[]>("metric_items", { ...args, figure: key }));
    } catch (e) {
      setError(String(e));
    }
  }

  const set = (k: keyof typeof filters) => (e: { target: { value: string } }) => setFilters({ ...filters, [k]: e.target.value });
  const per = (n: number) => (m?.items ? n / m.items : 0);
  const num = (n: number) => n.toLocaleString();
  const none = <p className="muted">None recorded.</p>;
  const tokenMax = Math.max(...(m?.tokens ?? []).map((t) => t.input + t.output + t.cache_read + t.cache_write), 0);

  return (
    <section className="metrics" aria-labelledby="metrics-title">
      <div className="metrics-head">
        <h2 id="metrics-title">{project.name} metrics</h2>
        <button type="button" className="close" onClick={onClose}>
          Close
        </button>
      </div>
      <div className="queue-archive-filters">
        <input type="date" aria-label="Archived from" value={filters.from} onChange={set("from")} />
        <input type="date" aria-label="Archived until" value={filters.to} onChange={set("to")} />
        <select aria-label="Mode" value={filters.mode} onChange={set("mode")}>
          <option value="">Any mode</option>
          <option value="production">Production</option>
          <option value="prototype">Prototype</option>
        </select>
        <select aria-label="Model" value={filters.model} onChange={set("model")}>
          <option value="">Any model</option>
          {m?.models.map((x) => (
            <option key={x}>{x}</option>
          ))}
        </select>
        <select aria-label="Items or conversations" value={filters.kind} onChange={set("kind")}>
          <option value="">Items and conversations</option>
          <option value="items">Items</option>
          <option value="conversations">Conversations</option>
        </select>
      </div>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {figure ? (
        <>
          <p>
            <button type="button" onClick={() => setFigure(null)}>
              ← Back
            </button>{" "}
            {figure}
            {list && `: ${plural(list.length, "item", "items")}`}
          </p>
          {list?.length === 0 && <p className="muted">No archived items.</p>}
          <ol className="list">
            {list?.map((i) => (
              <li key={i.id} className="queue-archive-item">
                <ArchiveRow i={i} />
              </li>
            ))}
          </ol>
        </>
      ) : (
        m && (
          <div className="metrics-grid">
            <div className="metrics-card">
              <h3>Outcomes</h3>
              <Donut
                open={open}
                slices={[
                  { key: "finished", label: "Finished", value: m.finished },
                  { key: "discarded", label: "Discarded", value: m.discarded },
                  { key: "conversations", label: "Conversations", value: m.conversations },
                ]}
              />
            </div>
            <div className="metrics-card">
              <h3>Tickets spawned</h3>
              <Donut
                small
                open={open}
                slices={[
                  { key: "spawned:before_pr", label: "Before the pull request", value: m.spawned.before_pr ?? 0 },
                  { key: "spawned:follow_up", label: "Follow-up", value: m.spawned.follow_up ?? 0 },
                ]}
              />
            </div>
            <div className="metrics-card wide">
              <h3>Times</h3>
              <Bars
                open={open}
                rows={timeLabels.map(([k, label]) => {
                  const t = m.times[k] ?? 0;
                  return { key: `time:${k}`, label, value: t, text: `${span(t)} · ${span(per(t))} per item` };
                })}
              />
            </div>
            <div className="metrics-card wide">
              <h3>Completed per day</h3>
              {m.daily.length === 0 ? none : <Timeline days={m.daily} value={(d) => d.finished} text={num} series={1} open={open} />}
            </div>
            <div className="metrics-card wide">
              <h3>Time in queue per day</h3>
              {m.daily.length === 0 ? none : <Timeline days={m.daily} value={(d) => d.queued} text={span} series={2} open={open} />}
            </div>
            <div className="metrics-card wide">
              <h3>GitHub Actions time per pull request</h3>
              {m.daily.length === 0 ? none : <Timeline days={m.daily} value={(d) => d.checks} text={span} series={3} open={open} />}
            </div>
            <div className="metrics-card">
              <h3>Your touch points</h3>
              {m.touches.length === 0
                ? none
                : (
                    <Bars
                      open={open}
                      rows={m.touches.map((t) => ({
                        key: `touch:${t.kind}`,
                        label: t.kind || "other",
                        value: t.count,
                        text: `${t.count} · ${per(t.count).toFixed(1)} per item · ${plural(t.items, "item", "items")}`,
                      }))}
                    />
                  )}
            </div>
            <div className="metrics-card">
              <h3>Tool calls</h3>
              {m.tools.length === 0
                ? none
                : (
                    <Bars
                      open={open}
                      rows={m.tools.map((r) => {
                        const name = r.program ? `${r.tool}: ${r.program}` : r.tool;
                        return { key: `tool:${r.tool}:${r.program}`, label: name, value: r.calls, text: `${num(r.calls)} · ${plural(r.items, "item", "items")}` };
                      })}
                    />
                  )}
            </div>
            <div className="metrics-card wide">
              <h3>Tokens</h3>
              {m.tokens.length === 0 ? (
                none
              ) : (
                <>
                  <ul className="metrics-legend row">
                    {tokenParts.map(([k, label], i) => (
                      <li key={k}>
                        <span className="metrics-swatch" style={{ background: `var(--series-${i + 1})` }} />
                        {label}
                      </li>
                    ))}
                  </ul>
                  <ul className="metrics-bars">
                    {m.tokens.map((t) => {
                      const model = t.model || "unknown";
                      const text = tokenParts.map(([k, label]) => `${label} ${num(t[k])}`).join(", ");
                      const total = tokenParts.reduce((a, [k]) => a + t[k], 0);
                      return (
                        <li key={t.model}>
                          <button type="button" aria-label={`${model}: ${text}`} title={`${model}: ${text}`} onClick={() => open(`model:${t.model}`, `Model: ${model}`)}>
                            <span className="metrics-bar-label">{model}</span>
                            <span className="metrics-bar-track">
                              {tokenParts.map(([k], i) => (
                                <span key={k} className="metrics-bar" style={{ width: `${tokenMax ? (t[k] / tokenMax) * 100 : 0}%`, background: `var(--series-${i + 1})` }} />
                              ))}
                            </span>
                            <span className="metrics-bar-value">{num(total)}</span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </>
              )}
            </div>
          </div>
        )
      )}
    </section>
  );
}

// One archived item: what it was, how and when it ended, its times, and its report when opened.
function ArchiveRow({ i }: { i: ArchivedItem }) {
  return (
    <details data-id={i.id}>
      <summary>
        <span className="queue-archive-title">
          #{i.id} {i.kind === "conversation" && <span className="queue-archive-tag">{i.persona === "actor" ? "Action" : "Research"}</span>}
          {i.deleted && <span className="queue-archive-tag">Discarded</span>}
          {i.spawn_kind && (
            <span className="queue-archive-tag">
              {spawnLabel[i.spawn_kind] ?? i.spawn_kind}, {i.spawn_type === "follow_up" ? "after the pull request" : "before the pull request"}
            </span>
          )}{" "}
          {i.description?.split("\n")[0] || i.text.split("\n")[0]}
        </span>
        <span className="muted">
          Added {at(i.created_at)} · archived {at(i.archived_at)}
          {i.mode && <> · {i.mode}</>}
        </span>
        <span className="muted">{timesLine(i.times)}</span>
        {i.usage.sessions > 0 && <span className="muted">{usageLine(i.usage)}</span>}
      </summary>
      {i.worker_report ? <Markdown text={i.worker_report} /> : <p className="muted">No report.</p>}
    </details>
  );
}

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

// The project's archived items and conversations, newest first: what each was, how it ended, and its report.
function QueueArchive({ project, target, onTargetShown }: { project: string; target: ArchiveTarget | null; onTargetShown: () => void }) {
  const [deleted, setDeleted] = useState(!!target?.deleted);
  const [items, setItems] = useState<ArchivedItem[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const list = useRef<HTMLOListElement>(null);
  // A discarded target is listed only with discarded items shown.
  useEffect(() => void (target?.deleted && setDeleted(true)), [target]);
  useEffect(() => {
    const row = target && list.current?.querySelector<HTMLDetailsElement>(`details[data-id="${target.id}"]`);
    if (!row) return;
    row.open = true;
    row.scrollIntoView({ block: "center" });
    onTargetShown();
  }, [items, target]);
  useEffect(() => {
    let live = true;
    invoke<ArchivedItem[]>("list_archived_queue", { project, deleted }).then(
      (r) => live && (setItems(r), setError(null)),
      (e) => live && setError(String(e)),
    );
    return () => void (live = false);
  }, [project, deleted]);
  return (
    <section className="queue-section queue-archive">
      <h3>Archive</h3>
      <label className="queue-archive-deleted">
        <input type="checkbox" checked={deleted} onChange={(e) => setDeleted(e.target.checked)} /> Show discarded items
      </label>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {items?.length === 0 && <p className="muted queue-empty">Nothing archived yet.</p>}
      {!!items?.length && <ToolCounts project={project} models={[...new Set(items.flatMap((i) => i.usage.models))].sort()} />}
      <ol className="list" ref={list}>
        {items &&
          archiveGroups(items).map(([head, ...rest]) => {
            const spawned = head.spawned ?? {};
            return (
              <li key={head.id} className="queue-archive-item">
                <ArchiveRow i={head} />
                {rest.length > 0 && (
                  <>
                    <p className="muted queue-archive-group">
                      Group of {rest.length + 1}: spawned {spawned.before_pr ?? 0} before the pull request and {spawned.follow_up ?? 0} after it ·{" "}
                      {timesLine(sumTimes([head, ...rest].map((i) => i.times)))}
                      {usageLine(sumUsage([head, ...rest].map((i) => i.usage))) && <> · {usageLine(sumUsage([head, ...rest].map((i) => i.usage)))}</>}
                    </p>
                    <ol className="list queue-archive-spawned">
                      {rest.map((i) => (
                        <li key={i.id} className="queue-archive-item">
                          <ArchiveRow i={i} />
                        </li>
                      ))}
                    </ol>
                  </>
                )}
              </li>
            );
          })}
      </ol>
    </section>
  );
}

// One of an item's images, read from the Mac.
function QueueImage({ path, n }: { path: string; n: number }) {
  const [shown, setShown] = useState<{ url?: string; error?: string }>({});
  useEffect(() => {
    let live = true;
    invoke<string>("queue_image", { path }).then((url) => live && setShown({ url }), (e) => live && setShown({ error: String(e) }));
    return () => void (live = false);
  }, [path]);
  if (shown.url) return <ZoomImage src={shown.url} alt={`Image ${n}`} />;
  return <p className={shown.error ? "error" : "muted"}>{shown.error ? `Image ${n} not shown: ${shown.error}` : `Loading image ${n}…`}</p>;
}

// An item in the middle pane: Request changes and Delete, then what the user wrote, then the brief.
function BriefView({
  item,
  error,
  personas,
  projects,
  call,
  onDelete,
  onMoved,
  onPr,
}: {
  item: QueueItem;
  error: string | null;
  personas: Persona[] | null;
  projects: Project[];
  call: QueueCall;
  onDelete: () => void;
  onMoved: () => void;
  onPr: (number: number, cwd: string) => void;
}) {
  const [brief, setBrief] = useState<string | null>(null);
  const [note, setNote] = useDraft(item.project_id, `brief:${item.id}`);
  const [sending, setSending] = useState(false);
  useEffect(() => {
    let live = true;
    invoke<string>("queue_brief", { id: item.id }).then((b) => live && setBrief(b), (e) => live && setBrief(`The brief could not be read: ${String(e)}`));
    return () => void (live = false);
  }, [item.id, item.updated_at]);
  const send = async () => {
    if (!note.trim() || sending) return;
    setSending(true);
    if (await call("revise_queue_item", { id: item.id, note: note.trim() })) setNote("");
    setSending(false);
  };

  return (
    <div className="brief">
      <h2>{itemTitle(item)}</h2>
      <p className={`queue-state ${item.state}`}>
        {item.state === "triaging" && <span className="spinner" aria-hidden="true" />}
        {stateLabel(item)}
        {item.state === "triaging" && item.step && `: ${item.step}`}
        {item.category && <span className={`queue-kind kind-${item.category}`}>{CATEGORY_LABEL[item.category]}</span>}
        {item.overnight && <span className="queue-kind kind-overnight">Overnight</span>}
      </p>
      {(item.state === "queued" || item.state === "hold") && <ItemBadges item={item} personas={personas} call={call} />}
      {item.state === "checks" && item.pr_number && <QueuePrLink item={item} onPr={onPr} />}
      {item.error && (item.state === "failed" || item.state === "work_failed") && <p className="error">{item.error}</p>}
      <div className="brief-actions">
        {item.state === "queued" && <button className="primary" onClick={() => call("hold_queue_item", { id: item.id })}>Request changes</button>}
        {item.state === "queued" && (
          <button aria-pressed={item.overnight} onClick={() => call("set_queue_item_overnight", { id: item.id, on: !item.overnight })}>
            {item.overnight ? "Overnight: starts after 3 am when the queues are empty" : "Overnight"}
          </button>
        )}
        {item.state === "hold" && (
          <>
            <button disabled={sending} onClick={() => (setNote(""), call("unhold_queue_item", { id: item.id }))}>
              Cancel
            </button>
            <button
              disabled={!note.trim() || sending}
              onClick={send}
            >
              {sending ? "Sending…" : "Send"}
            </button>
          </>
        )}
        {(item.state === "queued" || item.state === "hold") && (
          <button onClick={() => call("start_queue_item_now", { id: item.id })}>Do it now</button>
        )}
        {(item.state === "queued" || item.state === "hold") && (
          <select
            aria-label="Move to project"
            value=""
            onChange={async (e) => (await call("move_queue_item_to_project", { id: item.id, project: e.target.value })) && onMoved()}
          >
            <option value="" disabled>
              Move to project…
            </option>
            {projects
              .filter((p) => !p.archived && p.id !== item.project_id)
              .map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
          </select>
        )}
        {item.state === "proposed" && (
          <button className="primary" onClick={() => call("confirm_queue_item", { id: item.id })}>
            Add
          </button>
        )}
        {item.state === "failed" && <button onClick={() => call("retry_queue_item", { id: item.id })}>Retry</button>}
        {(item.state === "work_failed" || item.state === "stopped") && <button onClick={() => call("retry_work", { id: item.id })}>Retry</button>}
        <button className="close" onClick={onDelete}>Delete</button>
      </div>
      {item.state === "hold" && (
        <div className="brief-change">
          <label htmlFor="brief-note">What should change?</label>
          <textarea id="brief-note" value={note} autoFocus readOnly={sending} onChange={(e) => setNote(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
                e.preventDefault();
                send();
              }
            }}
          />
        </div>
      )}
      <h3>{item.added_by ? "What a conversation added" : "What you asked for"}</h3>
      {item.added_by && <p className="muted">Added without asking you, by the conversation “{item.added_by}”.</p>}
      {item.text && <Markdown text={item.text} />}
      {item.images.length > 0 && (
        <div className="brief-images">
          {item.images.map((p, n) => (
            <QueueImage key={p} path={p} n={n + 1} />
          ))}
        </div>
      )}
      {item.note && (
        <>
          <h3>Changes asked for</h3>
          <p className="brief-text">{item.note}</p>
        </>
      )}
      {item.worker_report && (
        <>
          <h3>The worker's report</h3>
          <p className="brief-text">{item.worker_report}</p>
        </>
      )}
      <h3>Brief</h3>
      {(item.state === "triaging" || item.state === "proposed") && !item.description ? (
        <p className="muted">Not written yet.</p>
      ) : (
        <>
          {item.model_reason && <p className="muted">Model: {item.model_reason}</p>}
          {brief ? <Markdown text={brief} /> : <p className="muted">No brief.</p>}
        </>
      )}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
    </div>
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
  showClosed,
  worktreePrsOnly,
  sessionsFetches,
  sessionsBusy,
  onToggleClosed,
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
  // The selected project's queue items being worked on, listed under its agents.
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
  showClosed: boolean;
  worktreePrsOnly: boolean;
  sessionsFetches: number;
  sessionsBusy: boolean;
  onToggleClosed: () => void;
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
              aria-checked={showClosed}
              tabIndex={-1}
              onClick={(e) => {
                onToggleClosed();
                e.currentTarget.focus();
              }}
            >
              Show recently closed agents
              <span className="switch" aria-hidden="true" />
            </button>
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
                    showClosed={showClosed}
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
            const selected = view?.session === r.key && !view.agent && view.pr === undefined && view.file === undefined && view.artifact === undefined;
            return (
              <li key={r.key}>
                <div className="row-line" title={(r.old ?? r.cloud)?.path || undefined}>
                  <AgentLine
                    name={name}
                    working={!!s?.working}
                    fable={!!s?.fable}
                    waiting={s?.agents.some((a) => a.working && !a.closed)}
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
                    showClosed={showClosed}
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

// shortcut: lives in the webview's localStorage, not the database, so it does not follow the
// projects to another machine; move it into the projects table if that matters.
// Each holds the ids of the projects with that "…" menu option turned on.
const SHOW_CLOSED_KEY = "showClosed";
// Where an older version kept the ids of the projects set to production quality, now in the database.
const PRODUCTION_QUALITY_KEY = "productionQuality";

function readIds(key: string): string[] {
  try {
    return JSON.parse(localStorage.getItem(key) ?? "[]");
  } catch {
    return [];
  }
}

// shortcut: same localStorage store as showClosed. A stale id needs no check: the selection is
// looked up in the project and session lists on every render, so it simply matches nothing.
const SELECTION_KEY = "selection";

// A pull request or file saved by an older version, without its folder, is dropped.
const readView = (v: any): View | null =>
  typeof v?.session === "string" && ((v.pr === undefined && v.file === undefined) || typeof v.cwd === "string") ? v : null;

function readSelection(): { project: string | null; view: View | null } {
  try {
    const s = JSON.parse(localStorage.getItem(SELECTION_KEY) ?? "null");
    return { project: typeof s?.project === "string" ? s.project : null, view: readView(s?.view) };
  } catch {
    return { project: null, view: null };
  }
}

// The phone layout (see styles.css) shows the main area full-screen, with the sidebar as a drawer over it.
const phoneLayout = matchMedia("(max-width: 700px)");
// Up to this width (see styles.css) the queue is a drawer from the right, opened from the main area's top bar.
const queueLayout = matchMedia("(max-width: 1100px)");
// Desktop queue widths below which it shows the grid, then one column, then hides (closing when let go).
const QUEUE_BREAKS = { grid: 380, oneCol: 260, hide: 160 };

// On the desktop, type to the selected agent at once; a phone would open its keyboard.
function focusMessageBox() {
  if (!isRemote && !phoneLayout.matches)
    requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>(".log-send textarea")?.focus());
}

// What a tapped phone notification is about (public/sw.js): "project=…", plus "pr=…&repo=owner/name" for a pull
// request or "item=…" for the queue worker that asked; in the address of a page it opened, or in a message to a page
// already open. Kept in this tab's session storage until App applies it, so the reload the phone does on coming back
// from the background does not lose it.
// Input from outside the page: App only compares it with what it has loaded.
const TARGET_KEY = "notification-target";
const TARGET_EVENT = "harness-notification-target";
function keepTarget(open: string) {
  try {
    sessionStorage.setItem(TARGET_KEY, open);
  } catch {}
  dispatchEvent(new Event(TARGET_EVENT));
}
const readTarget = () => {
  try {
    return sessionStorage.getItem(TARGET_KEY);
  } catch {
    return null;
  }
};
if (new URLSearchParams(location.hash.slice(1)).has("project")) {
  keepTarget(location.hash.slice(1));
  history.replaceState(history.state, "", location.pathname + location.search);
}
// At module load, before the page finishes loading, so a message sent while it reloads is not missed.
navigator.serviceWorker?.addEventListener("message", (e) => typeof e.data?.open === "string" && keepTarget(e.data.open));

export default function App() {
  const [projects, setProjects] = useState<Project[]>([]);
  // Each folder's open pull requests and working trees, as the sweep below last found them.
  const [swept, setSwept] = useState<Record<string, { prs: PullRequest[]; worktrees: Repo["worktrees"] }>>({});
  // The open project's 5 s poll replaces the sweep's older list, so the sidebar counts what the project shows.
  const onPrs = useCallback(
    (cwd: string, prs: PullRequest[]) =>
      setSwept((s) => (JSON.stringify(s[cwd]?.prs) === JSON.stringify(prs) ? s : { ...s, [cwd]: { prs, worktrees: s[cwd]?.worktrees ?? [] } })),
    [],
  );
  const [saved] = useState(readSelection);
  const [selectedId, setSelectedId] = useState<string | null>(saved.project);
  const [creating, setCreating] = useState(false);
  const [archivedOpen, setArchivedOpen] = useState(false);
  // Close the Archived list on a press anywhere but the list and its toggle. Capture phase: a terminal stops its own events.
  useEffect(() => {
    if (!archivedOpen) return;
    const away = (e: PointerEvent) => {
      if (!(e.target as Element).closest?.("#archived-list, .archived .disclosure")) setArchivedOpen(false);
    };
    document.addEventListener("pointerdown", away, true);
    return () => document.removeEventListener("pointerdown", away, true);
  }, [archivedOpen]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const collapsedFailed = useSyncExternalStore(subscribeCollapsed, () => collapsedError);
  const [unarchiveError, setUnarchiveError] = useState<{ id: string; message: string } | null>(null);
  const [addError, setAddError] = useState<{ id: string; message: string } | null>(null);
  // What the app is doing for a cloud session the user added, or why it stopped, under the project's row.
  const [cloudNote, setCloudNote] = useState<{ id: string; message: string; error?: true } | null>(null);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [sessionsFetches, setSessionsFetches] = useState(0);
  // Calls answered, so overlapping calls (the 5 s poll and refreshes after actions) count as in flight until all answer.
  const [sessionsDone, setSessionsDone] = useState(0);
  const sessionsBusy = sessionsDone < sessionsFetches;
  const [tmuxSessions, setTmuxSessions] = useState<string[]>([]);
  // The project whose "Add repository…", Remote Control, cloud session, project settings or delete dialog is open.
  const [dialog, setDialog] = useState<{ kind: "repo" | "folder" | "file" | "connect" | "cloud" | "settings" | "delete" | "archive"; id: string } | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // 0 while the find bar is closed; otherwise counts Cmd/Ctrl+F presses.
  const [findFocus, setFindFocus] = useState(0);
  // First-start setup, Mac window only: the last check while something Harness needs is missing, and `done` once all
  // of it is found. Null when nothing was missing at start. Until it is done, the rest of the window is disabled.
  const [setup, setSetup] = useState<{ check: SetupCheck; done: boolean } | null>(null);
  const setupLocked = !!setup && !setup.done;
  const setupLockedRef = useRef(setupLocked);
  setupLockedRef.current = setupLocked;
  useEffect(() => {
    if (isRemote) return;
    let stopped = false;
    let shown = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Each check after the last answered, every 2 seconds, while the setup page is up.
    const load = () =>
      invoke<SetupCheck>("setup_check").then(
        (check) => {
          if (stopped) return;
          const done = check.items.every((i) => i.found);
          if (done && !shown) return; // all found at start: no setup page, as before setup existed
          shown = true;
          setSetup({ check, done });
          if (done) return void invoke("end_setup").catch(() => {});
          timer = setTimeout(load, 2000);
        },
        () => !stopped && (timer = setTimeout(load, 2000)),
      );
    load();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, []);
  const [pairOpen, setPairOpen] = useState(false);
  const [showClosed, setShowClosed] = useState(() => readIds(SHOW_CLOSED_KEY));
  // The Settings option "Only relevant pull requests"; on until the database answers, as when never saved.
  const [relevantPrsOnly, setRelevantPrsOnly] = useState(true);
  const [personas, setPersonas] = useState<Persona[] | null>(null);
  const [view, setView] = useState<View | null>(saved.view);
  // The assistant's tmux session once opened, kept mounted while hidden; shown until a project is selected.
  const [assistant, setAssistant] = useState<string | null>(null);
  const [assistantShown, setAssistantShown] = useState(false);
  const [assistantError, setAssistantError] = useState<string | null>(null);
  // Its terminal instead of its conversation, to answer a question there.
  const [assistantTerminal, setAssistantTerminal] = useState(false);
  useEffect(() => {
    if (selectedId) setAssistantShown(false);
  }, [selectedId]);
  // For the wait in followTeleport, which outlives the render that started it.
  const viewNow = useRef(view);
  viewNow.current = view;
  const newFocus = useRefocus();
  // The phone layout's drawer. Opening it pushes a history entry, so the phone's Back pops it and closing pops it too.
  // It starts open when there is no session to show, so the phone does not open on an empty screen.
  const [navOpen, setNavOpen] = useState(() => phoneLayout.matches && !saved.view);
  const contextId = selectedId;
  const sidebarRef = useRef<HTMLElement>(null);
  const navButtonRef = useRef<HTMLButtonElement>(null);
  const navWasOpen = useRef(false);
  // On the phone each page shown (project and view) is a history entry { i, page, nav? }, so Back shows the one before.
  // i is the entry's place in the stack, telling a step back from a step forward.
  const page = { project: selectedId, view };
  const pageNow = useRef(page);
  pageNow.current = page;
  const navNow = useRef(navOpen);
  navNow.current = navOpen;
  // The queue drawer of narrow windows, from the right; a history entry like the sidebar drawer's, so Back closes it.
  const [queueOpen, setQueueOpen] = useState(false);
  const [queueAdded, setQueueAdded] = useState(0);
  // Desktop widths of the sidebar and the queue, dragged by their edges; a queue dragged under QUEUE_BREAKS.hide closes (width 0).
  const [sidebarWidth, setSidebarWidth] = useState(() => Number(localStorage.getItem("sidebarWidth")) || 260);
  const [queueWidth, setQueueWidth] = useState(() => Number(localStorage.getItem("queueWidth") ?? 500));
  useEffect(() => localStorage.setItem("sidebarWidth", String(sidebarWidth)), [sidebarWidth]);
  useEffect(() => localStorage.setItem("queueWidth", String(queueWidth)), [queueWidth]);
  const queueNow = useRef(queueOpen);
  queueNow.current = queueOpen;
  const entry = useRef(0);
  const undoing = useRef(false);
  const samePage = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
  // A selection cleared (its project archived or deleted) replaces the entry, so Back does not return to a gone project.
  const recordPage = () =>
    pageNow.current.project === null
      ? history.replaceState({ ...history.state, page: pageNow.current }, "")
      : history.pushState({ i: ++entry.current, page: pageNow.current }, "");
  useEffect(() => {
    // The saved selection wins over the entry's own page after a reload; they differ only if the selection changed meanwhile.
    // Not again when the drawer's entry is already there: after a reload, or React's second development mount.
    const nav = navOpen && history.state?.nav;
    entry.current = history.state?.i ?? 0;
    history.replaceState(nav ? { i: entry.current, page, nav } : { i: entry.current, page }, "");
    if (navOpen && !nav) history.pushState({ i: ++entry.current, page, nav: true }, "");
    const back = (e: PopStateEvent) => {
      const s = e.state;
      if (undoing.current) return void (undoing.current = false);
      // Back with a dialog or a menu open closes it as Escape would and steps forward again, so the page behind stays.
      const shut = document.querySelector("dialog[open]") ?? document.querySelector('[role="menu"]');
      if (shut && typeof s?.i === "number" && s.i !== entry.current) {
        undoing.current = true;
        history.go(entry.current - s.i);
        if (!(shut instanceof HTMLDialogElement)) shut.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
        else if (shut.dispatchEvent(new Event("cancel", { cancelable: true }))) shut.close();
        return;
      }
      entry.current = s?.i ?? 0;
      if (queueNow.current) {
        queueNow.current = false;
        setQueueOpen(false);
        return;
      }
      if (navNow.current) {
        // The drawer's entry is gone (Back, the backdrop, or a row chosen in it): a new page takes its place.
        navNow.current = false;
        setNavOpen(false);
        if (s?.page && !samePage(s.page, pageNow.current)) recordPage();
        return;
      }
      setNavOpen(!!s?.nav);
      // A page whose project or session has gone shows what a stale saved selection shows: the "Select…" placeholder.
      if (s?.page) (setSelectedId(s.page.project), setView(s.page.view));
    };
    window.addEventListener("popstate", back);
    return () => window.removeEventListener("popstate", back);
  }, []);
  useEffect(() => {
    // While the drawer is open its entry is on top; the change is recorded when the drawer closes (see above).
    if (!phoneLayout.matches || navNow.current || !history.state || samePage(history.state.page, page)) return;
    recordPage();
  }, [selectedId, view]);
  useEffect(() => {
    if (navOpen) sidebarRef.current?.focus();
    else if (navWasOpen.current) navButtonRef.current?.focus();
    navWasOpen.current = navOpen;
  }, [navOpen]);
  const openNav = () => {
    if (!phoneLayout.matches || navOpen) return;
    history.pushState({ i: ++entry.current, page, nav: true }, "");
    setNavOpen(true);
  };
  const closeNav = () => {
    if (navOpen) history.back();
  };
  const openQueue = () => {
    if (queueOpen) return;
    history.pushState({ i: ++entry.current, page }, "");
    setQueueOpen(true);
  };
  const closeQueue = () => {
    if (queueOpen) history.back();
  };
  useEffect(() => {
    if (queueOpen) document.getElementById("queue")?.focus();
  }, [queueOpen]);
  useEffect(() => {
    if (!queueOpen) return;
    // The window grown past the drawer's width puts the queue back in the layout: close the drawer and its entry.
    const grown = () => queueLayout.matches || history.back();
    // Capture, so an open dialog or menu is still in the page and takes Escape for itself.
    const escape = (e: globalThis.KeyboardEvent) =>
      e.key === "Escape" && !document.querySelector('dialog[open], [role="menu"]') && history.back();
    queueLayout.addEventListener("change", grown);
    window.addEventListener("keydown", escape, true);
    return () => (queueLayout.removeEventListener("change", grown), window.removeEventListener("keydown", escape, true));
  }, [queueOpen]);

  // The selected project's queue, loaded every 2 seconds, and the item whose brief the middle pane shows.
  const [queue, setQueue] = useState<QueueItem[]>([]);
  const [queueListError, setQueueListError] = useState<string | null>(null);
  const [queueError, setQueueError] = useState<string | null>(null);
  const [queueReload, setQueueReload] = useState(0);
  const [briefId, setBriefId] = useState<number | null>(null);
  // A working item's Brief button shows its brief instead of its worker's page.
  const [showBrief, setShowBrief] = useState(false);
  // Every project's queue items; those being worked on (`workers`) are listed in the Agents panel.
  const [allQueue, setAllQueue] = useState<QueueItem[]>([]);
  const workers = useMemo(() => allQueue.filter((i) => ["working", "checks", "talking"].includes(i.state)), [allQueue]);
  // The project higher in the list whose queue must empty before this one's starts, and its item count.
  const [queueAhead, setQueueAhead] = useState<[string, number] | null>(null);
  const [queuePaused, setQueuePaused] = useState(false);
  const [queueLimit, setQueueLimit] = useState<[number, number] | null>(null);
  const [newItemOpen, setNewItemOpen] = useState<"item" | "talk" | "action" | null>(null);
  const openNewItem = () => (setQueueError(null), setNewItemOpen("item"));
  const openTalk = () => (setQueueError(null), setNewItemOpen("talk"));
  const openAction = () => (setQueueError(null), setNewItemOpen("action"));
  const [deleteItem, setDeleteItem] = useState<QueueItem | null>(null);
  const [archiveTarget, setArchiveTarget] = useState<ArchiveTarget | null>(null);
  // The brief a queue item link in a terminal opens once its project is selected; otherwise a project or view change closes the brief.
  const briefNext = useRef<number | null>(null);
  // The page the Metrics view returns to when closed.
  const beforeMetrics = useRef<{ project: string | null; view: View | null } | null>(null);
  // Metrics hide the queue, unless a queue item or worker took the main pane meanwhile.
  const metricsShown = !!view?.metrics && briefId === null;
  useEffect(() => {
    setBriefId(briefNext.current);
    briefNext.current = null;
  }, [selectedId, view]);
  // Another project's pause must not show, even for a moment, before this project's state loads.
  useEffect(() => (setQueueError(null), setQueuePaused(false)), [contextId]);
  useEffect(() => {
    if (!contextId) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const load = () =>
      shown()
        .then(() =>
          Promise.all([
            poll<QueueItem[]>("list_queue", { project: contextId }),
            poll<[string, number] | null>("queue_ahead", { project: contextId }),
            poll<QueueItem[]>("list_all_queue"),
            poll<boolean>("queue_paused", { project: contextId }),
            poll<[number, number]>("queue_working_limit"),
          ]),
        )
        .then(
          ([q, a, w, p, l]) => !stopped && (setQueue(q), setQueueAhead(a), setAllQueue(w), setQueuePaused(p), setQueueLimit(l), setQueueListError(null)),
          (e) => !stopped && e !== UNREACHABLE && setQueueListError(`The queue could not be loaded: ${String(e)}`),
        )
        .then(() => void (!stopped && (timer = setTimeout(load, 2000))));
    load();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [contextId, queueReload]);
  const queueHere = queue.filter((i) => i.project_id === contextId);
  const briefItem = queueHere.find((i) => i.id === briefId);
  // The open worker, also when its project's queue is not loaded yet.
  const openWorker = showBrief ? undefined : workers.find((i) => i.id === briefId) ?? (briefItem && hasWorker(briefItem) ? briefItem : undefined);
  // A Claude Code dialog in the open worker's pane, such as a choice of model, which its transcript never holds.
  const workerPane = openWorker?.worker_pane;
  const [workerAsked, setWorkerAsked] = useState<Asked | null>(null);
  useEffect(() => {
    setWorkerAsked(null);
    if (!workerPane) return;
    let stopped = false;
    const load = () => invoke<Asked | null>("pane_dialog", { pane: workerPane }).then((a) => !stopped && setWorkerAsked(a), () => {});
    load();
    const timer = setInterval(load, 2000);
    return () => {
      stopped = true;
      clearInterval(timer);
    };
  }, [workerPane]);
  const projectWorkers = workers.filter((w) => w.project_id === selectedId);
  const workerRows: Worker[] = workers.filter((w) => w.project_id === contextId).map((w) => ({ ...w, label: itemTitle(w) }));
  // Runs a queue command, then loads the queue again; false, with the error shown, if it failed.
  const queueCall: QueueCall = async (cmd, args) => {
    try {
      await invoke(cmd, args);
      setQueueError(null);
      return true;
    } catch (e) {
      setQueueError(String(e));
      return false;
    } finally {
      setQueueReload((n) => n + 1);
    }
  };

  // Capture phase on the window, so the shortcut works inside a terminal and never reaches xterm.
  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "," && (isMac ? e.metaKey : e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        e.stopPropagation();
        if (!setupLockedRef.current) setSettingsOpen(true);
      }
      if (e.key.toLowerCase() === "f" && (isMac ? e.metaKey : e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        e.stopPropagation();
        setFindFocus((n) => n + 1);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  // The project whose saved view is being read; its view is not saved meanwhile, so an empty one does not overwrite it.
  const viewLoading = useRef<string | null>(saved.project);
  const selectedNow = useRef(selectedId);
  selectedNow.current = selectedId;
  useEffect(() => {
    try {
      localStorage.setItem(SELECTION_KEY, JSON.stringify({ project: selectedId, view }));
    } catch {}
    if (selectedId && viewLoading.current !== selectedId) invoke("save_project_state", { id: selectedId, state: { view } }).catch(() => {});
  }, [selectedId, view]);
  // Shows the view last open in project `id`, on any device. `over`: it replaces the current view, as at start-up;
  // otherwise it fills only an empty one, so a view the user opened while it loaded stays.
  const restoreView = (id: string, over = false) => {
    viewLoading.current = id;
    invoke<Record<string, unknown>>("get_project_state", { id })
      .then((s) => readView(s.view), () => null)
      .then((v) => {
        // Not when a tapped notification opened something since (viewLoading cleared).
        if (viewLoading.current !== id) return;
        viewLoading.current = null;
        if (selectedNow.current !== id) return;
        if (v) setView((cur) => (over ? v : cur ?? v));
      });
  };
  useEffect(() => {
    if (selectedId) restoreView(selectedId, true);
  }, []);

  useEffect(() => {
    invoke<Settings>("get_settings").then((s) => {
      setRelevantPrsOnly(s.relevant_prs_only);
      setPersonas(s.personas.personas);
    }, () => {});
    // The per-project ids of the "Only Relevant PRs" menu switch this setting replaced.
    try {
      localStorage.removeItem("worktreePrsOnly");
    } catch {}
  }, []);

  // Both fail only when the phone loses the Mac: the last lists stay, so the terminal on screen stays.
  const loadSessions = useCallback(
    () => {
      setSessionsFetches((n) => n + 1);
      return invoke<Session[]>("list_remote_sessions")
        .then((s) => {
          setSessions(s);
          noteCold(s);
        }, () => {})
        .finally(() => setSessionsDone((n) => n + 1));
    },
    [],
  );

  const loadTmux = useCallback(
    () => invoke<string[]>("tmux_sessions").then(setTmuxSessions, () => {}),
    [],
  );

  // Only the latest call's answer is shown, so a poll that answers after a change cannot put back the list from before it.
  // The poll's (quiet) keeps the last list and shows no error when the Mac cannot be reached.
  const loads = useRef(0);
  const load = useCallback((quiet = false) => {
    const n = ++loads.current;
    return invoke<Project[]>("list_projects", { includeArchived: true }).then(
      (p) => {
        if (n !== loads.current) return;
        setProjects(p);
        seedCollapsed(p.map((x) => x.id));
        setLoadError(null);
      },
      (e) => void (n === loads.current && !quiet && setLoadError(String(e))),
    );
  }, []);

  useEffect(() => void load(), [load]);

  // Copies the switch an older version kept in this window's storage into the database, once; on the phone that list
  // is the phone's own, so it is left alone. Each id leaves the list once saved, and the key goes when none is left.
  useEffect(() => {
    if (isRemote) return;
    const ids = readIds(PRODUCTION_QUALITY_KEY);
    if (!ids.length) return;
    let left = ids;
    Promise.allSettled(
      ids.map((id) =>
        invoke("set_project_production", { id, production: true }).then(() => {
          left = left.filter((x) => x !== id);
          try {
            if (left.length) localStorage.setItem(PRODUCTION_QUALITY_KEY, JSON.stringify(left));
            else localStorage.removeItem(PRODUCTION_QUALITY_KEY);
          } catch {}
        }),
      ),
    ).then(() => load());
  }, [load]);

  // Poll so the orb goes out when a linked session ends.
  useEffect(() => {
    let busy = false;
    // Skipped while the last one still waits: for the page to be shown again, or for a slow answer.
    const refresh = () => {
      if (busy) return;
      busy = true;
      shown()
        .then(() =>
          Promise.all([
            loadSessions(),
            loadTmux(),
            load(true),
          ]),
        )
        .finally(() => (busy = false));
    };
    refresh();
    const timer = setInterval(refresh, 5000);
    return () => clearInterval(timer);
  }, [loadSessions, loadTmux, load]);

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

  function toggleId(key: string, ids: string[], set: (ids: string[]) => void, id: string) {
    const next = ids.includes(id) ? ids.filter((x) => x !== id) : [...ids, id];
    set(next);
    try {
      localStorage.setItem(key, JSON.stringify(next));
    } catch {}
  }

  function stopCreating() {
    newFocus.arm();
    setCreating(false);
  }

  async function startCloud(p: Project, path: string, text: string): Promise<string | null> {
    try {
      const started = await invoke<{ name: string; teleport: boolean }>("start_cloud", { id: p.id, path, text });
      await Promise.all([load(), loadTmux()]);
      setSelectedId(p.id);
      setView({ session: `cloud:${started.name}` });
      setCloudNote(null);
      if (started.teleport) followTeleport(p, started.name, text, false);
      return null;
    } catch (e) {
      return String(e);
    }
  }

  // `claude --teleport` only runs in a checkout of the cloud session's repository and names it otherwise, so this
  // watches the terminal for that, then starts it again in the project's checkout, cloning the repository first if
  // there is none. It stops once the user shows something else or the session ends; a second refusal is shown, not retried.
  async function followTeleport(p: Project, name: string, text: string, again: boolean) {
    const key = `cloud:${name}`;
    // shortcut: 60 s, enough to answer Claude Code's trust prompt; watch longer if users take longer than that.
    for (let i = 0; i < 60; i++) {
      await new Promise((r) => setTimeout(r, 1000));
      if (viewNow.current?.session !== key) return;
      let found: [string, string] | null;
      try {
        found = await invoke<[string, string] | null>("teleport_repo", { name });
      } catch {
        return;
      }
      if (!found) continue;
      const [repo, line] = found;
      if (again) return setCloudNote({ id: p.id, message: line, error: true });
      try {
        let dir = await invoke<string | null>("repo_folder", { id: p.id, repo });
        if (!dir) {
          setCloudNote({ id: p.id, message: `Cloning ${repo} to open the cloud session in it…` });
          dir = await invoke<string>("clone_repo", { id: p.id, repo });
          const err = await addPath(p, dir);
          if (err) throw err;
        }
        if (viewNow.current?.session !== key) return setCloudNote(null);
        // Started before the first one ends, so its tmux name, and so its row, is never the first one's.
        const started = await invoke<{ name: string }>("start_cloud", { id: p.id, path: dir, text });
        await invoke("end_cloud", { id: p.id, name });
        await Promise.all([load(), loadTmux()]);
        setView({ session: `cloud:${started.name}` });
        setCloudNote(null);
        return followTeleport(p, started.name, text, true);
      } catch (e) {
        return setCloudNote({ id: p.id, message: `Could not open the cloud session in ${repo}: ${e}`, error: true });
      }
    }
  }

  async function addFolder(p: Project): Promise<string | null> {
    // The folder picker would open on the Mac's screen, so the phone lists the folders location instead.
    if (isRemote) return setDialog({ kind: "folder", id: p.id }), null;
    try {
      const path = await invoke<string | null>("pick_folder");
      return path ? await addPath(p, path) : null;
    } catch (e) {
      return String(e);
    }
  }

  async function addRepo(p: Project, repo: string): Promise<string | null> {
    try {
      return await addPath(p, await invoke<string>("clone_repo", { id: p.id, repo }));
    } catch (e) {
      return String(e);
    }
  }

  // Adds the folder to the project; a folder already there is left alone. Workers started from then on get it.
  async function addPath(p: Project, path: string): Promise<string | null> {
    await invoke<boolean>("add_folder", { id: p.id, path });
    await load();
    return null;
  }

  // Takes the folder off the project only; nothing on disk changes, and running workers keep it.
  async function removePath(p: Project, path: string): Promise<string | null> {
    try {
      const removed = await invoke<boolean>("remove_folder", { id: p.id, path });
      await load();
      if (!removed) return null;
      // A pull request or file of the folder open from the project's panel would stay on screen.
      setView((v) => (v?.session === "project" && v.cwd === path ? null : v));
      return null;
    } catch (e) {
      return String(e);
    }
  }

  function closeDialog() {
    setDialog(null);
    // The menu item that opened the dialog is gone, so focus goes back to the menu's button.
    document.getElementById(`actions-${dialog?.id}`)?.focus();
  }

  async function unarchive(id: string) {
    const message = await mutate("unarchive_project", { id });
    setUnarchiveError(message ? { id, message } : null);
  }

  // Clears the selection as Archive does, and drops the id from the menu switches' lists.
  async function deleteProject(id: string): Promise<string | null> {
    try {
      await invoke("delete_project", { id });
    } catch (e) {
      return String(e);
    }
    setDialog(null);
    setSelectedId((s) => (s === id ? null : s));
    if (showClosed.includes(id)) toggleId(SHOW_CLOSED_KEY, showClosed, setShowClosed, id);
    await load();
    return null;
  }

  const active = projects.filter((p) => !p.archived);
  const archived = projects.filter((p) => p.archived);

  // Dragging a project's name in the sidebar moves it; `to` is the index in `active` it goes in front of.
  const [drag, setDrag] = useState<{ id: string; to: number } | null>(null);
  // A touch starts the drag after a still press of 300 ms (`timer`, then `live`), so a finger can still scroll and tap.
  const dragStart = useRef<{ id: string; y: number; timer?: ReturnType<typeof setTimeout>; live?: boolean } | null>(null);
  const dragged = useRef(false);
  const projectList = useRef<HTMLUListElement>(null);
  // A pointer listener cannot stop the page scrolling under a finger; a non-passive touchmove can.
  useEffect(() => {
    const list = projectList.current;
    const hold = (e: TouchEvent) => void (dragStart.current?.live && e.preventDefault());
    list?.addEventListener("touchmove", hold, { passive: false });
    return () => list?.removeEventListener("touchmove", hold);
  }, []);
  const dragFrom = drag ? active.findIndex((p) => p.id === drag.id) : -1;
  const dragMoves = drag && drag.to !== dragFrom && drag.to !== dragFrom + 1;
  const dragClass = (i: number) =>
    !drag ? undefined
    : i === dragFrom ? "dragging"
    : dragMoves && i === drag.to ? "drop-before"
    : dragMoves && drag.to === active.length && i === active.length - 1 ? "drop-after"
    : undefined;
  function dropIndex(list: Element, y: number) {
    const i = [...list.children].findIndex((li) => {
      const r = li.getBoundingClientRect();
      return y < r.top + r.height / 2;
    });
    return i < 0 ? list.children.length : i;
  }
  function endDrag() {
    clearTimeout(dragStart.current?.timer);
    dragStart.current = null;
    setDrag(null);
  }
  function dropProject() {
    if (!drag || !dragMoves) return endDrag();
    const ids = active.map((p) => p.id);
    ids.splice(dragFrom, 1);
    ids.splice(drag.to > dragFrom ? drag.to - 1 : drag.to, 0, drag.id);
    loads.current++; // a list_projects answer already on its way holds the old order: ignore it
    setProjects((ps) => [...ids.map((id) => ps.find((p) => p.id === id)!), ...ps.filter((p) => p.archived)]);
    invoke("reorder_projects", { ids }).catch((e) => setLoadError(String(e))).finally(() => load());
    endDrag();
  }
  const selected = active.find((p) => p.id === selectedId);
  // The project the queue and the project buttons act on.
  const context = selected;
  // The setup-finished message stays until a project is picked or created.
  useEffect(() => setSetup((s) => (s?.done ? null : s)), [selectedId]);
  const dialogProject = active.find((p) => p.id === dialog?.id);
  // The project's own row first, then the sessions an older version started per folder while they run, then running
  // cloud sessions, then hand-linked running sessions. A row's tmux session matches the Claude session in it. A
  // session matched to a row is not listed again.
  function projectRows(p: Project): Row[] {
    const claimed = new Set<Session>();
    const claim = (match: (s: Session) => boolean) => {
      const session = sessions.find((s) => !claimed.has(s) && match(s));
      if (session) claimed.add(session);
      return session;
    };
    const live = (t: string | null) => (t && tmuxSessions.includes(t) ? t : null);
    const old = p.folders.flatMap((f): Row[] => {
      const alive = live(f.tmux_session);
      return alive ? [{ key: `old:${alive}`, old: f, session: claim((s) => s.tmuxSession === alive), tmux: alive, cwds: [f.path] }] : [];
    });
    const cloud = p.cloud_sessions
      .filter((c) => live(c.tmux_session))
      .map((c): Row => {
        const session = claim((s) => s.tmuxSession === c.tmux_session);
        return { key: `cloud:${c.tmux_session}`, cloud: c, session, tmux: c.tmux_session, cwds: session ? [session.cwd] : [] };
      });
    const own: Row = { key: "project", project: true, tmux: null, cwds: p.folders.map((f) => f.path) };
    const linked = sessions
      .flatMap((s): Row[] =>
        !claimed.has(s) && s.bridgeSessionId && p.session_ids.includes(s.bridgeSessionId)
          ? [{ key: s.bridgeSessionId, session: s, tmux: s.tmuxSession, cwds: [s.cwd] }]
          : [],
      );
    return [own, ...old, ...cloud, ...linked];
  }
  // What the project's red count counts: each asking session and agent, as the view that opens it, and each pull
  // request ready to merge.
  const waitingTargets = (p: Project) => {
    const rows = projectRows(p).flatMap((r) => (r.session ? [{ key: r.key, session: r.session }] : []));
    const agents = rows.flatMap((r) => r.session.agents);
    const cwds = [...new Set(projectRows(p).flatMap((r) => r.cwds))];
    const prs = cwds.flatMap((c) => {
      const list = (p.id === selectedId ? prCache.get(c) : undefined) ?? swept[c]?.prs ?? prCache.get(c) ?? [];
      const trees = worktreesOf[c] ?? swept[c]?.worktrees ?? [];
      // As SessionPanel's `relevant`, less "commented on", which the sweep does not fetch.
      const involved = (pr: PullRequest) => pr.involved !== false || trees.some((w) => w.branch === pr.headRefName);
      return list
        .filter((pr) => involved(pr) && readyToMerge(pr, agents, workers.filter((w) => w.project_id === p.id), c, trees))
        .map((pr): View => ({ session: "project", pr: pr.number, cwd: c }));
    });
    return {
      questions: rows.flatMap((r): View[] => [
        ...(r.session.asking ? [{ session: r.key }] : []),
        ...r.session.agents.filter((a) => a.asking && !a.closed).map((a) => ({ session: r.key, agent: a.name })),
      ]),
      prs,
    };
  };
  const waiting = (p: Project) => {
    const t = waitingTargets(p);
    return { questions: t.questions.length, prs: t.prs.length };
  };
  // The one thing a click on project `p` opens: its only red item when nothing is blue, or its only blue item (pull
  // request rows aside, as the blue count) when nothing is red; a view, or a queue item's id. Null for anything else.
  const soleTarget = (p: Project): View | number | null => {
    const t = waitingTargets(p);
    const red = [...t.questions, ...t.prs];
    const blue = [...unread(p)].filter((k) => !k.startsWith("pr\n"));
    if (red.length === 1 && !blue.length) return red[0];
    if (blue.length !== 1 || red.length) return null;
    const [kind, a, b] = blue[0].split("\n");
    return kind === "s" ? { session: a } : kind === "a" ? { session: a, agent: b } : Number(a);
  };
  // How far each thing that can turn blue has come (`unreadKey` → rank), by project: a session, agent or queue
  // worker is 1 once it stops working (it has replied), a queue item `itemRank`.
  const ranks = (p: Project): [string, number][] => [
    ...projectRows(p).flatMap((r) =>
      r.session
        ? [[unreadKey.session(r.key), r.session.working ? 0 : 1] as [string, number], ...r.session.agents.map((a): [string, number] => [unreadKey.agent(r.key, a.name), a.working ? 0 : 1])]
        : [],
    ),
    ...allQueue.filter((i) => i.project_id === p.id).map((i): [string, number] => [unreadKey.item(i.id), itemRank(i)]),
    ...workers.filter((i) => i.project_id === p.id).map((i): [string, number] => [unreadKey.worker(i.id), i.agent_working ? 0 : 1]),
  ];
  const allRanks = active.flatMap(ranks);
  // The rank the user last saw of each key, stored so what changed while the app was closed is still blue. A key seen
  // for the first time is taken as seen; a rank that falls (an agent working again) is too, so its next rise shows.
  // shortcut: keys of things gone from the lists stay stored; prune them if the stored list grows large.
  // Kept in the database's settings table, so the Mac's window and the phone agree; null until the first load answers,
  // so nothing is taken as seen for the first time before the stored ranks are known.
  const [seen, setSeen] = useState<Record<string, number> | null>(null);
  const [seenError, setSeenError] = useState<string | null>(null);
  // Bumped by each save, so a load that started before it cannot put back the ranks from before it.
  const seenSaves = useRef(0);
  // Read again every 5 s, so what another device opened stops being blue here too.
  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const load = () => {
      const n = seenSaves.current;
      shown()
        .then(() => invoke<Record<string, number> | null>("get_seen"))
        .then(
          (s) => {
            if (stopped || n !== seenSaves.current) return;
            const next = s ?? {};
            setSeen((old) => (old && JSON.stringify(old) === JSON.stringify(next) ? old : next));
            setSeenError((e) => (e?.startsWith("Could not load") ? null : e));
          },
          (e) => !stopped && e !== UNREACHABLE && setSeenError(`Could not load which items were already read: ${e}`),
        )
        .then(() => void (!stopped && (timer = setTimeout(load, 5000))));
    };
    load();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, []);
  // What is open now is seen as it changes: the selected session, agent or pull request, and the open queue item.
  const opened = new Set<string>();
  if (briefId !== null) opened.add(unreadKey.item(briefId)).add(unreadKey.worker(briefId));
  if (selectedId && view) {
    if (view.agent) opened.add(unreadKey.agent(view.session, view.agent));
    else if (view.pr !== undefined)
      allQueue.filter((i) => i.pr_number === view.pr && i.pr_folder === view.cwd).forEach((i) => opened.add(unreadKey.item(i.id)));
    else if (view.file === undefined && view.artifact === undefined) opened.add(unreadKey.session(view.session));
  }
  const ranksKey = JSON.stringify([allRanks, [...opened]]);
  useEffect(() => {
    if (!seen) return;
    const changed: Record<string, number> = {};
    for (const [k, r] of allRanks) if (seen[k] === undefined || r < seen[k] || (opened.has(k) && r !== seen[k])) changed[k] = r;
    if (!Object.keys(changed).length) return;
    seenSaves.current++;
    // Only the changed keys are sent; the back end merges them into the stored ranks.
    invoke("save_seen", { changed }).then(
      () => setSeenError(null),
      (e) => setSeenError(`Could not save which items were already read: ${e}`),
    );
    setSeen({ ...seen, ...changed });
  }, [ranksKey, seen]);
  const unread = (p: Project) => {
    const keys = new Set(ranks(p).flatMap(([k, r]) => (r > 0 && seen?.[k] !== undefined && r > seen[k] ? [k] : [])));
    // A queue item whose pull request is open marks that pull request's row too.
    for (const i of allQueue) if (i.state === "checks" && i.pr_folder && i.pr_number && keys.has(unreadKey.item(i.id))) keys.add(unreadKey.pr(i.pr_folder, i.pr_number));
    return keys;
  };
  // Every sidebar project's folders, checked one after another every 5 minutes, from when the
  // projects have loaded, for open pull requests (a Dependabot one, and those ready to merge); kept in memory.
  // The open project reads its session panel's own list instead, which it refreshes every 5 s.
  const sweepCwds = useRef<string[]>([]);
  sweepCwds.current = [...new Set(active.flatMap((p) => projectRows(p).flatMap((r) => r.cwds)))];
  const projectsLoaded = projects.length > 0;
  useEffect(() => {
    if (!projectsLoaded) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const sweep = async () => {
      for (const cwd of sweepCwds.current) {
        if (stopped) return;
        // A folder that is not a GitHub repository, or a failed call, counts as none.
        const found = await shown()
          .then(() => Promise.all([invoke<PullRequest[]>("swept_pull_requests", { cwd }), invoke<Repo>("git_repo", { cwd })]))
          .catch(() => null);
        setSwept(({ [cwd]: _, ...s }) => (found ? { ...s, [cwd]: { prs: found[0], worktrees: found[1].worktrees } } : s));
      }
      if (!stopped) timer = setTimeout(sweep, 5 * 60_000);
    };
    sweep();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [projectsLoaded]);
  // A tapped notification's target, once the projects have loaded: its project's queue, the pull request in the
  // project's checkout of its repository, or the queue worker that asked; only the project when that is not found,
  // nothing when the project is not.
  const [target, setTarget] = useState(readTarget);
  useEffect(() => {
    const changed = () => setTarget(readTarget());
    addEventListener(TARGET_EVENT, changed);
    return () => removeEventListener(TARGET_EVENT, changed);
  }, []);
  useEffect(() => {
    if (!target || !projectsLoaded) return;
    setTarget(null);
    const t = new URLSearchParams(target);
    const p = active.find((p) => p.id === t.get("project"));
    const pr = Number(t.get("pr"));
    const repo = t.get("repo") ?? "";
    const item = Number(t.get("item"));
    (async () => {
      if (p) {
        const cwd =
          Number.isSafeInteger(pr) && pr > 0 && /^[\w.-]+\/[\w.-]+$/.test(repo)
            ? await invoke<string | null>("checkout_folder", { paths: p.folders.map((f) => f.path), repo }).catch(() => null)
            : null;
        setSelectedId(p.id);
        if (Number.isSafeInteger(item) && item > 0) {
          // The worker's own terminal: the project's last view may be an agent with none to answer in. A view
          // still being restored would close it, so that restore is dropped.
          viewLoading.current = null;
          briefNext.current = item;
          setBriefId(item);
          setShowBrief(false);
          setView(null);
        } else {
          setView(cwd ? { session: "project", pr, cwd } : null);
          restoreView(p.id);
        }
        setAssistantShown(false);
        if (navNow.current) history.back();
      }
      // Not one that came in meanwhile.
      try {
        if (readTarget() === target) sessionStorage.removeItem(TARGET_KEY);
      } catch {}
    })();
  }, [target, projectsLoaded]);
  // One terminal per tmux session behind a row, opened as soon as it appears.
  const terminals = [...new Set(active.flatMap((p) => projectRows(p).flatMap((r) => (r.tmux ? [r.tmux] : []))))];
  const viewRow = selected && view ? projectRows(selected).find((r) => r.key === view.session) : undefined;
  const viewSession = viewRow?.session;
  // A link clicked in the shown terminal: a GitHub pull request opens in the pull request view when a folder of the
  // terminal's row, or else of its project, is a checkout of that repository; a queue item link opens the item's brief
  // in its project, nothing when the item is gone; anything else opens in the browser.
  function openQueueLink(url: string) {
    if (!url.startsWith(QUEUE_LINK)) return false;
    const id = url.slice(QUEUE_LINK.length).replace(/[/?#].*/, "");
    const item = allQueue.find((i) => String(i.id) === id);
    if (!item) {
      void openArchived(Number(id));
      return true;
    }
    setShowBrief(true);
    if (item.project_id === selectedId) setBriefId(item.id);
    else {
      briefNext.current = item.id;
      setSelectedId(item.project_id);
      setView(null);
    }
    return true;
  }
  // An item not in any live queue: its project's archive, opened on it; nothing when no project has it. The selected
  // project is searched first, since the page does not know which project an archived item belongs to.
  async function openArchived(id: number) {
    if (!Number.isSafeInteger(id)) return;
    const order = [...active].sort((a, b) => Number(b.id === selectedId) - Number(a.id === selectedId));
    for (const p of order) {
      const found = (await invoke<ArchivedItem[]>("list_archived_queue", { project: p.id, deleted: true }).catch(() => [])).find((i) => i.id === id);
      if (!found) continue;
      setArchiveTarget({ id, deleted: !!found.deleted });
      if (p.id !== selectedId) {
        setSelectedId(p.id);
        setView(null);
      }
      if (phoneLayout.matches) openQueue();
      return;
    }
  }
  // Queue item links clicked outside App (markdown, the setup terminal), through openLink.
  const queueLink = useRef(openQueueLink);
  queueLink.current = openQueueLink;
  useEffect(() => {
    const clicked = (e: Event) => queueLink.current((e as CustomEvent<string>).detail);
    addEventListener(QUEUE_LINK_EVENT, clicked);
    return () => removeEventListener(QUEUE_LINK_EVENT, clicked);
  }, []);
  async function openTerminalLink(url: string) {
    if (openQueueLink(url)) return;
    const pr = url.match(/^https:\/\/github\.com\/([\w.-]+\/[\w.-]+)\/pull\/(\d+)(?:[/?#]|$)/);
    if (pr && selected && viewRow) {
      const paths = [...viewRow.cwds, ...selected.folders.map((f) => f.path)];
      const cwd = await invoke<string | null>("checkout_folder", { paths, repo: pr[1] }).catch(() => null);
      if (cwd) return setView({ session: viewRow.key, pr: Number(pr[2]), cwd });
    }
    invoke("open_url", { url }).catch(() => {});
  }
  // Ignores a second click until the first is saved, so both cannot send the same value.
  const qualitySaving = useRef(new Set<string>());
  async function toggleQuality(p: Project) {
    if (qualitySaving.current.has(p.id)) return;
    qualitySaving.current.add(p.id);
    const production = !p.production;
    const err = await mutate("set_project_production", { id: p.id, production });
    qualitySaving.current.delete(p.id);
    // shortcut: workers already running keep the rules they started with; tell them if a mid-task switch matters.
    if (err) return setLoadError(err);
  }
  // Starts a conversation agent in its own tmux session, outside the queue, and opens its page; persona "actor" for Action.
  async function startConversation(p: Project, text: string, images: string[], model?: string, persona?: string) {
    try {
      const item = await invoke<QueueItem>("start_conversation", { project: p.id, text, images, model, persona });
      setQueueError(null);
      setAllQueue((w) => [...w, item]);
      setBriefId(item.id);
      setShowBrief(false);
      return true;
    } catch (e) {
      setQueueError(String(e));
      return false;
    }
  }
  // The tmux session shown below an agent's tab bar (its Terminal tab); null shows the transcript.
  const [paneTerminal, setPaneTerminal] = useState<string | null>(null);
  useEffect(() => setPaneTerminal(null), [view, briefId, showBrief, selectedId]);
  const showPane = async (pane: string) => setPaneTerminal(await invoke<string>("show_pane", { pane }));
  // An agent's page: its transcript, or only its tab bar above its terminal (shown in .panes below).
  const agentPage = (log: ReactNode) => <div className={paneTerminal ? "pane bar-only" : "pane"}>{log}</div>;
  const viewAgent = view?.agent === undefined ? undefined : viewSession?.agents.find((a) => a.name === view.agent);
  // The project menu's Add items, shared with the buttons shown for an empty project.
  function adds(p: Project) {
    return {
      onAddFolder: () => addFolder(p),
      onAddRepo: () => setDialog({ kind: "repo", id: p.id }),
      onConnect: () => {
        loadSessions();
        setDialog({ kind: "connect", id: p.id });
      },
      onAddCloud: () => setDialog({ kind: "cloud", id: p.id }),
    };
  }

  async function openAssistant() {
    setSelectedId(null);
    setView(null);
    setAssistantShown(true);
    setAssistantTerminal(false);
    setAssistantError(null);
    closeNav();
    try {
      setAssistant(await invoke<string>("start_assistant"));
    } catch (e) {
      setAssistantError(String(e));
    }
  }

  function paneContent() {
    // A working item shows its worker's page instead of its brief; an open brief switches when the worker starts.
    if (openWorker?.worker_session_id)
      return agentPage(
        <LogView
          key={`worker-${openWorker.id}`}
          sessionId={openWorker.worker_session_id}
          transcript={openWorker.worker_session_id}
          agent={{ name: itemTitle(openWorker), working: openWorker.agent_working, pane: openWorker.worker_pane, persona: openWorker.persona, model: openWorker.model, tokens: openWorker.agent_tokens, asked: openWorker.agent_asked ?? workerAsked }}
          conversation={openWorker.state === "talking"}
          onTerminal={showPane}
          handoff={{ id: openWorker.id, kind: openWorker.agent_kind, folder: openWorker.agent_folder }}
          terminal={!!paneTerminal}
          onTranscript={() => setPaneTerminal(null)}
          itemId={openWorker.id}
          project={openWorker.project_id}
        />
      );
    if (briefId !== null)
      return briefItem ? (
        <BriefView
          key={briefItem.id}
          item={briefItem}
          error={queueError}
          personas={personas}
          projects={projects}
          call={queueCall}
          onDelete={() => (setQueueError(null), setDeleteItem(briefItem))}
          onMoved={() => setBriefId(null)}
          onPr={(pr, cwd) => (context && setSelectedId(context.id), setView({ session: "project", pr, cwd }))}
        />
      ) : (
        <p className="muted">This item is no longer in the queue.</p>
      );
    if (metricsShown && selected)
      return (
        <MetricsPane
          key={selected.id}
          project={selected}
          onClose={() => {
            const b = beforeMetrics.current;
            beforeMetrics.current = null;
            if (b) setSelectedId(b.project);
            setView(b ? b.view : { session: view!.session });
          }}
        />
      );
    // Nothing in it: no folder and no session running.
    if (selected && !selected.folders.length && projectRows(selected).every((r) => r.project)) {
      const a = adds(selected);
      const id = selected.id;
      return (
        <div className="start">
          <p className="muted">This project is empty. Add something to start:</p>
          <div>
            <button
              onClick={async () => {
                const message = await a.onAddFolder();
                setAddError(message ? { id, message } : null);
              }}
            >
              Add context…
            </button>
            <button onClick={a.onAddRepo}>Add repository…</button>
            <button onClick={a.onConnect}>Add Remote Control session…</button>
            <button onClick={a.onAddCloud}>Add Claude cloud session…</button>
          </div>
          {addError?.id === id && <p className="error">{addError.message}</p>}
        </div>
      );
    }
    if (!viewRow) return <p className="muted">Select a session or agent to show it here.</p>;
    // Only from the view that asked, so a late reply does not move a user who has gone elsewhere.
    const showTerminal = () =>
      setView((v) => (v && view && v.session === view.session && v.pr === view.pr && v.cwd === view.cwd && v.file === view.file ? { session: v.session } : v));
    if (view?.file !== undefined)
      return (
        <FileView
          key={`${viewRow.key}/${view.file}`}
          cwd={view.cwd ?? viewSession?.cwd ?? viewRow.cwds[0] ?? ""}
          path={view.file}
          name={view.label ?? view.file}
          project={selected!.id}
          tree={view.tree}
          onSent={showTerminal}
        />
      );
    if (view?.artifact !== undefined) return <ArtifactView url={view.artifact} />;
    if (view?.pr !== undefined)
      return view.cwd ? (
        <DiffView
          key={`${view.cwd}#${view.pr}`}
          project={selected!.id}
          cwd={view.cwd}
          number={view.pr}
          workers={projectWorkers}
          agents={viewSession?.agents ?? []}
          multi={viewRow.cwds.length > 1}
          onMerged={showTerminal}
          onSent={showTerminal}
          onAgent={(agent) => setView({ session: view.session, agent })}
          onWorker={(id) => {
            setBriefId(id);
            setShowBrief(false);
          }}
        />
      ) : (
        <p className="muted">This session is not running.</p>
      );
    if (!view?.agent) {
      if (viewRow.tmux) return null;
      return viewSession ? (
        <p className="muted">This session is not running inside tmux, so it cannot be shown here.</p>
      ) : (
        <p className="muted">This session is not running.</p>
      );
    }
    if (!viewSession) return <p className="muted">This agent is no longer listed.</p>;
    const key = `${viewSession.bridgeSessionId}/${view.agent}`;
    if (!viewAgent) return <p className="muted">This agent is no longer listed.</p>;
    if (viewAgent.transcript && viewSession.sessionId)
      return agentPage(<LogView key={key} sessionId={viewSession.sessionId} transcript={viewAgent.transcript} agent={viewAgent} onTerminal={showPane} terminal={!!paneTerminal} onTranscript={() => setPaneTerminal(null)} project={selected?.id} />);
    return (
      <p className="muted">
        {viewAgent.closed ? "This agent has closed and left no transcript." : "This agent's transcript was not found."}
      </p>
    );
  }

  return (
    <div
      className={["app", navOpen && "nav-open", queueOpen && "queue-open", queueWidth < QUEUE_BREAKS.hide && "queue-closed"].filter(Boolean).join(" ")}
      style={{ "--sidebar-w": `${sidebarWidth}px`, "--queue-w": `${queueWidth}px` } as CSSProperties}
    >
      <aside
        id="nav"
        className={setupLocked ? "sidebar setup-locked" : "sidebar"}
        ref={sidebarRef}
        tabIndex={-1}
        aria-label="Projects and sessions"
        onKeyDown={(e) => {
          // Fields, lists and menus in the drawer take Escape first (they preventDefault); a dialog closes itself.
          if (e.key === "Escape" && !e.defaultPrevented && !(e.target as Element).closest("dialog")) closeNav();
        }}
      >
        {/* While setup runs, all but the update check is inert: no clicks, no keyboard focus. */}
        <div className="sidebar-top" inert={setupLocked}>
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
            <>
              <button ref={newFocus.ref} className="new" onClick={() => setCreating(true)}>
                New project
              </button>
              <button title="Perform workspace actions, report bugs, ask for features." onClick={openAssistant}>
                Meta
              </button>
            </>
          )}
        </div>
        {loadError && <p className="error">{loadError}</p>}
        {collapsedFailed && <p className="error">{collapsedFailed}</p>}
        {seenError && <p className="error">{seenError}</p>}
        <ul
          ref={projectList}
          className="list"
          aria-label="Projects"
          inert={setupLocked}
          // Pointer events, not HTML drag and drop: Tauri's window takes drag events for dropped files.
          onPointerDown={(e) => {
            const li = (e.target as Element).closest(".row-main .name")?.closest("li.row[data-id]");
            if (e.button !== 0 || !li) return;
            const start: NonNullable<typeof dragStart.current> = { id: li.getAttribute("data-id")!, y: e.clientY };
            const list = e.currentTarget;
            const pointer = e.pointerId;
            if (e.pointerType !== "mouse")
              start.timer = setTimeout(() => {
                start.live = true;
                list.setPointerCapture(pointer);
                setDrag({ id: start.id, to: dropIndex(list, start.y) });
              }, 300);
            dragStart.current = start;
          }}
          onPointerMove={(e) => {
            const start = dragStart.current;
            if (start && !(e.buttons & 1)) return endDrag(); // released outside the list before the drag began
            if (!start || (!drag && Math.abs(e.clientY - start.y) < 5)) return;
            if (!drag && start.timer) return endDrag(); // a finger moved before the long press: it scrolls
            if (!drag) e.currentTarget.setPointerCapture(e.pointerId);
            setDrag({ id: start.id, to: dropIndex(e.currentTarget, e.clientY) });
          }}
          onPointerUp={() => {
            dragged.current = !!drag;
            setTimeout(() => (dragged.current = false));
            dropProject();
          }}
          onPointerCancel={endDrag}
          // The click that ends a drag does not open the project.
          onClickCapture={(e) => {
            if (dragged.current) e.stopPropagation();
          }}
          // Android's long press opens the project's menu; not while it drags the project.
          onContextMenuCapture={(e) => {
            if (dragStart.current?.live) (e.preventDefault(), e.stopPropagation());
          }}
        >
          {active.map((p, i) => (
            <ProjectRow
              key={p.id}
              dragClass={dragClass(i)}
              project={p}
              selected={p.id === context?.id}
              rows={projectRows(p)}
              waiting={waiting(p)}
              unread={unread(p)}
              onSelect={() => {
                // Selecting another project replaces the old one's page, brief and terminal with its own last view.
                if (p.id === selectedId) return;
                const target = soleTarget(p);
                setSelectedId(p.id);
                if (target === null) {
                  setView(null);
                  restoreView(p.id);
                  return;
                }
                // Not the project's last view: a restore still loading would replace the target.
                viewLoading.current = null;
                if (typeof target === "number") {
                  // The selection change closes the brief unless it is the next one.
                  briefNext.current = target;
                  setBriefId(target);
                  setShowBrief(false);
                  setView(null);
                } else {
                  setView(target);
                  if (target.pr === undefined) focusMessageBox();
                }
                closeNav();
              }}
              view={p.id === selectedId ? view : null}
              onPrs={onPrs}
              note={cloudNote?.id === p.id ? cloudNote : null}
              workers={p.id === context?.id ? workerRows : undefined}
              openWorker={briefId}
              onWorker={(id) => {
                setBriefId(id);
                setShowBrief(false);
                closeNav();
              }}
              onView={(v) => {
                setSelectedId(p.id);
                setView(v);
                closeNav();
              }}
              onRename={(name) => mutate("rename_project", { id: p.id, name })}
              onArchive={async () => {
                setDialog({ kind: "archive", id: p.id });
                return null;
              }}
              onDelete={() => setDialog({ kind: "delete", id: p.id })}
              {...adds(p)}
              onRemoveFolder={(path) => removePath(p, path)}
              onAddFile={() => setDialog({ kind: "file", id: p.id })}
              onRemoveFile={async (path) => {
                try {
                  await invoke("remove_important_file", { id: p.id, path });
                  await load();
                  return null;
                } catch (e) {
                  return String(e);
                }
              }}
              onSettings={() => setDialog({ kind: "settings", id: p.id })}
              onMetrics={() => {
                if (!view?.metrics) beforeMetrics.current = { project: selectedId, view };
                setSelectedId(p.id);
                setView({ session: view?.session ?? "project", metrics: true });
                closeNav();
              }}
              showClosed={showClosed.includes(p.id)}
              worktreePrsOnly={relevantPrsOnly}
              sessionsFetches={sessionsFetches}
              sessionsBusy={sessionsBusy}
              onToggleClosed={() => toggleId(SHOW_CLOSED_KEY, showClosed, setShowClosed, p.id)}
              onToggleAutomatic={() =>
                invoke("set_project_automatic", { id: p.id, on: !p.automatic }).then(
                  () => Promise.all([load(), loadTmux()]),
                  (e) => setLoadError(String(e)),
                )
              }
              productionQuality={p.production}
              accountTag={accountTag(p)}
            />
          ))}
        </ul>
        <section className="archived" inert={setupLocked}>
          <div className="archived-head">
            <button
              className="disclosure"
              aria-expanded={archivedOpen}
              aria-controls="archived-list"
              onClick={() => setArchivedOpen(!archivedOpen)}
            >
              Archived
            </button>
            {!isRemote && (
              <button className="pair-open" onClick={() => setPairOpen(true)}>
                <QrIcon /> Pair phone
              </button>
            )}
          </div>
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
        {pairOpen && <PairPhoneDialog onClose={() => setPairOpen(false)} />}
        <button className="settings-open" inert={setupLocked} onClick={() => setSettingsOpen(true)}>
          Settings <kbd>{SETTINGS_SHORTCUT}</kbd>
        </button>
        {settingsOpen && (
          <SettingsDialog onClose={() => setSettingsOpen(false)} onSaved={(s) => {
              setRelevantPrsOnly(s.relevant_prs_only);
              setPersonas(s.personas.personas);
            }} />
        )}
        <AccountUsageRows />
        {!isRemote && <HandsOnTime />}
        {!isRemote && <BreakAlert />}
        <Updates />
      </aside>
      <ResizeHandle label="Sidebar width" side="left" value={sidebarWidth} min={260} max={520} set={setSidebarWidth} />
      {navOpen && <div className="nav-backdrop" onClick={closeNav} />}
      <main className="main">
        <div className="main-bar">
          <button
            ref={navButtonRef}
            className="nav-open-button"
            aria-label="Projects and sessions"
            aria-controls="nav"
            aria-expanded={navOpen}
            onClick={openNav}
          >
            ☰
          </button>
          <h1 className="main-title">
            {view && viewRow && (
              <span className="muted">
                {view.label ??
                  view.agent ??
                  (view.pr !== undefined ? `Pull request #${view.pr}` : viewSession?.name ?? "Session")}
              </span>
            )}
          </h1>
          {context && !setupLocked && (
            <>
              <button className="bar-new" aria-label="New item" title="New item" onClick={openNewItem}>
                <PlusIcon />
              </button>
              <button className="bar-talk" aria-label="New research" title="New research" onClick={openTalk}>
                <TalkIcon />
              </button>
              <AskMenu production={context.production} onToggleProduction={() => toggleQuality(context)} />
            </>
          )}
          {context && !setupLocked && !metricsShown && (
            <button className="queue-open-button" aria-label={`Queue of ${context.name}`} aria-controls="queue" aria-expanded={queueOpen} onClick={() => (queueLayout.matches ? openQueue() : setQueueWidth(500))}>
              <QueueIcon />
              {context.queue > 0 && <span className="queue-count">{context.queue}</span>}
            </button>
          )}
        </div>
        {dialog?.kind === "connect" && dialogProject && (
          <ConnectDialog
            sessions={sessions.filter((s): s is Session & { bridgeSessionId: string } => !!s.bridgeSessionId)}
            linked={dialogProject.session_ids}
            onToggle={(sessionId, connected) =>
              mutate("set_project_session", { id: dialogProject.id, sessionId, connected })
            }
            onClose={closeDialog}
          />
        )}
        <ColdDialog />
        <SecretDialog />
        {isRemote && <PhoneWelcome />}
        {dialog?.kind === "repo" && dialogProject && (
          <RepoDialog onAdd={(repo) => addRepo(dialogProject, repo)} onClose={closeDialog} />
        )}
        {dialog?.kind === "folder" && dialogProject && (
          <FolderDialog
            folders={dialogProject.folders}
            onAdd={async (path) => {
              try {
                return await addPath(dialogProject, path);
              } catch (e) {
                return String(e);
              }
            }}
            onClose={closeDialog}
          />
        )}
        {dialog?.kind === "file" && dialogProject && (
          <FileDialog
            project={dialogProject}
            onAdd={async (path) => {
              try {
                await invoke("add_important_file", { id: dialogProject.id, path });
                await load();
                return null;
              } catch (e) {
                return String(e);
              }
            }}
            onClose={closeDialog}
          />
        )}
        {dialog?.kind === "cloud" && dialogProject && (
          <CloudDialog
            project={dialogProject.id}
            folders={dialogProject.folders}
            onStart={(path, text) => startCloud(dialogProject, path, text)}
            onClose={closeDialog}
          />
        )}
        {dialog?.kind === "delete" && dialogProject && (
          <DeleteDialog project={dialogProject} onDelete={() => deleteProject(dialogProject.id)} onClose={closeDialog} />
        )}
        {dialog?.kind === "archive" && dialogProject && (
          <ArchiveDialog
            project={dialogProject}
            onArchive={() =>
              mutate("archive_project", { id: dialogProject.id }, () => {
                setDialog(null);
                setSelectedId((s) => (s === dialogProject.id ? null : s));
              })
            }
            onClose={closeDialog}
          />
        )}
        {dialog?.kind === "settings" && dialogProject && (
          <ProjectSettingsDialog
            project={dialogProject}
            onAccount={async (account) => {
              await invoke("set_project_account", { id: dialogProject.id, account });
              await Promise.all([load(), loadTmux()]);
            }}
            onClose={closeDialog}
          />
        )}
        {context && !setupLocked && (
          <AskControls
            name={context.name}
            onTalk={openTalk}
            onAct={openAction}
            production={context.production}
            onToggleProduction={() => toggleQuality(context)}
          />
        )}
        {setup && !setup.done ? (
          <Setup check={setup.check} />
        ) : selected && !setup ? (
          paneContent()
        ) : assistantShown && !setup ? (
          <AssistantView session={assistant} error={assistantError} onRetry={openAssistant} terminal={assistantTerminal} onTerminal={setAssistantTerminal} />
        ) : (
          <div className="empty">
            <p>{setup ? "Setup is finished: Harness has everything it needs." : "No project selected."}</p>
            {setup?.check.restart && <p>Quit Harness (⌘Q) and open it again, so it can run what was just installed.</p>}
            <p className="muted">
              Pick a project from the sidebar, or use <strong>New project</strong> to create one.
            </p>
          </div>
        )}
        {/* Inert under an open drawer, so a terminal cannot take focus (and open the keyboard) behind it. */}
        <div className="panes" inert={(queueOpen && queueLayout.matches) || (navOpen && phoneLayout.matches)}>
          {assistant && (
            <SessionTerminal key={`assistant:${assistant}`} tmuxSession={assistant} shown={assistantShown && assistantTerminal && !setup} onLink={openTerminalLink} />
          )}
          {terminals.map((t) => (
            <SessionTerminal key={t} tmuxSession={t} shown={!setup && (paneTerminal ? paneTerminal === t : briefId === null && viewRow?.tmux === t && !view?.agent && view?.pr === undefined && view?.file === undefined && view?.artifact === undefined && !view?.metrics)} onLink={openTerminalLink} />
          ))}
          {/* A queue worker or conversation runs in a tmux session of its own, which no row attaches. */}
          {paneTerminal && !terminals.includes(paneTerminal) && (
            <SessionTerminal key={`pane:${paneTerminal}`} tmuxSession={paneTerminal} shown={!setup} onLink={openTerminalLink} />
          )}
        </div>
      </main>
      {context && !setup && !metricsShown && (
        <>
          {queueOpen && <div className="queue-backdrop" onClick={closeQueue} />}
          {/* min 1, not 0: the handle stays mounted while a drag hides the queue, so the drag can widen it again. */}
          {queueWidth > 0 && (
            <ResizeHandle label="Queue width" side="right" value={queueWidth} min={1} max={750} set={setQueueWidth} done={() => setQueueWidth((w) => (w < QUEUE_BREAKS.hide ? 0 : w))} />
          )}
          <QueueColumn
            project={context.id}
            name={context.name}
            items={queueHere}
            error={queueError ?? queueListError}
            personas={personas}
            phone={phoneLayout.matches}
            width={queueLayout.matches ? null : queueWidth}
            open={briefId}
            ahead={queueAhead}
            paused={queuePaused}
            limit={queueLimit}
            call={queueCall}
            added={queueAdded}
            onOpen={(id, brief = false) => {
              setBriefId(id);
              setShowBrief(brief);
              closeQueue();
            }}
            onDelete={(item) => (setQueueError(null), setDeleteItem(item))}
            onPr={(pr, cwd) => (setSelectedId(context.id), setView({ session: "project", pr, cwd }), closeQueue())}
            unread={unread(context)}
            target={archiveTarget}
            onTargetShown={() => setArchiveTarget(null)}
            onNewItem={openNewItem}
          />
        </>
      )}
      {context && newItemOpen && (
        <NewItemDialog
          key={newItemOpen}
          project={context.id}
          name={context.name}
          talk={newItemOpen === "talk"}
          act={newItemOpen === "action"}
          error={queueError}
          onAdd={async (text, images, model) => {
            if (newItemOpen === "talk") return startConversation(context, text, images, model);
            if (newItemOpen === "action") return startConversation(context, text, images, model, "actor");
            const ok = await queueCall("add_queue_item", { project: context.id, text, images });
            if (ok) {
              if (queueLayout.matches) openQueue();
              setQueueAdded((n) => n + 1);
            }
            return ok;
          }}
          onClose={() => setNewItemOpen(null)}
        />
      )}
      {deleteItem && (
        <DeleteItemDialog
          item={deleteItem}
          error={queueError}
          onDelete={async () => {
            const ok = await queueCall("delete_queue_item", { id: deleteItem.id });
            if (ok && briefId === deleteItem.id) setBriefId(null);
            return ok;
          }}
          onClose={() => setDeleteItem(null)}
        />
      )}
      {findFocus > 0 && <FindBar focus={findFocus} onClose={() => setFindFocus(0)} />}
    </div>
  );
}
