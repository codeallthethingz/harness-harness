// The phone's connection log: what the page saw when the Mac stopped answering, kept in localStorage so it survives
// the reload that follows, and copied as plain text for a bug report. Recorded by src/transport.ts, on the phone only.
//
// PRIVACY: nothing recorded may identify the Mac or the user's work: no host name, IP address, origin or port, no URL
// or path, no cookie or token, no project or folder name, no command arguments or responses, no terminal content.
// Commands are named, never their arguments; terminal sockets are described by close code, never by URL. Error
// messages, which can embed a URL, go through scrub before they are stored, and the copied text has this page's host
// replaced once more in case anything slipped through. The scheme (http or https) is kept.

const KEY = "harness-connection-log";
const MAX_ENTRIES = 200;
const MAX_CHARS = 64 * 1024;

type Context = { online: boolean; visible: boolean; net?: string; calls: number; oldest?: number; lastOk?: number };
type Entry = { at: number; up: number; kind: string; text: string; fail?: string; since?: number; ctx?: Context };

let entries: Entry[] = [];
let on = false;
let version: string | undefined;
const listeners = new Set<() => void>();

export const connectionLog = {
  entries: () => entries,
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => void listeners.delete(listener);
  },
};

export const secs = (ms: number) => `${(ms / 1000).toFixed(1)} s`;

export function scrub(message: string) {
  return message
    .replace(/\b[a-z][\w+.-]*:\/\/\S*/gi, "<url>")
    .replace(/\[[0-9a-f:.]+\](:\d+)?/gi, "<ip>")
    .replace(/\b\d{1,3}(\.\d{1,3}){3}(:\d+)?\b/g, "<ip>")
    .replace(/\b([a-z0-9-]+\.)+[a-z]{2,}(:\d+)?\b/gi, "<host>")
    .replace(/\/[\w.%~-]+(\/[\w.%~-]*)*/g, "<path>")
    .slice(0, 200);
}

export const errorText = (e: unknown) =>
  e instanceof Error || e instanceof DOMException ? scrub(`${e.name}: ${e.message}`) : scrub(String(e));

export const setVersion = (v: unknown) => void (typeof v === "string" && (version = v));

function osName(ua: string) {
  const ios = /OS (\d+)_(\d+)[^)]*like Mac/.exec(ua);
  if (ios) return `iOS ${ios[1]}.${ios[2]}`;
  const android = /Android (\d+)/.exec(ua)?.[1];
  if (android) return `Android ${android}`;
  if (/Mac OS X/.test(ua)) return "macOS";
  if (/Windows/.test(ua)) return "Windows";
  return "other OS";
}

const BROWSERS: Record<string, string> = { Edg: "Edge", CriOS: "Chrome", FxiOS: "Firefox", Version: "Safari" };

function browserName(ua: string) {
  const [, b, v] = /(Edg|CriOS|FxiOS|Firefox|Chrome|Version)\/(\d+)/.exec(ua) ?? [];
  const browser = BROWSERS[b] ?? b;
  return browser ? `${browser} ${v}` : "unknown browser";
}

// Browser and OS family with major versions; the rest of the user agent says nothing useful here.
function device() {
  const ua = navigator.userAgent;
  return `${browserName(ua)} on ${osName(ua)}`;
}

function page() {
  const app = matchMedia("(display-mode: standalone)").matches ? "installed app" : "browser tab";
  const sw = navigator.serviceWorker?.controller ? "service worker in control" : "no service worker in control";
  return `${location.protocol.slice(0, -1)}, ${app}, ${sw}, Harness ${version ?? "version not known yet"}, ${device()}`;
}

export function context(calls: number, oldest?: number, lastOk?: number): Context {
  const c = (navigator as { connection?: { type?: string; effectiveType?: string; rtt?: number; downlink?: number } }).connection;
  const net = c && [c.type, c.effectiveType, c.rtt != null && `rtt ${c.rtt} ms`, c.downlink != null && `${c.downlink} Mb/s`].filter(Boolean).join(" ");
  return { online: navigator.onLine, visible: !document.hidden, net: net || undefined, calls, oldest, lastOk };
}

const waitingText = (c: Context) => `${c.calls} commands waiting${c.oldest != null ? `, oldest ${secs(c.oldest)}` : ""}`;

