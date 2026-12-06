import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import Offline from "./Offline";
import { isRemote } from "./transport";
import "./styles.css";

// Reload the window on every hot update instead of swapping modules in place: App.tsx keeps state in
// module-level variables, and a swap left the screen reading a fresh copy while the polling kept the old one.
// The promise never settles, so Vite waits and never applies the swap before the page unloads.
if (import.meta.hot) import.meta.hot.on("vite:beforeUpdate", () => (location.reload(), new Promise<void>(() => {})));

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
    {isRemote && <Offline />}
  </StrictMode>,
);
