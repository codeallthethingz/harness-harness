// The one way the UI reaches the back end. In the desktop app that is Tauri. In a browser (a phone over Tailscale,
// see src-tauri/src/remote.rs) it is the server the page came from; the pairing page has already stored the token in
// a cookie the browser sends with every request.
import { Channel as TauriChannel, invoke as tauriInvoke } from "@tauri-apps/api/core";
import { context, errorText, record, secs, setVersion, startLog } from "./connlog";

export const isRemote = !("__TAURI_INTERNALS__" in window);

// A phone already paired that opens the pairing link (the Pair phone dialog's QR code) gets the app, not the pairing page, so the
// token is still in the address; take it out, so it is not left in the address bar, history or a bookmark.
export const WELCOME_KEY = "phoneWelcomeDone";
if (isRemote && /^#[0-9a-f]{32}$/.test(location.hash)) {
  history.replaceState(null, "", location.pathname + location.search);
  // Opening the pairing link again asks to set the phone up again: show the welcome steps (App.tsx) once more.
  localStorage.removeItem(WELCOME_KEY);
}

export const UNREACHABLE = "Cannot reach the Mac. Check that Tailscale is on, on this phone and on the Mac, and that Harness is open there.";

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
// A sign the Mac may be gone (a failed check or command, a terminal socket closing): the bar at the top of the page
// (src/Offline.tsx) turns red, and once it has been red for 10 seconds while the page is visible, the Mac is lost.
let trouble = false;
// The Mac answered 423: its first-start setup is not finished (remote.rs). src/main.tsx shows a message in place of the app.
let settingUp = false;
// The Mac said it is installing an update, or this phone asked it to: when it then stops answering, src/Offline.tsx
// says it is restarting, for up to a minute, in place of "Can't connect".
let updating = false;
let restarting = false;
const listeners = new Set<() => void>();
export const connection = {
  reachable: () => reachable,
  settingUp: () => settingUp,
  restarting: () => restarting,
  trouble: () => trouble,
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => void listeners.delete(listener);
  },
};

