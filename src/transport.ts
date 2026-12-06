// The one way the UI reaches the back end. In the desktop app that is Tauri. In a browser (a phone over Tailscale,
// see src-tauri/src/remote.rs) it is the server the page came from; the pairing page has already stored the token in
// a cookie the browser sends with every request.
import { Channel as TauriChannel, invoke as tauriInvoke } from "@tauri-apps/api/core";

export const isRemote = !("__TAURI_INTERNALS__" in window);

// A phone already paired that opens the pairing link (the Pair phone dialog's QR code) gets the app, not the pairing page, so the
// token is still in the address; take it out, so it is not left in the address bar, history or a bookmark.
if (isRemote && /^#[0-9a-f]{32}$/.test(location.hash)) history.replaceState(null, "", location.pathname + location.search);

const UNREACHABLE = "Cannot reach the Mac. Check that Tailscale is on, on this phone and on the Mac, and that Harness is open there.";

// Holds what the terminal socket receives; same shape as Tauri's Channel for the code that uses it.
class RemoteChannel<T> {
  onmessage: (message: T) => void = () => {};
}

export const Channel = (isRemote ? RemoteChannel : TauriChannel) as typeof TauriChannel;

// Over plain HTTP the page is not a secure context, where crypto.randomUUID does not exist; getRandomValues does.
if (isRemote && !("randomUUID" in crypto)) {
  (crypto as { randomUUID: () => string }).randomUUID = () =>
    "10000000-1000-4000-8000-100000000000".replace(/[018]/g, (c) =>
      (+c ^ (crypto.getRandomValues(new Uint8Array(1))[0] & (15 >> (+c / 4)))).toString(16),
    );
}

// Whether the Mac answered the last connection check; src/Offline.tsx covers the app while it did not.
let reachable = true;
// A terminal socket that had been open a while dropped: the page reloads to reopen it once the Mac answers.
let stale = false;
// The Mac answered 423: its first-start setup is not finished (remote.rs). src/main.tsx shows a message in place of the app.
let settingUp = false;
const listeners = new Set<() => void>();
export const connection = {
  reachable: () => reachable,
  settingUp: () => settingUp,
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => void listeners.delete(listener);
  },
};

// /sw.js, because only Harness itself serves it, and only with the pairing cookie: 200 means the Mac's app answered,
// 401 that this phone is no longer paired. Tailscale's error page (5xx), a network error or no answer within 4 seconds
// is a failure. The Mac cannot be reached once checks have failed without a break for 6 seconds; until then they are
// retried every 2 seconds, as a phone's network can stop for a few seconds when it wakes. The offline page in
// public/sw.js makes the same request.
let checking: Promise<void> | null = null;
// When the current run of failed checks began, and when the last one failed; 0 after a success.
let failingSince = 0;
let lastFailure = 0;
let retry: ReturnType<typeof setTimeout> | undefined;
// Commands still waiting for an answer. The browser opens only 6 connections to the Mac, and the app polls every
// second; when the Mac stops answering, unanswered commands hold all 6, so the check that would see it back waits
// behind them and times out. Losing the Mac cancels them; the page reloads when it is back, so none is retried.
const calls = new AbortController();
export function checkConnection(): Promise<void> {
  return (checking ??= (async () => {
    let up = false;
    try {
      const res = await fetch("/sw.js", { cache: "no-store", signal: AbortSignal.timeout(4000) });
      // The token was replaced: reloading brings up the pairing page, which says so.
      if (res.status === 401) return location.reload();
      up = res.ok;
    } catch {}
    checking = null;
    // Back after a failure: a reload reopens every terminal and refetches everything; the selection is saved.
    if (up && (!reachable || stale)) return location.reload();
    if (up) return void (lastFailure = 0);
    const now = Date.now();
    // Longer than a retry and a check: the phone slept or the page was hidden, so this run starts again.
    if (now - lastFailure > 10_000) failingSince = now;
    lastFailure = now;
    if (!reachable) return;
    if (now - failingSince < 6000) {
      clearTimeout(retry);
      retry = setTimeout(() => document.hidden || checkConnection(), 2000);
      return;
    }
    reachable = false;
    calls.abort();
    listeners.forEach((l) => l());
  })());
}

