import { StrictMode, useSyncExternalStore } from "react";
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

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Root />
    {isRemote && (
      <>
        <ConnectionBar />
        <Offline />
      </>
    )}
  </StrictMode>,
);