// /sw.js, because only Harness itself serves it, and only with the pairing cookie: 200 means the Mac's app answered,
// 401 that this phone is no longer paired. Tailscale's error page (5xx), a network error or no answer within 4 seconds
// is a failure, retried every 2 seconds. The Mac cannot be reached once the bar has been red for 10 seconds without a
// good check, counted only while the page is visible, as a phone's network can stop for a few seconds when it wakes.
// The offline page in public/sw.js makes the same request.
let checking: Promise<void> | null = null;
// When the current run of failed checks began, and when the last one failed; 0 after a success.
let failingSince = 0;
let lastFailure = 0;
let retry: ReturnType<typeof setTimeout> | undefined;
// For the connection log (src/connlog.ts) only: failed checks in this run, good checks since the last failure, the
// last good check, and when each command still waiting was sent.
let failed = 0;
let goodSinceFailure = 0;
let lastOk = 0;
const waiting = new Set<{ at: number }>();
function state() {
  const now = Date.now();
  const oldest = Math.min(...[...waiting].map((c) => c.at));
  return context(waiting.size, waiting.size ? now - oldest : undefined, lastOk ? now - lastOk : undefined);
}
// Ends the 10 seconds of red: the Mac cannot be reached.
let red: ReturnType<typeof setTimeout> | undefined;
function setTrouble(reason: string | null) {
  if (!reachable || !reason === !trouble) return;
  trouble = !!reason;
  record(reason ? "bar red" : "bar green", reason ?? "a check succeeded");
  armRed(trouble && !document.hidden);
  listeners.forEach((l) => l());
}
// Stops the 10 seconds of red, and starts them again when `start` is true.
function armRed(start: boolean) {
  clearTimeout(red);
  if (start) red = setTimeout(lost, 10_000);
}
function lost() {
  reachable = false;
  record("unreachable", `red for 10 s, ${failed} failed checks over ${secs(Date.now() - failingSince)}; cancelling ${waiting.size} waiting commands`, {
    since: failingSince,
    ctx: state(),
  });
  calls.abort();
  if (updating) {
    restarting = true;
    record("Mac restarting to update", "it was installing an update when it stopped answering; Can't connect shows if it is not back within 60 s");
    setTimeout(() => (record("Mac not back", "60 s after it began restarting to update"), (restarting = false), listeners.forEach((l) => l())), 60_000);
  }
  listeners.forEach((l) => l());
}
function reload(reason: string) {
  record("reload", reason);
  location.reload();
}
// Commands still waiting for an answer. The browser opens only 6 connections to the Mac, and the app polls every
// second; when the Mac stops answering, unanswered commands hold all 6, so the check that would see it back waits
// behind them and times out. Losing the Mac cancels them; the page reloads when it is back, so none is retried.
// Becoming visible cancels them too, and a new controller takes over.
let calls = new AbortController();
// When the page last became visible: a check started before that rode the connection the background may have killed,
// so its result is ignored.
let shownAt = 0;
// Resolves while the page is visible, once the check made on becoming visible has answered; resolved only while
// visible. Hidden again before that check answers, the page keeps the same promise, so the polls waiting on it wait on.
let show: (() => void) | null = null;
let visible = Promise.resolve();
function hide() {
  if (!show) visible = new Promise((r) => (show = r));
}
if (document.hidden) hide();
// On the Mac it resolves once the window is visible: a hidden window does not poll GitHub.
export const shown = () => (isRemote ? visible : macShown());
function macShown() {
  return new Promise<void>((resolve) => {
    if (!document.hidden) return resolve();
    const seen = () => document.hidden || (document.removeEventListener("visibilitychange", seen), resolve());
    document.addEventListener("visibilitychange", seen);
  });
}
// trigger: what asked for the check, for the connection log.
export function checkConnection(trigger = "other"): Promise<void> {
  return (checking ??= (async () => {
    const start = Date.now();
    const { up, fail, status } = await probeMac();
    // The token was replaced: reloading brings up the pairing page, which says so.
    if (status === 401) return reload("not paired any more (HTTP 401 from a check)");
    if (start < shownAt) return;
    checking = null;
    const now = Date.now();
    return up ? notePassedCheck(now, start, trigger) : noteFailedCheck(now, start, trigger, fail);
  })());
}
async function probeMac(): Promise<{ up: boolean; fail: string; status?: number }> {
  try {
    const res = await fetch("/sw.js", { cache: "no-store", signal: AbortSignal.timeout(4000) });
    return { up: res.ok, fail: `HTTP ${res.status}`, status: res.status };
  } catch (e) {
    return { up: false, fail: e instanceof DOMException && e.name === "TimeoutError" ? "timeout after 4 s" : `network error (${errorText(e)})` };
  }
}
function notePassedCheck(now: number, start: number, trigger: string) {
  if (lastFailure) record("check ok", `after ${failed} failed checks over ${secs(now - failingSince)}; took ${now - start} ms (${trigger})`);
  lastOk = now;
  goodSinceFailure++;
  // Back after a failure: a reload reopens every terminal and refetches everything; the selection is saved.
  if (!reachable || stale) return reload(!reachable ? "the Mac answered again" : "a terminal socket had closed and the Mac answers");
  lastFailure = 0;
  setTrouble(null);
}
function noteFailedCheck(now: number, start: number, trigger: string, fail: string) {
  // Longer than a retry and a check, or the page was shown since: the phone slept or the page was hidden, so this
  // run starts again.
  if (now - lastFailure > 10_000 || lastFailure < shownAt) (failingSince = now), (failed = 0);
  lastFailure = now;
  failed++;
  // While the screen shows, checks fail every 5 seconds: after the first 10, one in 12 (a minute apart) is enough.
  if (reachable || failed <= 10 || failed % 12 === 0)
    record("check failed", `${fail}, took ${now - start} ms (${trigger}); failure ${failed} of this run, ${goodSinceFailure} good checks before it`, {
      fail,
      ctx: state(),
    });
  goodSinceFailure = 0;
  if (!reachable) return;
  setTrouble(`a check failed: ${fail}`);
  clearTimeout(retry);
  retry = setTimeout(() => document.hidden || checkConnection("retry timer"), 2000);
}

