// Pins what src/transport.ts does on a phone: the connection check, commands sent to the Mac, and terminal sockets.
// Each test loads a fresh copy of the module against fake browser globals and fake timers, and asserts on what the app
// or the user sees: the connection log, the connection state, requests made, reloads, and what goes over a socket.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ Channel: class {}, invoke: vi.fn(async (cmd: string) => `desktop ${cmd}`) }));

const T0 = Date.UTC(2026, 0, 1, 12);

// A reply the fake server gives to one request: a status and body, a thrown error, or one the test answers later.
type Reply = { status: number; body?: string } | { error: unknown } | Held;
type Held = { held: true; answer: (status: number, body?: string) => void; fail: (e: unknown) => void };

let queues: Map<string, Reply[]>;
const fetchMock = vi.fn((url: string, init: RequestInit = {}) => {
  const signal = init.signal;
  const aborted = () => new DOMException("The operation was aborted.", "AbortError");
  if (signal?.aborted) return Promise.reject(aborted());
  const next = queues.get(url)?.shift() ?? { status: 200 };
  return new Promise<Response>((resolve, reject) => {
    signal?.addEventListener("abort", () => reject(aborted()));
    if ("held" in next) {
      next.answer = (status, body) => resolve(new Response(body ?? null, { status }));
      next.fail = reject;
    } else if ("error" in next) reject(next.error);
    else resolve(new Response(next.body ?? null, { status: next.status }));
  });
});
function reply(url: string, ...replies: Reply[]) {
  queues.set(url, [...(queues.get(url) ?? []), ...replies]);
}
function hold(url: string): Held {
  const h: Held = { held: true, answer: () => {}, fail: () => {} };
  reply(url, h);
  return h;
}
const requests = (url: string) => fetchMock.mock.calls.filter(([u]) => u === url);

class FakeSocket {
  static OPEN = 1;
  static all: FakeSocket[] = [];
  readyState = 0;
  binaryType = "blob";
  sent: string[] = [];
  closed = false;
  onmessage: ((e: { data: unknown }) => void) | null = null;
  onclose: ((e: { code: number; wasClean: boolean }) => void) | null = null;
  constructor(public url: string) {
    FakeSocket.all.push(this);
  }
  send(message: string) {
    this.sent.push(message);
  }
  // As in a browser, the close event comes after close() returns.
  close() {
    this.closed = true;
    this.readyState = 3;
    queueMicrotask(() => this.onclose?.({ code: 1000, wasClean: true }));
  }
  // What the Mac does on the other end.
  open() {
    this.readyState = FakeSocket.OPEN;
    this.onmessage?.({ data: JSON.stringify({ opened: true }) });
  }
  say(message: object | ArrayBuffer) {
    this.onmessage?.({ data: message instanceof ArrayBuffer ? message : JSON.stringify(message) });
  }
  drop(code = 1006, wasClean = false) {
    this.readyState = 3;
    this.onclose?.({ code, wasClean });
  }
}
const socket = (n = -1) => FakeSocket.all.at(n)!;

let doc: EventTarget & { hidden: boolean };
let win: EventTarget & { open: ReturnType<typeof vi.fn> };
let loc: { hash: string; pathname: string; search: string; protocol: string; host: string; hostname: string; href: string; reload: ReturnType<typeof vi.fn> };
let history: { replaceState: ReturnType<typeof vi.fn> };
let tab: { opener: unknown; location: { href: string }; close: ReturnType<typeof vi.fn> } | null;
let t: typeof import("./transport");
let log: typeof import("./connlog");

async function load(opts: { hidden?: boolean; hash?: string; protocol?: string; desktop?: boolean; noRandomUUID?: boolean } = {}) {
  vi.resetModules();
  doc = Object.assign(new EventTarget(), { hidden: opts.hidden ?? false });
  tab = { opener: "the app", location: { href: "" }, close: vi.fn() };
  win = Object.assign(new EventTarget(), { open: vi.fn(() => tab) }, opts.desktop ? { __TAURI_INTERNALS__: {} } : {});
  const protocol = opts.protocol ?? "http:";
  loc = { hash: opts.hash ?? "", pathname: "/app", search: "?x=1", protocol, host: "mac.tail.ts.net:4000", hostname: "mac.tail.ts.net", href: "", reload: vi.fn() };
  history = { replaceState: vi.fn() };
  const store = new Map<string, string>([["phoneWelcomeDone", "1"]]);
  vi.stubGlobal("window", win);
  vi.stubGlobal("document", doc);
  vi.stubGlobal("location", loc);
  vi.stubGlobal("history", history);
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
    removeItem: (k: string) => void store.delete(k),
  });
  vi.stubGlobal("navigator", { onLine: true, userAgent: "test" });
  vi.stubGlobal("matchMedia", () => ({ matches: false }));
  vi.stubGlobal("fetch", fetchMock);
  vi.stubGlobal("WebSocket", FakeSocket);
  if (opts.noRandomUUID) vi.stubGlobal("crypto", { getRandomValues: (a: Uint8Array) => a.fill(7) });
  t = await import("./transport");
  log = await import("./connlog");
}

