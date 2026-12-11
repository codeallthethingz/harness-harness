import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { connection, invoke, isRemote, WELCOME_KEY } from "./transport";
import qrcode from "qrcode-generator";

// What this phone is, for the Mac's list of phones getting notifications: "iPhone (Safari)".
function phoneLabel() {
  const ua = navigator.userAgent;
  const device = /iPhone/.test(ua) ? "iPhone" : /Android/.test(ua) ? "Android" : /iPad/.test(ua) || navigator.maxTouchPoints > 1 ? "iPad" : "Phone";
  const browser = /CriOS|Chrome/.test(ua) ? "Chrome" : /FxiOS|Firefox/.test(ua) ? "Firefox" : /Safari/.test(ua) ? "Safari" : "browser";
  return `${device} (${browser})`;
}

type PushState = "loading" | "unsupported" | "insecure" | "home-screen" | "blocked" | "off" | "on";

// On iPhone and iPad, Web Push works only in a page added to the Home Screen; there the page runs standalone.
const ios = /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const standalone = matchMedia("(display-mode: standalone)").matches || (navigator as { standalone?: boolean }).standalone === true;

async function pushState(): Promise<PushState> {
  if (!isSecureContext) return "insecure";
  if (ios && !standalone) return "home-screen";
  if (!("serviceWorker" in navigator) || !("PushManager" in window) || !("Notification" in window)) return "unsupported";
  if (Notification.permission === "denied") return "blocked";
  const sub = await (await navigator.serviceWorker.ready).pushManager.getSubscription();
  const status = sub && (await invoke<{ subscribed: boolean }>("push_status", { endpoint: sub.endpoint }));
  return Notification.permission === "granted" && status?.subscribed ? "on" : "off";
}

// Call straight from a tap: Safari refuses a permission request that is not.
async function turnOnPush() {
  if ((await Notification.requestPermission()) !== "granted") return;
  const { key } = await invoke<{ key: number[] }>("push_status", { endpoint: null });
  const push = (await navigator.serviceWorker.ready).pushManager;
  const sub = (await push.getSubscription()) ?? (await push.subscribe({ userVisibleOnly: true, applicationServerKey: new Uint8Array(key) }));
  const { endpoint, keys } = sub.toJSON();
  // Kept in this browser so the Mac replaces this phone's entry when it subscribes again with a new endpoint.
  let device = localStorage.getItem("pushDevice");
  if (!device) localStorage.setItem("pushDevice", (device = crypto.randomUUID()));
  await invoke("push_subscribe", { endpoint, p256dh: keys?.p256dh, auth: keys?.auth, label: phoneLabel(), device });
}

// The phone's own notifications (src-tauri/src/push.rs), saved at once. Asking for permission must come from a tap,
// so nothing is asked until Turn on notifications is pressed.
function PhoneNotifications() {
  const [state, setState] = useState<PushState>("loading");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const check = async () => setState(await pushState());
  useEffect(() => void check().catch((e) => (setError(String(e)), setState("off"))), []);

  async function run(call: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await call();
      await check();
    } catch (e) {
      setError(String(e));
    }
    setBusy(false);
  }

  const turnOn = () => run(turnOnPush);

  const turnOff = () =>
    run(async () => {
      const sub = await (await navigator.serviceWorker.ready).pushManager.getSubscription();
      if (!sub) return;
      await invoke("push_unsubscribe", { endpoint: sub.endpoint });
      await sub.unsubscribe();
    });

  const text: Record<PushState, string> = {
    loading: "",
    unsupported: "This browser cannot show notifications from Harness.",
    insecure: "Notifications need Harness's https:// address, shown under Pair phone on the Mac. Open that address instead.",
    "home-screen":
      "To get notifications on an iPhone, first add Harness to the Home Screen: tap Share, then Add to Home Screen, and open it from there.",
    blocked: "Notifications are blocked for this page. Allow them in the phone's settings, then come back here.",
    off: "Get a notification on this phone when an agent working on a project asks a question, and when a pull request is ready to merge.",
    on: "Notifications are on for this phone.",
  };
  return (
    <div className="accounts">
      <h3>Notifications</h3>
      <p className="muted" role="status">
        {text[state]}
      </p>
      {state === "off" && (
        <button className="close" disabled={busy} onClick={turnOn}>
          Turn on notifications
        </button>
      )}
      {state === "on" && (
        <button className="close" disabled={busy} onClick={turnOff}>
          Turn off
        </button>
      )}
      {error && <p className="error">{error}</p>}
    </div>
  );
}

