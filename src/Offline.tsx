import { useEffect, useRef, useState, useSyncExternalStore, type MouseEvent, type ReactNode } from "react";
import { copyText } from "./clipboard";
import { clearLog, connectionLog, lines, logText, summary } from "./connlog";
import { checkConnection, connection } from "./transport";

// Covers the phone's app while the Mac cannot be reached (see checkConnection). A modal dialog, so it sits above the
// app's own dialogs, the drawer and the terminals, and everything under it is inert. It never closes: the page
// reloads when the Mac answers again.
export default function Offline() {
  const reachable = useSyncExternalStore(connection.subscribe, connection.reachable);
  const dialog = useRef<HTMLDialogElement>(null);
  const [trying, setTrying] = useState(false);

  useEffect(() => {
    if (!reachable) dialog.current?.showModal();
  }, [reachable]);

  if (reachable) return null;
  const tryNow = () => {
    setTrying(true);
    checkConnection("Try now").finally(() => setTrying(false));
  };
  // Same text as the offline page in public/sw.js, which cannot import it: change both.
  return (
    <dialog
      ref={dialog}
      className="offline"
      role="alertdialog"
      aria-labelledby="offline-title"
      aria-describedby="offline-text"
      onCancel={(e) => e.preventDefault()}
      // Escape or the back gesture can still close it when the page has had no tap since: open it again.
      onClose={(e) => e.currentTarget.showModal()}
    >
      <h1 id="offline-title">Can't connect to Harness</h1>
      <div id="offline-text">
        <p>Check that:</p>
        <ul>
          <li>Tailscale is connected on this phone.</li>
          <li>Your laptop is on and connected.</li>
          <li>Harness is running on your laptop.</li>
        </ul>
      </div>
      <p className="muted">Trying again every 5 seconds…</p>
      <button onClick={tryNow} disabled={trying}>
        {trying ? "Trying…" : "Try now"}
      </button>
      <details className="connection-details" open>
        <summary>Why?</summary>
        <ConnectionLog />
      </details>
    </dialog>
  );
}

// The phone's 2-pixel line at the top: green while the Mac answers, red from the first sign it may not (see
// connection.trouble). A popover, so it sits in the top layer above the drawer and dialogs; raised again whenever a
// dialog opens, as the last one shown is on top. Without popovers (iOS 16 and older) it is a plain fixed element,
// above the page and below modal dialogs.
export function ConnectionBar() {
  const trouble = useSyncExternalStore(connection.subscribe, connection.trouble);
  const bar = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!("showPopover" in HTMLElement.prototype)) return;
    const raise = () => {
      const b = bar.current!;
      if (b.matches(":popover-open")) b.hidePopover();
      b.showPopover();
    };
    raise();
    const observer = new MutationObserver(raise);
    observer.observe(document.body, { subtree: true, attributeFilter: ["open"] });
    return () => observer.disconnect();
  }, []);
  return (
    <>
      <div ref={bar} popover="manual" className={trouble ? "connection-bar trouble" : "connection-bar"} aria-hidden="true" />
      <span role="status" className="sr-only">
        {trouble ? "Connection lost, trying again" : "Connected"}
      </span>
    </>
  );
}

// What src/connlog.ts recorded: a summary, the entries newest first, and a Copy button for a bug report.
function ConnectionLog({ children }: { children?: ReactNode }) {
  useSyncExternalStore(connectionLog.subscribe, connectionLog.entries);
  const [copied, setCopied] = useState<string | null>(null);
  async function copy(e: MouseEvent<HTMLButtonElement>) {
    const ok = await copyText(logText(), e.currentTarget.closest("dialog") ?? document.body);
    setCopied(ok ? "Copied" : "Could not copy the log.");
    setTimeout(() => setCopied(null), 2000);
  }
  return (
    <div className="connection-log">
      <div className="settings-row">
        <button className="close" onClick={copy}>
          Copy
        </button>
        {children}
        <span role="status" className="muted">
          {copied}
        </span>
      </div>
      <p>{summary()}</p>
      <pre tabIndex={0} aria-label="Connection log entries, newest first">
        {lines().join("\n") || "Nothing recorded yet."}
      </pre>
    </div>
  );
}

// Opened from the phone's navigation drawer, to read or copy the log once the Mac answers again.
export function ConnectionLogDialog({ onClose }: { onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  // Focus goes back here on close, as in SettingsForm.
  const [before] = useState(() => document.activeElement as HTMLElement | null);
  useEffect(() => {
    dialog.current?.showModal();
    return () => before?.focus();
  }, [before]);
  return (
    <dialog ref={dialog} className="connect connection-log-dialog" aria-labelledby="connection-log-title" onClose={onClose}>
      <h2 id="connection-log-title">Connection log</h2>
      <ConnectionLog>
        <button className="close" onClick={clearLog}>
          Clear
        </button>
      </ConnectionLog>
      <div className="settings-row settings-actions">
        <button className="close" onClick={() => dialog.current?.close()}>
          Close
        </button>
      </div>
    </dialog>
  );
}