const settle = () => vi.advanceTimersByTimeAsync(0);
const wait = (ms: number) => vi.advanceTimersByTimeAsync(ms);
// Moves the clock without running any timer, as a slow answer does.
const later = (ms: number) => vi.setSystemTime(Date.now() + ms);
const entries = (kind?: string) => log.connectionLog.entries().filter((e) => !kind || e.kind === kind);
const texts = (kind: string) => entries(kind).map((e) => e.text);
const kinds = () => entries().map((e) => e.kind);
function show(hidden: boolean) {
  doc.hidden = hidden;
  doc.dispatchEvent(new Event("visibilitychange"));
}
// The bar has been red for 10 seconds: a failed check, then one that never answers.
async function loseMac() {
  reply("/sw.js", { status: 502 });
  const retry = hold("/sw.js");
  await t.checkConnection();
  await wait(10_000);
  expect(t.connection.reachable()).toBe(false);
  return retry;
}
async function openTerminal(id = "t1", output = { onmessage: vi.fn() }) {
  const opened = t.invoke("open_terminal", { id, session: `session-${id}`, rows: 24, cols: 80, onOutput: output });
  socket().open();
  await opened;
  return socket();
}

beforeEach(() => {
  vi.useFakeTimers({ now: T0 });
  queues = new Map();
  fetchMock.mockClear();
  FakeSocket.all = [];
});
afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("loading on a phone", () => {
  it("takes the pairing token out of the address and shows the welcome steps again", async () => {
    await load({ hash: "#0123456789abcdef0123456789abcdef" });
    expect(history.replaceState).toHaveBeenCalledWith(null, "", "/app?x=1");
    expect(localStorage.getItem(t.WELCOME_KEY)).toBeNull();
    expect(kinds()).toEqual(["page load"]);
  });

  it("leaves any other address alone", async () => {
    await load({ hash: "#not-a-token" });
    expect(history.replaceState).not.toHaveBeenCalled();
    expect(localStorage.getItem(t.WELCOME_KEY)).toBe("1");
  });

  it("makes random ids where the page is not a secure context", async () => {
    await load({ noRandomUUID: true });
    expect(crypto.randomUUID()).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  });

  it("records the online and offline events and a page restored from the cache", async () => {
    await load();
    reply("/sw.js", { status: 502 });
    win.dispatchEvent(new Event("online"));
    await settle();
    win.dispatchEvent(new Event("offline"));
    win.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }));
    win.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: false }));
    expect(kinds()).toEqual(["page load", "online event", "check failed", "bar red", "offline event", "pageshow"]);
    expect(texts("check failed")[0]).toContain("(online event)");
  });

  it("checks every 5 seconds while visible, and not while hidden", async () => {
    await load();
    await wait(5000);
    expect(requests("/sw.js")).toHaveLength(1);
    doc.hidden = true;
    await wait(10_000);
    expect(requests("/sw.js")).toHaveLength(1);
  });
});

describe("on the Mac", () => {
  it("sends commands and polls through Tauri", async () => {
    await load({ desktop: true });
    const core = await import("@tauri-apps/api/core");
    expect(t.isRemote).toBe(false);
    expect(t.invoke).toBe(core.invoke);
    await expect(t.poll("list_projects", { a: 1 })).resolves.toBe("desktop list_projects");
    expect(core.invoke).toHaveBeenCalledWith("list_projects", { a: 1 });
    expect(fetchMock).not.toHaveBeenCalled();
    expect(kinds()).toEqual([]);
  });

  it("resolves shown at once while the window is visible, and once it becomes visible otherwise", async () => {
    await load({ desktop: true });
    await expect(t.shown()).resolves.toBeUndefined();
    doc.hidden = true;
    let done = false;
    t.shown().then(() => (done = true));
    show(true);
    await settle();
    expect(done).toBe(false);
    show(false);
    await settle();
    expect(done).toBe(true);
  });
});