// Chrome on Android offers installing the page through this event, which can fire before the app has drawn; kept
// for the welcome dialog's Install button. Cancelled only while that dialog may still show, so it holds Chrome's own
// install banner back only then.
type InstallPrompt = Event & { prompt: () => Promise<{ outcome: string }> };
let installPrompt: InstallPrompt | null = null;
const installListeners = new Set<() => void>();
if (isRemote)
  addEventListener("beforeinstallprompt", (e) => {
    if (localStorage.getItem(WELCOME_KEY)) return;
    e.preventDefault();
    installPrompt = e as InstallPrompt;
    installListeners.forEach((l) => l());
  });

// Shown once per phone (and once more in an iPhone's Home Screen app, which has its own storage), and again after each
// new pairing: add Harness to the home screen, then turn on notifications. Closing it at any step, Escape included,
// skips the rest until the next pairing. Gone
// while "Can't connect" covers the app, and back at the step it was on once the Mac answers.
function PhoneWelcome() {
  const reachable = useSyncExternalStore(connection.subscribe, connection.reachable);
  const [done, setDone] = useState(() => !!localStorage.getItem(WELCOME_KEY));
  const [push, setPush] = useState<PushState>("loading");
  const [step, setStep] = useState<"home" | "notify">(standalone ? "notify" : "home");
  const [prompt, setPrompt] = useState(installPrompt);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const first = useRef(true);
  const finish = () => (localStorage.setItem(WELCOME_KEY, "1"), setDone(true));

  useEffect(() => {
    if (done) return;
    const l = () => setPrompt(installPrompt);
    installListeners.add(l);
    pushState().then(setPush, () => setPush("off"));
    return () => void installListeners.delete(l);
  }, [done]);
  // Installed already and notifications on (or impossible here): nothing to offer.
  const skipNotify = push === "on" || push === "unsupported";
  useEffect(() => {
    if (!done && push !== "loading" && standalone && skipNotify) finish();
  }, [done, push]);
  const show = !done && reachable && isSecureContext && push !== "loading" && !(standalone && skipNotify);
  useEffect(() => {
    if (show) dialog.current?.showModal();
  }, [show]);
  // A new step's title takes focus, so a screen reader reads the step and its title.
  useEffect(() => {
    if (first.current) first.current = false;
    else title.current?.focus();
  }, [step]);
  if (!show) return null;

  const steps = (standalone ? 0 : 1) + (skipNotify ? 0 : 1);
  const n = step === "home" ? 1 : steps;
  const next = () => (skipNotify ? dialog.current?.close() : setStep("notify"));
  const install = async () => {
    const p = prompt!;
    installPrompt = null;
    setPrompt(null);
    if ((await p.prompt()).outcome === "accepted") next();
  };
  const turnOn = async () => {
    setBusy(true);
    setError(null);
    try {
      await turnOnPush();
      const s = await pushState();
      if (s === "on") return dialog.current?.close();
      setPush(s);
    } catch (e) {
      setError(String(e));
    }
    setBusy(false);
  };

  return (
    <dialog ref={dialog} className="connect welcome" aria-labelledby="welcome-title" onClose={finish}>
      <h2 id="welcome-title" ref={title} tabIndex={-1}>
        {steps > 1 && <span className="welcome-step">{`Step ${n} of ${steps}`}</span>}
        {step === "home" ? "Add Harness to your home screen" : "Notifications"}
      </h2>
      {step === "home" && ios && (
        <>
          <p>Harness then opens from an icon on your Home Screen, like an app, without the browser around it.</p>
          <ol>
            <li>
              Tap the Share button: a square with an arrow pointing up. If you don't see it, tap the button with three
              dots first.
            </li>
            <li>Tap Add to Home Screen. You may need to scroll down, or tap View More, to find it.</li>
            <li>Tap Add, then open Harness from its new icon on your Home Screen.</li>
          </ol>
          <p>
            The Home Screen app keeps its data apart from this browser, so it may ask you to pair again. Enter the
            pairing token shown under Pair phone in Harness on your Mac.
          </p>
        </>
      )}
      {step === "home" && !ios && prompt && (
        <p>Install Harness on this phone so it opens from an icon on your home screen, like an app.</p>
      )}
      {step === "home" && !ios && !prompt && (
        <p>To open Harness from an icon on your home screen, choose Install app or Add to Home Screen in this browser's menu.</p>
      )}
      {step === "notify" && (
        <>
          <p>
            Harness can tell you on this phone when an agent working on a project asks you a question, and when a pull request
            you wrote or review opens or its checks fail or pass.
          </p>
          <p>Nothing else sends one, so routine work in your projects stays quiet.</p>
          {push === "home-screen" ? (
            <p>On an iPhone, notifications work only in Harness opened from the Home Screen. Add it there first, then turn them on in the Home Screen app.</p>
          ) : push === "blocked" ? (
            <p>Notifications are blocked for this page. Allow them in the phone's settings, then turn them on in Settings in Harness.</p>
          ) : (
            <p>You can turn them on or off later in Settings.</p>
          )}
        </>
      )}
      {error && <p className="error">{error}</p>}
      <div className="settings-row settings-actions">
        {step === "home" && (
          <>
            <button type="button" className="close" onClick={() => dialog.current?.close()}>
              Skip
            </button>
            {!ios && prompt && (
              <button type="button" className="close" onClick={install}>
                Install
              </button>
            )}
            <button type="button" className="close" data-primary onClick={next}>
              {skipNotify ? "Done" : "Next"}
            </button>
          </>
        )}
        {step === "notify" && push === "home-screen" && (
          <>
            <button type="button" className="close" onClick={() => setStep("home")}>
              Back
            </button>
            <button type="button" className="close" data-primary onClick={() => dialog.current?.close()}>
              Done
            </button>
          </>
        )}
        {step === "notify" && push === "off" && (
          <>
            <button type="button" className="close" disabled={busy} onClick={() => dialog.current?.close()}>
              Not now
            </button>
            <button type="button" className="close" disabled={busy} data-primary onClick={turnOn}>
              Turn on notifications
            </button>
          </>
        )}
        {step === "notify" && push === "blocked" && (
          <button type="button" className="close" data-primary onClick={() => dialog.current?.close()}>
            Done
          </button>
        )}
      </div>
    </dialog>
  );
}

