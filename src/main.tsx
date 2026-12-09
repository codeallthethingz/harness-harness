import { Component, type ErrorInfo, type ReactNode, StrictMode, useSyncExternalStore } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import Offline, { ConnectionBar } from "./Offline";
import { connection, isRemote } from "./transport";
import "./styles.css";

// Reload the window on every hot update instead of swapping modules in place: App.tsx keeps state in
// module-level variables, and a swap left the screen reading a fresh copy while the polling kept the old one.
// The promise never settles, so Vite waits and never applies the swap before the page unloads.
if (import.meta.hot) import.meta.hot.on("vite:beforeUpdate", () => (location.reload(), new Promise<void>(() => {})));

// A click or tap on the dimmed area outside an open dialog closes it as Escape does, so a dialog that blocks
// Escape (by cancelling its `cancel` event) blocks this too. The press must start there as well as end there,
// so a text selection dragged out of a field does not close the dialog. The `closedby="any"` attribute would do
// this, but Safari, and so the Mac app's window, does not support it.
const backdrop = (e: MouseEvent) => {
  const d = e.target;
  if (!(d instanceof HTMLDialogElement) || !d.open) return null;
  const r = d.getBoundingClientRect();
  const inside = e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom;
  return inside ? null : d;
};
let pressed: HTMLDialogElement | null = null;
document.addEventListener("pointerdown", (e) => (pressed = backdrop(e)));
document.addEventListener("click", (e) => {
  const d = backdrop(e);
  if (d && d === pressed && d.dispatchEvent(new Event("cancel", { cancelable: true }))) d.close();
  pressed = null;
});

// Cmd/Ctrl+Enter presses the main button (marked `data-primary`) of the topmost open dialog. Capture phase, so a
// field's own Cmd+Enter inside the dialog does not fire as well. With no dialog open, the event goes on untouched.
window.addEventListener(
  "keydown",
  (e) => {
    if (e.key !== "Enter" || !(e.metaKey || e.ctrlKey) || e.isComposing) return;
    const button = [...document.querySelectorAll("dialog:modal")].pop()?.querySelector<HTMLButtonElement>("[data-primary]");
    if (!button) return;
    e.preventDefault();
    e.stopPropagation();
    if (!button.disabled) button.click();
  },
  true,
);

// On a phone, in place of the app while the Mac's first-start setup is not finished: the Mac refuses the phone until then.
function Root() {
  const settingUp = useSyncExternalStore(connection.subscribe, connection.settingUp);
  if (!settingUp) return <App />;
  return (
    <main className="offline">
      <h1>Finish setting up Harness on the Mac</h1>
      <p>Harness on the Mac is still being set up. This page opens by itself when that is done.</p>
    </main>
  );
}

// An exception while drawing would otherwise leave an empty window with no word of what went wrong.
class Crash extends Component<{ children: ReactNode }, { error?: Error; stack?: string }> {
  state: { error?: Error; stack?: string } = {};
  static getDerivedStateFromError(error: Error) {
    return { error };
  }
  componentDidCatch(_: Error, info: ErrorInfo) {
    this.setState({ stack: info.componentStack ?? undefined });
  }
  render() {
    const { error, stack } = this.state;
    if (!error) return this.props.children;
    return (
      <main className="offline">
        <h1>Harness stopped showing this window</h1>
        <p>Something went wrong while drawing the page. Reload to try again; copy the text below if you report it.</p>
        <pre style={{ userSelect: "text", whiteSpace: "pre-wrap", textAlign: "left" }}>{`${error.message}\n${stack ?? ""}`}</pre>
        <button onClick={() => location.reload()}>Reload</button>
      </main>
    );
  }
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Crash>
      <Root />
    </Crash>
    {isRemote && (
      <>
        <ConnectionBar />
        <Offline />
      </>
    )}
  </StrictMode>,
);