describe("the connection check", () => {
  beforeEach(() => load());

  it("asks for /sw.js, uncached, with a 4 s time limit, and records nothing when all is well", async () => {
    const timeout = vi.spyOn(AbortSignal, "timeout");
    await t.checkConnection();
    expect(timeout).toHaveBeenCalledWith(4000);
    expect(requests("/sw.js")).toEqual([["/sw.js", { cache: "no-store", signal: timeout.mock.results[0].value }]]);
    expect(kinds()).toEqual(["page load"]);
    expect(t.connection.trouble()).toBe(false);
  });

  it("shares one check between callers while it waits, and makes a new one after", async () => {
    const h = hold("/sw.js");
    const first = t.checkConnection();
    expect(t.checkConnection()).toBe(first);
    h.answer(200);
    await first;
    await t.checkConnection();
    expect(requests("/sw.js")).toHaveLength(2);
  });

  it("reloads to the pairing page on HTTP 401, and keeps that check for later callers", async () => {
    reply("/sw.js", { status: 401 });
    const first = t.checkConnection();
    await first;
    expect(loc.reload).toHaveBeenCalledTimes(1);
    expect(entries("reload").map((e) => e.text)).toEqual(["not paired any more (HTTP 401 from a check)"]);
    expect(t.checkConnection()).toBe(first);
    expect(requests("/sw.js")).toHaveLength(1);
  });

  it("records a failed check, turns the bar red, and retries after 2 s", async () => {
    const changed = vi.fn();
    t.connection.subscribe(changed);
    const h = hold("/sw.js");
    const check = t.checkConnection("interval");
    later(150);
    h.answer(502);
    await check;
    const [failed] = entries("check failed");
    expect(failed.text).toBe("HTTP 502, took 150 ms (interval); failure 1 of this run, 0 good checks before it");
    expect(failed.fail).toBe("HTTP 502");
    expect(failed.ctx).toEqual({ online: true, visible: true, net: undefined, calls: 0, oldest: undefined, lastOk: undefined });
    expect(texts("bar red")).toEqual(["a check failed: HTTP 502"]);
    expect(t.connection.trouble()).toBe(true);
    expect(changed).toHaveBeenCalledTimes(1);

    await wait(1999);
    expect(requests("/sw.js")).toHaveLength(1);
    later(30);
    await wait(1);
    expect(requests("/sw.js")).toHaveLength(2);
    expect(texts("check ok")).toEqual(["after 1 failed checks over 2.0 s; took 0 ms (retry timer)"]);
    expect(texts("bar green")).toEqual(["a check succeeded"]);
    expect(t.connection.trouble()).toBe(false);
    expect(changed).toHaveBeenCalledTimes(2);
  });

  it("names each kind of failure", async () => {
    const slow = new DOMException("signal timed out", "TimeoutError");
    const aborted = new DOMException("stopped", "AbortError");
    const named = Object.assign(new Error("slow"), { name: "TimeoutError" });
    for (const error of [slow, new TypeError("Failed to fetch"), aborted, named]) {
      reply("/sw.js", { error });
      await t.checkConnection();
    }
    expect(entries("check failed").map((e) => e.fail)).toEqual([
      "timeout after 4 s",
      "network error (TypeError: Failed to fetch)",
      "network error (AbortError: stopped)",
      "network error (TimeoutError: slow)",
    ]);
  });

  it("counts a run of failures until more than 10 s pass without one", async () => {
    doc.hidden = true;
    reply("/sw.js", { status: 502 }, { status: 502 }, { status: 502 });
    await t.checkConnection();
    later(10_000);
    await t.checkConnection();
    later(10_001);
    await t.checkConnection();
    expect(texts("check failed").map((s) => s.match(/failure (\d+)/)![1])).toEqual(["1", "2", "1"]);
  });

  it("keeps counting a run when the page is shown in the same millisecond as the last failure", async () => {
    reply("/sw.js", { status: 502 }, { status: 502 });
    await t.checkConnection();
    show(false);
    await settle();
    expect(texts("check failed").map((s) => s.match(/failure (\d+)/)![1])).toEqual(["1", "2"]);
  });

  it("counts good checks between failures, and a good check ends the run", async () => {
    doc.hidden = true;
    reply("/sw.js", { status: 502 }, { status: 200 }, { status: 200 }, { status: 502 }, { status: 502 });
    await t.checkConnection();
    await t.checkConnection();
    await t.checkConnection();
    later(300);
    await t.checkConnection();
    await t.checkConnection();
    expect(texts("check failed").map((s) => s.split("; ")[1])).toEqual([
      "failure 1 of this run, 0 good checks before it",
      "failure 1 of this run, 2 good checks before it",
      "failure 2 of this run, 0 good checks before it",
    ]);
    expect(entries("check failed")[1].ctx?.lastOk).toBe(300);
    expect(texts("check ok")).toHaveLength(1);
  });

  it("loses the Mac once the bar has been red for 10 s while visible", async () => {
    const changed = vi.fn();
    t.connection.subscribe(changed);
    reply("/sw.js", { status: 502 });
    hold("/sw.js");
    await t.checkConnection();
    await wait(9999);
    expect(t.connection.reachable()).toBe(true);
    await wait(1);
    expect(t.connection.reachable()).toBe(false);
    expect(entries("unreachable")).toMatchObject([{ text: "red for 10 s, 1 failed checks over 10.0 s; cancelling 0 waiting commands", since: T0 }]);
    expect(changed).toHaveBeenCalledTimes(2);
  });

  it("does not count time hidden towards the 10 s, and starts them again when visible", async () => {
    reply("/sw.js", { status: 502 });
    await t.checkConnection();
    show(true);
    expect(entries("hidden").map((e) => e.text)).toEqual(["polls paused"]);
    await wait(20_000);
    expect(t.connection.reachable()).toBe(true);
    hold("/sw.js");
    show(false);
    expect(kinds()).toContain("visible");
    await wait(9999);
    expect(t.connection.reachable()).toBe(true);
    await wait(1);
    expect(t.connection.reachable()).toBe(false);
  });

  it("does not start the 10 s for a failure while hidden, nor retry", async () => {
    doc.hidden = true;
    reply("/sw.js", { status: 502 });
    await t.checkConnection();
    expect(t.connection.trouble()).toBe(true);
    await wait(20_000);
    expect(t.connection.reachable()).toBe(true);
    expect(requests("/sw.js")).toHaveLength(1);
  });

  it("does not start the 10 s on becoming visible while green, or once the Mac is lost", async () => {
    show(true);
    show(false);
    await wait(20_000);
    expect(t.connection.reachable()).toBe(true);

    await loseMac();
    show(true);
    show(false);
    await wait(20_000);
    expect(texts("unreachable")).toHaveLength(1);
  });

  it("logs only every 12th failure after the first 10 once the Mac is lost, and stops retrying", async () => {
    reply("/sw.js", { status: 502 });
    await t.checkConnection();
    doc.hidden = true;
    await wait(10_000);
    expect(t.connection.reachable()).toBe(false);
    for (let i = 2; i <= 30; i++) {
      reply("/sw.js", { status: 502 });
      await t.checkConnection();
      later(1000);
    }
    expect(texts("check failed").map((s) => Number(s.match(/failure (\d+)/)![1]))).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 24]);
    expect(texts("bar red")).toHaveLength(1);
    doc.hidden = false;
    reply("/sw.js", { status: 502 });
    await t.checkConnection();
    const asked = requests("/sw.js").length;
    await wait(2000);
    expect(requests("/sw.js")).toHaveLength(asked);
  });

  it("reloads when the Mac answers again after it was lost", async () => {
    const retry = await loseMac();
    retry.answer(200);
    await settle();
    expect(texts("reload")).toEqual(["the Mac answered again"]);
    expect(texts("bar green")).toEqual([]);
  });

  it("ignores a check that started before the page became visible", async () => {
    const before = hold("/sw.js");
    t.checkConnection("interval");
    later(1);
    show(true);
    const visible = hold("/sw.js");
    show(false);
    expect(requests("/sw.js")).toHaveLength(2);
    before.answer(502);
    await settle();
    expect(kinds()).not.toContain("check failed");
    visible.answer(502);
    await settle();
    expect(texts("check failed")).toEqual(["HTTP 502, took 0 ms (became visible); failure 1 of this run, 0 good checks before it"]);
  });

  it("starts a new run of failures once the page has been shown", async () => {
    reply("/sw.js", { status: 502 });
    await t.checkConnection();
    later(1);
    show(true);
    reply("/sw.js", { status: 502 });
    show(false);
    await settle();
    expect(texts("check failed").map((s) => s.match(/failure (\d+)/)![1])).toEqual(["1", "1"]);
  });
});

