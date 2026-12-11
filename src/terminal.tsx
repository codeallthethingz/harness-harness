import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "./transport";
import { Terminal, type ILinkProvider, type ITerminalOptions } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { ImageIcon } from "./icons";
import { MAX_IMAGES, saveImage, sendableImage } from "./images";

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

export { SessionTerminal };