if (isRemote) {
  // Not while hidden, so a phone in a pocket does not wake its radio every 5 seconds; checked at once when shown.
  setInterval(() => document.hidden || checkConnection(), 5000);
  document.addEventListener("visibilitychange", () => document.hidden || checkConnection());
  window.addEventListener("online", () => checkConnection());
  // HTTPS only (it needs a secure context); lets the installed app open while the Mac is unreachable.
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
}

async function call<T>(cmd: string, args: Record<string, unknown>): Promise<T> {
  let res: Response;
  try {
    res = await fetch(`/call/${cmd}`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(args), signal: calls.signal });
  } catch {
    checkConnection();
    throw UNREACHABLE;
  }
  // Tailscale's error page when Harness is not running, or Harness's own 5xx: the check tells which.
  if (res.status >= 500) checkConnection();
  // The token was replaced: reloading brings up the pairing page, which says so.
  if (res.status === 401) location.reload();
  if (res.status === 423) waitForSetup();
  const text = await res.text();
  const value = text ? JSON.parse(text) : null;
  if (!res.ok) throw value;
  return value as T;
}

// Asks again every 3 seconds; the first command the Mac runs means setup is done, and a reload opens the app as on a
// first load. Only after a success, so a Mac still being set up cannot make the page reload over and over.
function waitForSetup() {
  if (settingUp) return;
  settingUp = true;
  listeners.forEach((l) => l());
  setInterval(() => document.hidden || call("update_status", {}).then(() => location.reload(), () => {}), 3000);
}

// Opens on the phone, as the desktop app opens links in the Mac's browser; anything but http(s) is refused there too.
// A blank tab first, so its opener is cleared before the other site loads in it.
function openHere(url: string, tab?: Window | null) {
  if (!/^https?:\/\//.test(url)) throw `not an http(s) link: ${url}`;
  if (tab === undefined) tab = window.open("", "_blank");
  // Blocked as a pop-up, as when the tap was followed by a wait (a pull request link in a terminal): go there in this tab.
  if (!tab) return void (location.href = url);
  tab.opener = null;
  tab.location.href = url;
}

// Terminal sockets by the id the UI gave the terminal.
const sockets = new Map<string, WebSocket>();

function send(id: unknown, message: object) {
  const ws = sockets.get(id as string);
  // Input before the terminal has opened is dropped, as the desktop app drops it for a terminal it does not know yet.
  if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify(message));
}

function openTerminal(args: Record<string, unknown>): Promise<void> {
  const { id, session, rows, cols } = args as { id: string; session: string; rows: number; cols: number };
  const output = args.onOutput as unknown as RemoteChannel<ArrayBuffer>;
  const query = new URLSearchParams({ session, rows: String(rows), cols: String(cols) });
  const ws = new WebSocket(`${location.protocol.replace("http", "ws")}//${location.host}/terminal?${query}`);
  ws.binaryType = "arraybuffer";
  sockets.set(id, ws);
  return new Promise((resolve, reject) => {
    let opened = 0;
    ws.onmessage = (e) => {
      if (typeof e.data !== "string") return output.onmessage(e.data);
      const { error } = JSON.parse(e.data);
      if (error) reject(error);
      else (opened = Date.now()), resolve();
    };
    ws.onclose = () => {
      // Does nothing once the terminal has opened.
      reject(UNREACHABLE);
      if (sockets.get(id) !== ws) return; // closed by close_terminal
      // Open over 10 seconds, so a terminal that closes as soon as it opens cannot reload the page in a loop.
      if (opened && Date.now() - opened > 10_000) stale = true;
      checkConnection();
    };
  });
}

async function remoteInvoke<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  switch (cmd) {
    case "open_url":
      return openHere(args.url as string) as T;
    case "open_pull_request": {
      // Opened before the wait, while the tap still counts, or the phone's browser blocks it as a pop-up.
      const tab = window.open("", "_blank");
      try {
        return openHere(await call<string>("pull_request_url", args), tab) as T;
      } catch (e) {
        tab?.close();
        throw e;
      }
    }
    case "open_terminal":
      return (await openTerminal(args)) as T;
    case "write_terminal":
      return send(args.id, { data: args.data }) as T;
    case "resize_terminal":
      return send(args.id, { rows: args.rows, cols: args.cols }) as T;
    case "close_terminal":
      sockets.get(args.id as string)?.close();
      sockets.delete(args.id as string);
      return undefined as T;
  }
  return call<T>(cmd, args);
}

export const invoke = isRemote ? (remoteInvoke as typeof tauriInvoke) : tauriInvoke;