describe("polls", () => {
  it("wait while the page is hidden, and go once the check on becoming visible answers", async () => {
    await load({ hidden: true });
    const answer = t.poll<string>("list_projects");
    reply("/call/list_projects", { status: 200, body: '"projects"' });
    await settle();
    expect(requests("/call/list_projects")).toHaveLength(0);
    const check = hold("/sw.js");
    show(false);
    await settle();
    expect(requests("/call/list_projects")).toHaveLength(0);
    check.answer(200);
    await expect(answer).resolves.toBe("projects");
    expect(kinds()).toEqual(["page load", "visible", "polls resumed"]);
  });

  it("wait on when the page is hidden again before that check answers", async () => {
    await load({ hidden: true });
    const answer = t.poll("list_projects");
    const check = hold("/sw.js");
    show(false);
    show(true);
    check.answer(200);
    await settle();
    expect(kinds()).not.toContain("polls resumed");
    expect(requests("/call/list_projects")).toHaveLength(0);
    show(false);
    await answer;
    expect(texts("polls resumed")).toHaveLength(1);
  });

  it("are shared while one with the same arguments waits", async () => {
    await load();
    const h = hold("/call/list_projects");
    const first = t.poll("list_projects", { a: 1 });
    expect(t.poll("list_projects", { a: 1 })).toBe(first);
    expect(t.poll("list_projects", { a: 2 })).not.toBe(first);
    await settle();
    h.answer(200, "1");
    await first;
    t.poll("list_projects", { a: 1 });
    await settle();
    expect(requests("/call/list_projects")).toHaveLength(3);
  });

  it("are not resumed by becoming visible when they were not paused", async () => {
    await load();
    show(false);
    await settle();
    expect(kinds()).not.toContain("polls resumed");
  });
});

