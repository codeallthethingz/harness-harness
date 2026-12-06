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

async function call<T>(cmd: string, args: Record<string, unknown>): Promise<T> {
  let res: Response;
  try {
    res = await fetch(`/call/${cmd}`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(args) });
  } catch {
    throw UNREACHABLE;
  }
  // The token was replaced: reloading brings up the pairing page, which says so.
  if (res.status === 401) location.reload();
  const text = await res.text();
  const value = text ? JSON.parse(text) : null;
  if (!res.ok) throw value;
  return value as T;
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
    ws.onmessage = (e) => {
      if (typeof e.data !== "string") return output.onmessage(e.data);
      const { error } = JSON.parse(e.data);
      if (error) reject(error);
      else resolve();
    };
    // Does nothing once the terminal has opened.
    ws.onclose = () => reject(UNREACHABLE);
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
