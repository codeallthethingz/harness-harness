// Lets the installed phone app open while the Mac cannot be reached: a page load that fails, or gets Tailscale's
// error page (5xx) because Harness is not running, gets the page below instead of the browser's own error.
// Nothing else is touched or cached: the app's pages, scripts, commands and terminals always come from the Mac.
// The page lives in this script, which the browser keeps with the worker, so a changed page arrives with a changed
// script and needs no cache of its own. Registered from src/transport.ts.
// It also shows the notifications the Mac sends (at the end).

// Same text as src/Offline.tsx, which this static file cannot import: change both.
// Its check is checkConnection's in src/transport.ts: 200 or 401 means Harness answered (401 opens the pairing page).
const OFFLINE = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="dark">
<meta name="theme-color" content="#1c1c1e">
<title>Can't connect to Harness</title>
<style>
body { margin: 0; font: 16px system-ui, sans-serif; background: #1c1c1e; color: #e7e5e4;
  padding: calc(24px + env(safe-area-inset-top)) calc(20px + env(safe-area-inset-right))
    calc(24px + env(safe-area-inset-bottom)) calc(20px + env(safe-area-inset-left)); }
h1 { margin: 0 0 16px; font-size: 22px; font-weight: 600; }
ul { padding-left: 20px; line-height: 1.6; }
.muted { color: #a8a29e; }
button { font: inherit; min-height: 44px; padding: 0 20px; background: none; color: #60a5fa;
  border: 1px solid #60a5fa; border-radius: 4px; }
details { margin-top: 24px; }
summary { min-height: 44px; display: flex; align-items: center; color: #60a5fa; }
pre { max-height: 40vh; overflow: auto; font-size: 12px; white-space: pre-wrap; overflow-wrap: anywhere;
  border: 1px solid #44403c; border-radius: 4px; padding: 8px; }
</style>
</head>
<body>
<h1>Can't connect to Harness</h1>
<p>Check that:</p>
<ul>
<li>Tailscale is connected on this phone.</li>
<li>Your laptop is on and connected.</li>
<li>Harness is running on your laptop.</li>
</ul>
<p class="muted">Trying again every 5 seconds…</p>
<button id="try">Try now</button>
<details open>
<summary>Why?</summary>
<button id="copy">Copy</button> <span id="copied" class="muted" role="status"></span>
<p>This page loads when the Harness page itself could not. Its log, with the app's own, is below.</p>
<pre id="log"></pre>
</details>
<script>
const button = document.getElementById("try");
async function check() {
  button.disabled = true;
  button.textContent = "Trying…";
  try {
    const res = await fetch("/sw.js", { cache: "no-store", signal: AbortSignal.timeout(4000) });
    if (res.ok || res.status === 401) return location.replace("/");
    log("offline page check failed", "HTTP " + res.status);
  } catch (e) {
    log("offline page check failed", e.name === "TimeoutError" ? "timeout after 4 s" : "network error (" + e.name + ")");
  }
  button.disabled = false;
  button.textContent = "Try now";
}
button.onclick = check;
setInterval(() => document.hidden || check(), 5000);
document.addEventListener("visibilitychange", () => document.hidden || check());
addEventListener("online", check);
// The connection log src/connlog.ts keeps (same key and entry shape), so both pages' entries end up in one list.
// Only fixed text is added here: no URL, host or error message (see the privacy rule there).
const KEY = "harness-connection-log";
let entries = [];
try { entries = JSON.parse(localStorage.getItem(KEY)) || []; } catch {}
const line = (e) => new Date(e.at).toISOString() + " " + e.kind + (e.text ? ": " + e.text : "");
function log(kind, text) {
  entries = [...entries, { at: Date.now(), up: Math.round(performance.now()), kind, text }].slice(-200);
  try { localStorage.setItem(KEY, JSON.stringify(entries)); } catch {}
  document.getElementById("log").textContent = entries.map(line).reverse().join("\\n");
}
log("offline page shown", location.protocol.slice(0, -1) + ", " + (navigator.onLine ? "online" : "offline"));
document.getElementById("copy").onclick = async () => {
  const text = "Harness connection log from the offline page, copied " + new Date().toISOString() + "\\n" +
    navigator.userAgent + "\\n\\n" + document.getElementById("log").textContent;
  let ok = true;
  try { await navigator.clipboard.writeText(text); } catch {
    const area = Object.assign(document.createElement("textarea"), { value: text, readOnly: true });
    area.style.cssText = "position: fixed; left: -9999px";
    document.body.append(area);
    area.select();
    area.setSelectionRange(0, text.length);
    ok = document.execCommand("copy");
    area.remove();
  }
  document.getElementById("copied").textContent = ok ? "Copied" : "Could not copy the log.";
};
</script>
</body>
</html>
`;

const offline = () => new Response(OFFLINE, { headers: { "Content-Type": "text/html; charset=utf-8" } });

// A new version takes over open pages at once, so a fix reaches phones without closing the app.
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (e) => e.waitUntil(self.clients.claim()));

self.addEventListener("fetch", (e) => {
  if (e.request.mode !== "navigate") return;
  e.respondWith(fetch(e.request).then((res) => (res.status >= 500 ? offline() : res), offline));
});

// A notification from Harness on the Mac (src-tauri/src/push.rs): one line as body, shown alone as the notification's
// title, and what a tap opens: { project } for that project's page, plus { pr, repo } for a pull request in it or
// { item } for the queue worker that asked. Without `badge` Android shows Chrome's logo in the status bar.
self.addEventListener("push", (e) => {
  let m = {};
  try {
    m = e.data.json();
  } catch {}
  const open = m.open && typeof m.open === "object" ? new URLSearchParams(m.open).toString() : "";
  e.waitUntil(self.registration.showNotification(m.body || "Harness", { icon: "/icon-192.png", badge: "/badge-96.png", data: { open } }));
});

// A tap on it brings an open Harness page forward, or opens one; either way the page is told what to open (App.tsx
// checks it against what it has loaded). Notifications shown by an older version of this script carry nothing.
self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  const open = typeof e.notification.data?.open === "string" ? e.notification.data.open : "";
  e.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((all) => {
      if (!all.length) return self.clients.openWindow(open ? "/#" + open : "/");
      if (open) all[0].postMessage({ open });
      return all[0].focus();
    }),
  );
});