describe("commands sent to the Mac", () => {
  beforeEach(() => load());

  it("post their arguments as JSON and resolve with the parsed answer", async () => {
    reply("/call/list_projects", { status: 200, body: '{"projects":[1]}' });
    await expect(t.invoke("list_projects", { all: true })).resolves.toEqual({ projects: [1] });
    const [[url, init]] = requests("/call/list_projects");
    expect(url).toBe("/call/list_projects");
    expect(init).toMatchObject({ method: "POST", headers: { "Content-Type": "application/json" }, body: '{"all":true}' });
    expect(init?.signal).toBeInstanceOf(AbortSignal);
  });

  it("post {} when given no arguments, and resolve null for an empty answer", async () => {
    await expect(t.invoke("ping")).resolves.toBeNull();
    expect(requests("/call/ping")[0][1]?.body).toBe("{}");
  });

  it("post bytes as they are, even for a command the phone handles itself", async () => {
    const bytes = new Uint8Array([1, 2, 3]);
    await t.invoke("save_attachment", bytes as never);
    await t.invoke("open_url", bytes as never);
    for (const url of ["/call/save_attachment", "/call/open_url"])
      expect(requests(url)[0][1]).toMatchObject({ headers: { "Content-Type": "application/octet-stream" }, body: bytes });
    expect(win.open).not.toHaveBeenCalled();
  });

  it("send a command named like an Object key to the Mac", async () => {
    await t.invoke("toString");
    expect(requests("/call/toString")).toHaveLength(1);
  });

  it("reject with the Mac's error for a status that is not OK", async () => {
    reply("/call/start", { status: 400, body: '"bad project"' });
    await expect(t.invoke("start")).rejects.toBe("bad project");
    reply("/call/start", { status: 499 });
    await expect(t.invoke("start")).rejects.toBeNull();
    expect(kinds()).toEqual(["page load"]);
    expect(requests("/sw.js")).toHaveLength(0);
  });

  it("record HTTP 500 and over, and check the connection", async () => {
    const h = hold("/call/start");
    const answer = t.invoke("start");
    later(120);
    reply("/sw.js", { status: 502 });
    h.answer(500, '"boom"');
    await expect(answer).rejects.toBe("boom");
    expect(texts("command failed")).toEqual(["start: HTTP 500 after 120 ms"]);
    expect(texts("check failed")[0]).toContain("(failed command)");
  });

  it("reload to the pairing page on HTTP 401", async () => {
    reply("/call/start", { status: 401 });
    await expect(t.invoke("start")).rejects.toBeNull();
    expect(texts("reload")).toEqual(["not paired any more (HTTP 401 from a command)"]);
    expect(loc.reload).toHaveBeenCalledTimes(1);
  });

  it("on HTTP 423 say the Mac is being set up, and reload once a command goes through", async () => {
    const changed = vi.fn();
    t.connection.subscribe(changed);
    reply("/call/start", { status: 423 }, { status: 423 });
    await expect(t.invoke("start")).rejects.toBeNull();
    await expect(t.invoke("start")).rejects.toBeNull();
    expect(t.connection.settingUp()).toBe(true);
    expect(texts("Mac still being set up")).toEqual(["HTTP 423 from a command"]);
    expect(changed).toHaveBeenCalledTimes(1);

    doc.hidden = true;
    await wait(3000);
    expect(requests("/call/update_status")).toHaveLength(0);
    doc.hidden = false;
    reply("/call/update_status", { status: 423 });
    await wait(3000);
    expect(loc.reload).not.toHaveBeenCalled();
    await wait(3000);
    expect(texts("reload")).toEqual(["setup on the Mac finished"]);
  });

  it("reject as unreachable when the request fails, turn the bar red and check", async () => {
    const h = hold("/call/start");
    const answer = t.invoke("start");
    later(250);
    hold("/sw.js");
    h.fail(new TypeError("Failed to fetch"));
    await expect(answer).rejects.toBe(t.UNREACHABLE);
    expect(texts("command failed")).toEqual(["start: TypeError: Failed to fetch after 250 ms"]);
    expect(texts("bar red")).toEqual(["a command failed"]);
    expect(requests("/sw.js")).toHaveLength(1);
  });

  it("count as waiting until their answer has been read", async () => {
    const h = hold("/call/start");
    const answer = t.invoke("start");
    later(700);
    reply("/sw.js", { status: 502 }, { status: 502 }, { status: 502 });
    await t.checkConnection();
    expect(entries("check failed")[0].ctx).toMatchObject({ calls: 1, oldest: 700 });
    h.answer(200, "1");
    await answer;
    await t.checkConnection();
    expect(entries("check failed")[1].ctx).toMatchObject({ calls: 0, oldest: undefined });
    const failing = hold("/call/start");
    const next = t.invoke("start");
    failing.fail(new TypeError("Failed to fetch"));
    await expect(next).rejects.toBe(t.UNREACHABLE);
    await t.checkConnection();
    expect(entries("check failed").at(-1)?.ctx).toMatchObject({ calls: 0 });
  });

  it("are cancelled without a record of each when the Mac is lost", async () => {
    hold("/call/start");
    // The expectation is attached first: the command is rejected during loseMac's 10 s.
    const rejected = expect(t.invoke("start")).rejects.toBe(t.UNREACHABLE);
    await loseMac();
    await rejected;
    expect(kinds()).not.toContain("command failed");
  });
});