function handleVisibilityChange() {
  // A check while hidden can fail because the phone cut a background app's network: hidden time does not count.
  if (document.hidden) return pausePolls();
  record("visible");
  armRed(trouble && reachable);
  cancelWaitingCommands();
  // Only failures from now on count towards "Can't connect".
  shownAt = Date.now();
  pingTerminals();
  checking = null;
  checkConnection("became visible").finally(resumePolls);
}
function pausePolls() {
  record("hidden", "polls paused");
  clearTimeout(red);
  hide();
}
// A phone's network can die in the background, and a terminal socket closing says it did: commands sent before
// now may never be answered, and they hold the connections the check needs. The page reloads once the Mac answers,
// so cancelling them loses nothing; otherwise they may still be answered, a user's action among them.
function cancelWaitingCommands() {
  if (!(reachable && stale && waiting.size)) return;
  record("commands cancelled", `${waiting.size} still waiting when the page became visible`, { ctx: state() });
  calls.abort();
  calls = new AbortController();
}
function resumePolls() {
  // Hidden again before the check answered: the next "visible" lets the polls go.
  if (document.hidden || !show) return;
  record("polls resumed");
  show();
  show = null;
}

if (isRemote) {
  startLog();
  // Not while hidden, so a phone in a pocket does not wake its radio every 5 seconds; checked at once when shown.
  setInterval(() => document.hidden || checkConnection("interval"), 5000);
  document.addEventListener("visibilitychange", handleVisibilityChange);
  window.addEventListener("online", () => (record("online event"), checkConnection("online event")));
  window.addEventListener("offline", () => record("offline event"));
  window.addEventListener("pageshow", (e) => e.persisted && record("pageshow", "restored from the back-forward cache"));
  // HTTPS only (it needs a secure context); lets the installed app open while the Mac is unreachable.
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
}

// `args` is bytes for save_attachment, sent as the raw body as Tauri sends them to the window.
async function call<T>(cmd: string, args: Record<string, unknown> | Uint8Array<ArrayBuffer>): Promise<T> {
  let res: Response;
  const sent = { at: Date.now() };
  const { signal } = calls;
  waiting.add(sent);
  if (cmd === "restart_to_update" || cmd === "restart_app") updating = true;
  try {
    res = await postCommand(cmd, args, signal);
  } catch (e) {
    waiting.delete(sent);
    noteFailedCommand(cmd, e, sent, signal);
    throw UNREACHABLE;
  }
  noteCommandStatus(cmd, res, sent);
  const text = await res.text().finally(() => waiting.delete(sent));
  const value = text ? JSON.parse(text) : null;
  if (!res.ok) throw value;
  noteUpdate(cmd, value);
  return value as T;
}
function postCommand(cmd: string, args: Record<string, unknown> | Uint8Array<ArrayBuffer>, signal: AbortSignal) {
  const raw = args instanceof Uint8Array;
  const headers = { "Content-Type": raw ? "application/octet-stream" : "application/json" };
  return fetch(`/call/${cmd}`, { method: "POST", headers, body: raw ? args : JSON.stringify(args), signal });
}
function noteFailedCommand(cmd: string, e: unknown, sent: { at: number }, signal: AbortSignal) {
  // Cancelled all at once, when the Mac is lost or the page becomes visible; their own entry counts them.
  if (!signal.aborted) record("command failed", `${cmd}: ${errorText(e)} after ${Date.now() - sent.at} ms`), setTrouble("a command failed");
  checkConnection("failed command");
}
function noteCommandStatus(cmd: string, res: Response, sent: { at: number }) {
  // Tailscale's error page when Harness is not running, or Harness's own 5xx: the check tells which.
  if (res.status >= 500) record("command failed", `${cmd}: HTTP ${res.status} after ${Date.now() - sent.at} ms`), checkConnection("failed command");
  // The token was replaced: reloading brings up the pairing page, which says so.
  if (res.status === 401) reload("not paired any more (HTTP 401 from a command)");
  // Not a lost connection: the Mac is reachable and still being set up.
  if (res.status === 423) waitForSetup();
}
function noteUpdate(cmd: string, value: any) {
  if (cmd === "update_status") setVersion(value?.version), (updating = ["updating", "restarting"].includes(value?.status?.state));
}