const lastOkText = (c: Context) => (c.lastOk != null ? `last good check ${secs(c.lastOk)} ago` : "no good check on this page yet");

function contextText(c: Context) {
  return [c.online ? "online" : "offline", c.visible ? "visible" : "hidden", c.net && `network ${c.net}`, waitingText(c), lastOkText(c)]
    .filter(Boolean)
    .join(", ");
}

// Drops the oldest tenth of the entries until their JSON fits in MAX_CHARS, and returns that JSON.
function trimmed() {
  let json = JSON.stringify(entries);
  while (json.length > MAX_CHARS && entries.length > 1) (entries = entries.slice(Math.ceil(entries.length / 10))), (json = JSON.stringify(entries));
  return json;
}

function save(json: string) {
  try {
    localStorage.setItem(KEY, json);
  } catch {}
}

export function record(kind: string, text = "", extra?: Partial<Entry>) {
  if (!on) return;
  entries = [...entries, { at: Date.now(), up: Math.round(performance.now()), kind, text, ...extra }].slice(-MAX_ENTRIES);
  save(trimmed());
  listeners.forEach((l) => l());
}

function loadSaved() {
  try {
    const saved = JSON.parse(localStorage.getItem(KEY) ?? "[]");
    if (Array.isArray(saved)) entries = saved;
  } catch {}
}

const navigationType = () =>
  (performance.getEntriesByType("navigation")[0] as PerformanceNavigationTiming | undefined)?.type ?? "unknown";

export function startLog() {
  on = true;
  loadSaved();
  record("page load", `${navigationType()}; ${page()}`);
}

const time = (at: number) => new Date(at).toLocaleTimeString();

// findLastIndex needs ES2023; tsconfig's lib is ES2022.
function lastIndex(kind: string) {
  let i = entries.length - 1;
  while (i >= 0 && entries[i].kind !== kind) i--;
  return i;
}

function neverLost() {
  const failed = entries.filter((e) => e.kind === "check failed").length;
  return failed
    ? `The "Can't connect" screen has not been shown since this log began. ${failed} failed checks are recorded; each run of failures ended within 6 s.`
    : "No connection problems recorded.";
}

function tally(since: number, end: number) {
  const failed = entries.filter((e) => e.kind === "check failed" && e.at >= since && e.at <= end);
  const kinds = new Map<string, number>();
  for (const e of failed) kinds.set(e.fail!, (kinds.get(e.fail!) ?? 0) + 1);
  return [...kinds].map(([k, n]) => `${n}× ${k}`).join(", ") || "no failed checks recorded";
}

function whereText(c?: Context) {
  if (!c) return "";
  return ` When it was lost — network: ${c.online ? "online" : "offline"}${c.net ? `, ${c.net}` : ""}. Page: ${c.visible ? "visible" : "hidden"}. ${c.calls} commands were waiting.`;
}

// A few sentences on the last time the Mac was lost, from the log alone, so it reads the same after the reload.
export function summary(now = Date.now()) {
  const i = lastIndex("unreachable");
  if (i < 0) return neverLost();
  const lost = entries[i];
  const since = lost.since ?? lost.at;
  const back = entries.slice(i + 1).find((e) => e.kind === "reload");
  const where = whereText(lost.ctx);
  if (!back) return `Checks have failed for ${secs(now - since)}: ${tally(since, now)}.${where}`;
  return `Last lost the Mac at ${time(lost.at)}, after checks had failed for ${secs(lost.at - since)}; back at ${time(back.at)}, ${secs(back.at - lost.at)} later. Checks: ${tally(since, back.at)}.${where}`;
}

const line = (e: Entry) =>
  `${new Date(e.at).toISOString()} +${secs(e.up)} ${e.kind}${e.text ? `: ${e.text}` : ""}${e.ctx ? ` | ${contextText(e.ctx)}` : ""}`;

// Newest first, as the screen shows them.
export const lines = () => entries.map(line).reverse();

export function logText() {
  const text = [
    `Harness connection log, copied ${new Date().toISOString()}`,
    summary(),
    `Page: ${page()}`,
    `Times: ISO time, then seconds since that page loaded. Newest first.`,
    "",
    ...lines(),
  ].join("\n");
  // The last line of defence for the privacy rule at the top.
  return [location.host, location.hostname].filter(Boolean).reduce((t, h) => t.split(h).join("<host>"), text);
}