describe("updates", () => {
  beforeEach(() => load());

  for (const cmd of ["restart_to_update", "restart_app"])
    it(`say the Mac is restarting when it is lost after ${cmd}, for up to 60 s`, async () => {
      await t.invoke(cmd);
      const changed = vi.fn();
      t.connection.subscribe(changed);
      await loseMac();
      expect(t.connection.restarting()).toBe(true);
      expect(texts("Mac restarting to update")).toHaveLength(1);
      await wait(59_999);
      expect(t.connection.restarting()).toBe(true);
      await wait(1);
      expect(t.connection.restarting()).toBe(false);
      expect(texts("Mac not back")).toEqual(["60 s after it began restarting to update"]);
      expect(changed).toHaveBeenCalledTimes(3);
    });

  for (const state of ["updating", "restarting"])
    it(`take the Mac's word when update_status says ${state}, and note its version`, async () => {
      reply("/call/update_status", { status: 200, body: JSON.stringify({ version: "1.2.3", status: { state } }) });
      await t.invoke("update_status");
      expect(log.logText()).toContain("Harness 1.2.3");
      await loseMac();
      expect(t.connection.restarting()).toBe(true);
    });

  it("stop expecting a restart when update_status says the Mac is idle", async () => {
    await t.invoke("restart_app");
    reply("/call/update_status", { status: 200, body: JSON.stringify({ status: { state: "idle" } }) });
    await t.invoke("update_status");
    await loseMac();
    expect(t.connection.restarting()).toBe(false);
  });

  it("note the version from an update_status that has no state", async () => {
    reply("/call/update_status", { status: 200, body: JSON.stringify({ version: "1.2.3" }) });
    await expect(t.invoke("update_status")).resolves.toEqual({ version: "1.2.3" });
    expect(log.logText()).toContain("Harness 1.2.3");
  });

  it("read nothing from an empty update_status, or from another command", async () => {
    await t.invoke("update_status");
    reply("/call/start", { status: 200, body: JSON.stringify({ version: "9.9.9", status: { state: "updating" } }) });
    await t.invoke("start");
    expect(log.logText()).toContain("version not known yet");
    await loseMac();
    expect(t.connection.restarting()).toBe(false);
    expect(kinds()).not.toContain("Mac restarting to update");
  });
});

describe("links", () => {
  beforeEach(() => load());

  it("open in a new tab with no opener", async () => {
    await t.invoke("open_url", { url: "https://example.com/a" });
    expect(win.open).toHaveBeenCalledWith("", "_blank");
    expect(tab).toEqual({ opener: null, location: { href: "https://example.com/a" }, close: expect.any(Function) });
  });

  it("open in this tab when the new tab is blocked", async () => {
    win.open.mockReturnValue(null);
    await t.invoke("open_url", { url: "http://example.com/a" });
    expect(loc.href).toBe("http://example.com/a");
  });

  it("are refused unless http or https", async () => {
    await expect(t.invoke("open_url", { url: "file:///etc/passwd" })).rejects.toBe("not an http(s) link: file:///etc/passwd");
    expect(win.open).not.toHaveBeenCalled();
  });

  it("to a pull request open the tab before asking the Mac, then send it there", async () => {
    const h = hold("/call/pull_request_url");
    const opened = t.invoke("open_pull_request", { project: "p" });
    expect(win.open).toHaveBeenCalledWith("", "_blank");
    await settle();
    expect(requests("/call/pull_request_url")[0][1]?.body).toBe('{"project":"p"}');
    h.answer(200, '"https://github.com/o/r/pull/1"');
    await opened;
    expect(tab?.location.href).toBe("https://github.com/o/r/pull/1");
    expect(tab?.opener).toBeNull();
    expect(win.open).toHaveBeenCalledTimes(1);
  });

  it("to a pull request close the tab and reject when the Mac has none", async () => {
    reply("/call/pull_request_url", { status: 404, body: '"no pull request"' });
    await expect(t.invoke("open_pull_request", {})).rejects.toBe("no pull request");
    expect(tab?.close).toHaveBeenCalledTimes(1);
  });

  it("to a pull request reject with the Mac's error when the tab was blocked", async () => {
    win.open.mockReturnValue(null);
    reply("/call/pull_request_url", { status: 404, body: '"no pull request"' });
    await expect(t.invoke("open_pull_request", {})).rejects.toBe("no pull request");
    reply("/call/pull_request_url", { status: 200, body: '"https://github.com/o/r/pull/2"' });
    await t.invoke("open_pull_request", {});
    expect(loc.href).toBe("https://github.com/o/r/pull/2");
  });
});