// Asks again every 3 seconds; the first command the Mac runs means setup is done, and a reload opens the app as on a
// first load. Only after a success, so a Mac still being set up cannot make the page reload over and over.
function waitForSetup() {
  if (settingUp) return;
  settingUp = true;
  record("Mac still being set up", "HTTP 423 from a command");
  listeners.forEach((l) => l());
  setInterval(() => document.hidden || poll("update_status").then(() => reload("setup on the Mac finished"), () => {}), 3000);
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

// Open terminals by the id the UI gave the terminal: the socket, and what it was opened with, to open it again.
type Term = { ws: WebSocket; session: string; rows: number; cols: number; output: RemoteChannel<ArrayBuffer> };
const terms = new Map<string, Term>();
// Input typed into a terminal while its socket is being pinged or reopened, sent in order once it answers.
const held = new Map<string, string[]>();

function send(id: unknown, message: object) {
  const h = held.get(id as string);
  if (h) return void h.push(JSON.stringify(message));
  const ws = terms.get(id as string)?.ws;
  // Input before the terminal has opened is dropped, as the desktop app drops it for a terminal it does not know yet.
  if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify(message));
}

function flush(id: string) {
  const h = held.get(id) ?? [];
  held.delete(id);
  const ws = terms.get(id)?.ws;
  if (ws?.readyState === WebSocket.OPEN) h.forEach((m) => ws.send(m));
}

// After the phone sleeps or the page is hidden, iOS can leave a terminal socket looking open while its connection is
// gone: input sent on it vanishes and no close event comes, while the bar's check, on a new connection, stays green.
// Each socket is pinged on becoming visible; one that does not answer within 4 seconds is replaced by a new socket
// to the same tmux session, which redraws the screen (a new tmux client), and the input typed meanwhile is sent on
// it. If the new socket cannot open either, the bar turns red and the page reloads once the Mac answers.
function pingTerminals() {
  for (const [id, t] of terms) {
    const ws = t.ws;
    if (ws.readyState !== WebSocket.OPEN || held.has(id)) continue;
    const h: string[] = [];
    held.set(id, h);
    ws.send(JSON.stringify({ ping: true }));
    const at = Date.now();
    setTimeout(() => {
      if (held.get(id) !== h) return; // answered, or the terminal closed
      // Hidden again before the answer could come: the next "visible" pings again.
      if (document.hidden || shownAt > at) return flush(id);
      ws.onmessage = ws.onclose = null;
      ws.close();
      reopen(id, t);
    }, 4000);
  }
}

async function reopen(id: string, t: Term) {
  try {
    await Promise.race([connect(id, t), new Promise((_, reject) => setTimeout(reject, 4000))]);
    if (terms.get(id) !== t) return void t.ws.close(); // closed by close_terminal meanwhile
    record("terminal socket not answering, reopened", `no answer to a ping within 4 s; ${held.get(id)?.length ?? 0} inputs typed meanwhile sent`);
    flush(id);
  } catch {
    abandonSocket(id, t);
  }
}
function abandonSocket(id: string, t: Term) {
  if (terms.get(id) !== t) return;
  record("terminal socket not answering, could not reopen", "no answer to a ping within 4 s, and a new socket did not open within 4 s");
  t.ws.onmessage = t.ws.onclose = null;
  t.ws.close();
  stale = true;
  setTrouble("a terminal socket stopped answering");
  checkConnection("socket not answering");
}