// A phone getting notifications (push.rs); its push address and keys stay on the Mac.
type PushPhone = { id: number; label: string; added_at: string };

type RemoteStatus = {
  on: boolean;
  url: string | null;
  https_url: string | null;
  https_error: string | null;
  token: string;
  error: string | null;
};

// Phone access (see remote.rs). Changes apply at once rather than on Save, since the address and token shown come
// from the server that switching it on starts. Checked again every few seconds, so Tailscale starting shows up.
function PairPhoneDialog({ onClose }: { onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [phones, setPhones] = useState<PushPhone[]>([]);
  const [error, setError] = useState<string | null>(null);
  const url = status?.https_url ?? status?.url;
  const run = (call: Promise<RemoteStatus>) =>
    call.then((s) => (setStatus(s), setError(null)), (e) => setError(String(e))).then(() => invoke<PushPhone[]>("push_phones").then(setPhones, () => {}));
  // Focus goes back here on close, as in SettingsForm.
  const [before] = useState(() => document.activeElement as HTMLElement | null);
  useEffect(() => {
    dialog.current?.showModal();
    const check = () => run(invoke<RemoteStatus>("remote_access"));
    check();
    const timer = setInterval(check, 5000);
    return () => (clearInterval(timer), before?.focus());
  }, [before]);
  return (
    <dialog ref={dialog} className="connect pair" aria-labelledby="pair-title" onClose={onClose}>
      <h2 id="pair-title">Pair phone</h2>
      <p>Use Harness from your phone. Both need Tailscale on, signed in to the same network.</p>
      {status && !status.on && (
        <div className="pair-main">
          <button className="primary" data-primary onClick={() => run(invoke<RemoteStatus>("set_remote_access", { on: true }))}>
            Turn on phone access
          </button>
        </div>
      )}
      {status?.on &&
        (url ? (
          <div className="pair-main">
            <PairingCode link={`${url}#${status.token}`} />
            <div>
              <p>Scan with the phone's camera, or open this on the phone:</p>
              <p>
                <strong>{url}</strong>
              </p>
              <p>
                and enter the pairing token: <code>{status.token}</code>
              </p>
              {status.https_url ? (
                <p className="muted">
                  Android: to keep it on the home screen, open the address in Chrome and choose Install app from the menu.
                </p>
              ) : (
                <p className="muted" role="status">
                  Not HTTPS, so it cannot be installed as an app on the phone. {status.https_error}
                </p>
              )}
            </div>
          </div>
        ) : (
          <p className="error" role="status">
            {status.error ?? "Tailscale is not running on this Mac, so the phone cannot connect. Start it; this updates within seconds."}
          </p>
        ))}
      {error && <p className="error">{error}</p>}
      <div className="pair-more">
        {status?.on && (
          <div className="settings-row">
            <label>
              Allow access from my phone over Tailscale
              <input
                type="checkbox"
                role="switch"
                className="switch"
                aria-describedby="phone-help"
                checked
                onChange={() => run(invoke<RemoteStatus>("set_remote_access", { on: false }))}
              />
            </label>
          </div>
        )}
        <p id="phone-help" className="muted">
          The phone's browser can then do all this window does, including typing into terminals. Only devices on your
          Tailscale network that enter the pairing token can reach it. Applies at once.
        </p>
        {status?.on && url && (
          <>
            <div className="settings-row">
              <button className="close" onClick={() => run(invoke<RemoteStatus>("new_remote_token"))}>
                Make a new token
              </button>
              <span className="muted">
                Anyone who sees or photographs the code or token can pair a phone. A new token unpairs phones using the old
                one and stops their notifications.
              </span>
            </div>
            <h3>Phones getting notifications</h3>
            {phones.length ? (
              <ul className="list accounts-list">
                {phones.map((p) => (
                  <li key={p.id} className="settings-row">
                    <span>
                      <span className="orb" role="img" aria-label="Connected" />
                      {p.label}, added {new Date(p.added_at).toLocaleDateString()}
                    </span>
                    <button
                      className="close"
                      aria-label={`Remove ${p.label}`}
                      onClick={() => run(invoke("remove_push_phone", { id: p.id }).then(() => invoke<RemoteStatus>("remote_access")))}
                    >
                      Remove
                    </button>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="muted">None. On the phone, in Harness: Settings, then Turn on notifications.</p>
            )}
            {import.meta.env.DEV && (
              <p className="muted">
                This is a development build, so the phone gets the page in <code>dist/</code>, which{" "}
                <code>npm run dev</code> rebuilds whenever the UI changes. Reload the phone's page after a change.
              </p>
            )}
          </>
        )}
      </div>
      <div className="settings-row settings-actions">
        <button className="close" data-primary onClick={() => dialog.current?.close()}>
          Close
        </button>
      </div>
    </dialog>
  );
}

// The pairing link as a QR code. The token rides in the fragment (after #), which the browser never sends to the
// server; the pairing page reads it from there (PAIR_PAGE in remote.rs). Encoded here, so the token goes nowhere else.
function PairingCode({ link }: { link: string }) {
  const { size, path } = useMemo(() => {
    const qr = qrcode(0, "M");
    qr.addData(link);
    qr.make();
    const n = qr.getModuleCount();
    let path = "";
    for (let r = 0; r < n; r++) for (let c = 0; c < n; c++) if (qr.isDark(r, c)) path += `M${c + 4} ${r + 4}h1v1h-1z`;
    return { size: n + 8, path }; // 4 modules of quiet zone on each side
  }, [link]);
  // A whole number of CSS pixels per module keeps the edges sharp: about 160 to 200 px for this link's length.
  const px = size * Math.max(3, Math.round(170 / size));
  return (
    <svg className="pairing-code" role="img" aria-label="QR code for pairing your phone" width={px} height={px} viewBox={`0 0 ${size} ${size}`} shapeRendering="crispEdges">
      <rect width={size} height={size} fill="#fff" />
      <path d={path} fill="#000" />
    </svg>
  );
}

export { PairPhoneDialog, PhoneNotifications, PhoneWelcome };