describe("terminals", () => {
  beforeEach(() => load());

  it("open a socket to the terminal's session at its size, and resolve once the Mac opens it", async () => {
    const ws = await openTerminal();
    expect(ws.url).toBe("ws://mac.tail.ts.net:4000/terminal?session=session-t1&rows=24&cols=80");
    expect(ws.binaryType).toBe("arraybuffer");
  });

  it("open over wss on an https page", async () => {
    await load({ protocol: "https:" });
    const ws = await openTerminal();
    expect(ws.url.startsWith("wss://mac.tail.ts.net:4000/terminal?")).toBe(true);
  });

  it("pass output to the terminal", async () => {
    const output = { onmessage: vi.fn() };
    const ws = await openTerminal("t1", output);
    const bytes = new ArrayBuffer(2);
    ws.say(bytes);
    expect(output.onmessage).toHaveBeenCalledWith(bytes);
  });

  it("reject with the Mac's error when it cannot open the terminal", async () => {
    const opened = t.invoke("open_terminal", { id: "t1", session: "s", rows: 1, cols: 1, onOutput: {} });
    socket().say({ error: "no such session" });
    await expect(opened).rejects.toBe("no such session");
  });

  it("send input and size while open, and drop input before", async () => {
    const opened = t.invoke("open_terminal", { id: "t1", session: "s", rows: 1, cols: 1, onOutput: {} });
    await t.invoke("write_terminal", { id: "t1", data: "early" });
    await t.invoke("write_terminal", { id: "nope", data: "x" });
    await t.invoke("resize_terminal", { id: "nope", rows: 1, cols: 1 });
    socket().open();
    await opened;
    await t.invoke("write_terminal", { id: "t1", data: "ls\r" });
    await t.invoke("resize_terminal", { id: "t1", rows: 30, cols: 100 });
    expect(socket().sent).toEqual(['{"data":"ls\\r"}', '{"rows":30,"cols":100}']);
  });

  it("that are not open can be closed by the app", async () => {
    await expect(t.invoke("close_terminal", { id: "none" })).resolves.toBeUndefined();
  });

  it("closed by the app close their socket without a record", async () => {
    const ws = await openTerminal();
    await t.invoke("close_terminal", { id: "t1" });
    await settle();
    expect(ws.closed).toBe(true);
    expect(kinds()).toEqual(["page load"]);
    expect(t.connection.trouble()).toBe(false);
  });

  it("whose socket closes before opening reject as unreachable, turn the bar red and check", async () => {
    const opened = t.invoke("open_terminal", { id: "t1", session: "s", rows: 1, cols: 1, onOutput: {} });
    reply("/sw.js", { status: 502 });
    socket().drop();
    await expect(opened).rejects.toBe(t.UNREACHABLE);
    await settle();
    expect(texts("terminal socket closed")).toEqual(["code 1006, not clean, before it opened"]);
    expect(texts("bar red")).toEqual(["a terminal socket closed"]);
    expect(texts("check failed")[0]).toContain("(socket closed)");
  });

  it("whose socket closes within 10 s of opening do not reload the page", async () => {
    const ws = await openTerminal();
    later(10_000);
    ws.drop(1000, true);
    await settle();
    expect(texts("terminal socket closed")).toEqual(["code 1000, clean, open for 10.0 s"]);
    expect(kinds()).not.toContain("reload");
    expect(texts("bar green")).toEqual(["a check succeeded"]);
  });

  it("whose socket closes after 10 s open reload the page once the Mac answers", async () => {
    const ws = await openTerminal();
    later(10_001);
    ws.drop();
    await settle();
    expect(texts("terminal socket closed")).toEqual(["code 1006, not clean, open for 10.0 s"]);
    expect(texts("reload")).toEqual(["a terminal socket had closed and the Mac answers"]);
  });

  it("whose socket closes once the Mac is lost leave the bar as it is", async () => {
    const ws = await openTerminal();
    await loseMac();
    const before = kinds().length;
    ws.drop();
    expect(kinds().slice(before)).toEqual(["terminal socket closed"]);
  });

  describe("on becoming visible", () => {
    it("are pinged, and input typed meanwhile is sent once they answer", async () => {
      const ws = await openTerminal();
      show(true);
      show(false);
      expect(ws.sent).toEqual(['{"ping":true}']);
      await t.invoke("write_terminal", { id: "t1", data: "a" });
      await t.invoke("write_terminal", { id: "t1", data: "b" });
      expect(ws.sent).toHaveLength(1);
      ws.say({ pong: true });
      expect(ws.sent.slice(1)).toEqual(['{"data":"a"}', '{"data":"b"}']);
      await wait(4000);
      expect(FakeSocket.all).toHaveLength(1);
    });

    it("are not pinged again while a ping waits, nor before they open", async () => {
      const ws = await openTerminal();
      t.invoke("open_terminal", { id: "t2", session: "s2", rows: 1, cols: 1, onOutput: {} });
      show(false);
      show(false);
      expect(ws.sent).toEqual(['{"ping":true}']);
      expect(socket().sent).toEqual([]);
    });

    it("that do not answer within 4 s get a new socket at the current size, which sends the input typed meanwhile", async () => {
      const ws = await openTerminal();
      await t.invoke("resize_terminal", { id: "t1", rows: 40, cols: 120 });
      show(false);
      await t.invoke("write_terminal", { id: "t1", data: "a" });
      await wait(3999);
      expect(FakeSocket.all).toHaveLength(1);
      await wait(1);
      expect(ws.closed).toBe(true);
      expect(ws.onmessage).toBeNull();
      expect(ws.onclose).toBeNull();
      const fresh = socket();
      expect(fresh.url).toBe("ws://mac.tail.ts.net:4000/terminal?session=session-t1&rows=40&cols=120");
      fresh.open();
      await settle();
      expect(texts("terminal socket not answering, reopened")).toEqual(["no answer to a ping within 4 s; 1 inputs typed meanwhile sent"]);
      expect(fresh.sent).toEqual(['{"data":"a"}']);
      await t.invoke("write_terminal", { id: "t1", data: "b" });
      expect(fresh.sent.at(-1)).toBe('{"data":"b"}');
      expect(kinds()).not.toContain("terminal socket closed");
    });

    it("that are hidden again before the 4 s send the input typed meanwhile on the same socket", async () => {
      const ws = await openTerminal();
      show(false);
      await t.invoke("write_terminal", { id: "t1", data: "a" });
      doc.hidden = true;
      await wait(4000);
      expect(FakeSocket.all).toHaveLength(1);
      expect(ws.sent).toEqual(['{"ping":true}', '{"data":"a"}']);
    });

    // The second "visible" sends no ping, as the first is still waiting; at 4 s the held input goes on the same socket.
    it("that were shown again since the ping keep their socket and send the input typed meanwhile", async () => {
      const ws = await openTerminal();
      show(false);
      later(1000);
      show(true);
      show(false);
      await t.invoke("write_terminal", { id: "t1", data: "a" });
      await wait(3999);
      expect(ws.sent).toEqual(['{"ping":true}']);
      await wait(1);
      expect(FakeSocket.all).toHaveLength(1);
      expect(ws.sent).toEqual(['{"ping":true}', '{"data":"a"}']);
    });

    it("that cannot reopen within 4 s turn the bar red and reload once the Mac answers", async () => {
      await openTerminal();
      show(false);
      await wait(4000);
      const fresh = socket();
      hold("/sw.js");
      await wait(4000);
      expect(texts("terminal socket not answering, could not reopen")).toEqual([
        "no answer to a ping within 4 s, and a new socket did not open within 4 s",
      ]);
      expect(fresh.closed).toBe(true);
      expect(fresh.onmessage).toBeNull();
      expect(texts("bar red")).toEqual(["a terminal socket stopped answering"]);
      expect(requests("/sw.js")).toHaveLength(2);
      expect(t.connection.trouble()).toBe(true);
    });

    it("that cannot reopen reload once the Mac answers", async () => {
      await openTerminal();
      show(false);
      await wait(4000);
      socket().say({ error: "gone" });
      await settle();
      expect(texts("terminal socket not answering, could not reopen")).toHaveLength(1);
      expect(texts("reload")).toEqual(["a terminal socket had closed and the Mac answers"]);
    });

    it("closed by the app while reopening are left closed, whether the new socket opens or not", async () => {
      await openTerminal("t1");
      await openTerminal("t2");
      show(false);
      await wait(4000);
      const [fresh1, fresh2] = FakeSocket.all.slice(-2);
      await t.invoke("close_terminal", { id: "t1" });
      await t.invoke("close_terminal", { id: "t2" });
      fresh1.open();
      fresh2.say({ error: "gone" });
      await settle();
      expect(fresh1.closed).toBe(true);
      expect(kinds().filter((k) => k.startsWith("terminal socket"))).toEqual([]);
    });

    it("opened again by the app while reopening close the socket the reopen made", async () => {
      await openTerminal();
      show(false);
      await wait(4000);
      const fresh = socket();
      const again = await openTerminal();
      fresh.open();
      await settle();
      expect(fresh.closed).toBe(true);
      expect(again.closed).toBe(false);
      expect(texts("terminal socket not answering, reopened")).toEqual([]);
    });

    it("closed by the app while pinged are not reopened", async () => {
      await openTerminal();
      show(false);
      await t.invoke("close_terminal", { id: "t1" });
      await wait(4000);
      expect(FakeSocket.all).toHaveLength(1);
    });
  });
});

