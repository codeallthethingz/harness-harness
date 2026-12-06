// Lets the installed phone app open while the Mac cannot be reached: a page load that fails, or gets Tailscale's
// error page (5xx) because Harness is not running, gets the page below instead of the browser's own error.
// Nothing else is touched or cached: the app's pages, scripts, commands and terminals always come from the Mac.
// The page lives in this script, which the browser keeps with the worker, so a changed page arrives with a changed
// script and needs no cache of its own. Registered from src/transport.ts.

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
<script>
const button = document.getElementById("try");
async function check() {
  button.disabled = true;
  button.textContent = "Trying…";
  try {
    const res = await fetch("/sw.js", { cache: "no-store", signal: AbortSignal.timeout(4000) });
    if (res.ok || res.status === 401) return location.replace("/");
  } catch {}
  button.disabled = false;
  button.textContent = "Try now";
}
button.onclick = check;
setInterval(() => document.hidden || check(), 5000);
document.addEventListener("visibilitychange", () => document.hidden || check());
addEventListener("online", check);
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