// Opens a socket for the terminal and makes it the terminal's socket; resolves once the Mac has opened the terminal.
function connect(id: string, t: Term): Promise<void> {
  const query = new URLSearchParams({ session: t.session, rows: String(t.rows), cols: String(t.cols) });
  const ws = new WebSocket(`${location.protocol.replace("http", "ws")}//${location.host}/terminal?${query}`);
  ws.binaryType = "arraybuffer";
  t.ws = ws;
  return new Promise((resolve, reject) => {
    let opened = 0;
    ws.onmessage = (e) => {
      if (typeof e.data !== "string") return t.output.onmessage(e.data);
      const { error, pong } = JSON.parse(e.data);
      if (pong) return flush(id);
      if (error) reject(error);
      else (opened = Date.now()), resolve();
    };
    ws.onclose = (e) => {
      // Does nothing once the terminal has opened.
      reject(UNREACHABLE);
      noteClosedSocket(id, ws, e, opened);
    };
  });
}
function noteClosedSocket(id: string, ws: WebSocket, e: CloseEvent, opened: number) {
  if (terms.get(id)?.ws !== ws) return; // closed by close_terminal
  const open = opened ? `open for ${secs(Date.now() - opened)}` : "before it opened";
  record("terminal socket closed", `code ${e.code}, ${e.wasClean ? "clean" : "not clean"}, ${open}`);
  // Open over 10 seconds, so a terminal that closes as soon as it opens cannot reload the page in a loop.
  if (opened && Date.now() - opened > 10_000) stale = true;
  setTrouble("a terminal socket closed");
  checkConnection("socket closed");
}

function openTerminal(args: Record<string, unknown>): Promise<void> {
  const { id, session, rows, cols } = args as { id: string; session: string; rows: number; cols: number };
  const t = { session, rows, cols, output: args.onOutput as unknown as RemoteChannel<ArrayBuffer> } as Term;
  terms.set(id, t);
  return connect(id, t);
}

// For commands the app repeats on a timer, never for what the user does: none is sent while the page is hidden, the
// first goes once it is visible again, and one already waiting for the same command and arguments is shared, so
// unanswered polls do not pile up behind a stalled connection.
const polls = new Map<string, Promise<unknown>>();
export function poll<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!isRemote) return tauriInvoke<T>(cmd, args);
  const key = cmd + JSON.stringify(args);
  if (!polls.has(key))
    polls.set(
      key,
      (async () => {
        while (document.hidden) await visible;
        return call<T>(cmd, args);
      })().finally(() => polls.delete(key)),
    );
  return polls.get(key) as Promise<T>;
}

async function openPullRequest(args: Record<string, unknown>) {
  // Opened before the wait, while the tap still counts, or the phone's browser blocks it as a pop-up.
  const tab = window.open("", "_blank");
  try {
    return openHere(await call<string>("pull_request_url", args), tab);
  } catch (e) {
    tab?.close();
    throw e;
  }
}
function resizeTerminal(args: Record<string, unknown>) {
  // Kept, so a reopened socket opens at the current size.
  const t = terms.get(args.id as string);
  if (t) (t.rows = args.rows as number), (t.cols = args.cols as number);
  return send(args.id, { rows: args.rows, cols: args.cols });
}
function closeTerminal(args: Record<string, unknown>) {
  terms.get(args.id as string)?.ws.close();
  terms.delete(args.id as string);
  held.delete(args.id as string);
}
// Commands the phone handles itself; every other command goes to the Mac.
const phoneCommands: Record<string, (args: Record<string, unknown>) => unknown> = {
  open_url: (args) => openHere(args.url as string),
  open_pull_request: openPullRequest,
  open_terminal: openTerminal,
  write_terminal: (args) => send(args.id, { data: args.data }),
  resize_terminal: resizeTerminal,
  close_terminal: closeTerminal,
};

async function remoteInvoke<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  if (args instanceof Uint8Array) return call<T>(cmd, args as Uint8Array<ArrayBuffer>);
  // hasOwn, so a command named like an Object prototype key ("toString") still goes to the Mac.
  if (Object.hasOwn(phoneCommands, cmd)) return (await phoneCommands[cmd](args)) as T;
  return call<T>(cmd, args);
}

export const invoke = isRemote ? (remoteInvoke as typeof tauriInvoke) : tauriInvoke;
