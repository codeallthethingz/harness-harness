import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { invoke } from "./transport";
import { copyText } from "./clipboard";
import { CopyIcon } from "./CopyIcon";
import { usePoll } from "./util";
import { highlight, lowlight, Markdown } from "./markdown";
import { RequestDialog } from "./diff";

export type DirEntry = { name: string; path: string; dir: boolean };

// `s` with `key` added, or taken out if it was there.
export function toggled(s: Set<string>, key: string) {
  const next = new Set(s);
  if (!next.delete(key)) next.add(key);
  return next;
}

// The files and folders in `dir` (none for null), from browse_files: null while loading, or the error message.
export function useDir(id: string, dir: string | null) {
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
export function FileTree({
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

// The artifact webview's calls, one at a time, so a hide never lands after the show that followed it.
let artifactCalls: Promise<unknown> = Promise.resolve();
function artifactCall(cmd: string, args: Record<string, unknown>) {
  const call = artifactCalls.then(() => invoke(cmd, args));
  artifactCalls = call.catch(() => {});
  return call;
}

// An artifact's claude.ai page: a native webview (see open_artifact in main.rs) laid over this placeholder. It draws
// above all HTML, so it hides while a dialog or menu is open, and when the view changes.
export function ArtifactView({ url }: { url: string }) {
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

export function FileView({ cwd, path, name, project, tree, onSent }: { cwd: string; path: string; name: string; project: string; tree?: boolean; onSent: () => void }) {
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

