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