describe("commands waiting when the page becomes visible", () => {
  beforeEach(() => load());

  async function closeOldSocket(openFor: number) {
    const ws = await openTerminal();
    later(openFor);
    hold("/sw.js");
    ws.drop();
  }

  it("are cancelled when a terminal socket had closed, and later commands still go", async () => {
    await closeOldSocket(10_001);
    hold("/call/start");
    const answer = t.invoke("start");
    await settle();
    show(true);
    show(false);
    await expect(answer).rejects.toBe(t.UNREACHABLE);
    expect(entries("commands cancelled")).toMatchObject([{ text: "1 still waiting when the page became visible", ctx: { calls: 1 } }]);
    expect(kinds()).not.toContain("command failed");
    reply("/call/next", { status: 200, body: '"ok"' });
    await expect(t.invoke("next")).resolves.toBe("ok");
  });

  it("are kept when no terminal socket had closed after 10 s open", async () => {
    await closeOldSocket(10_000);
    const h = hold("/call/start");
    const answer = t.invoke("start");
    await settle();
    show(false);
    h.answer(200, '"done"');
    await expect(answer).resolves.toBe("done");
    expect(kinds()).not.toContain("commands cancelled");
  });

  it("are not counted when there are none", async () => {
    await closeOldSocket(10_001);
    show(false);
    expect(kinds()).not.toContain("commands cancelled");
  });
});
