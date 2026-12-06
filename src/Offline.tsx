import { useEffect, useRef, useState, useSyncExternalStore } from "react";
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
    checkConnection().finally(() => setTrying(false));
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
    </dialog>
  );
}
