import { useEffect, useRef, useState, type FormEvent } from "react";
import { invoke, isRemote } from "./transport";
import { PauseIcon, PlayIcon } from "./icons";
import type { Settings } from "./settings";

// Saved at once, not with Settings' Save. The token goes from the password box to the Keychain and is never kept
// in React state; only names come back.
function ClaudeAccounts() {
  const [names, setNames] = useState<string[]>([]);
  const [name, setName] = useState("");
  const token = useRef<HTMLInputElement>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [automatic, setAutomatic] = useState<boolean | null>(null);
  const [paused, setPaused] = useState<string[]>([]);
  const reload = () =>
    Promise.all([invoke<string[]>("list_claude_accounts"), invoke<string[]>("list_paused_claude_accounts")]).then(
      ([n, p]) => {
        setNames(n);
        setPaused(p);
      },
      (e) => setError(String(e)),
    );
  useEffect(() => void reload(), []);
  useEffect(() => void invoke<Settings>("get_settings").then((s) => setAutomatic(s.automatic), (e) => setError(String(e))), []);

  const automaticSwitch = (
    <>
      <div className="settings-row">
        <label>
          <input
            type="checkbox"
            aria-describedby="automatic-help"
            disabled={automatic === null || busy}
            checked={automatic ?? true}
            onChange={(e) => {
              const on = e.target.checked;
              run(() => invoke("set_automatic", { on }).then(() => setAutomatic(on)));
            }}
          />{" "}
          Automatic
        </label>
      </div>
      <p id="automatic-help" className="muted">
        Projects run on Main login, then move to the next account below when one reaches its usage limit, and back once
        it has usage again. A project's settings or its menu can turn this on or off for that project alone.
      </p>
    </>
  );

  async function run(call: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await call();
      await reload();
    } catch (e) {
      setError(String(e));
    }
    setBusy(false);
  }

  function add(e: FormEvent) {
    e.preventDefault();
    run(async () => {
      await invoke("add_claude_account", { name, token: token.current?.value ?? "" });
      if (token.current) token.current.value = "";
      setName("");
    });
  }

  if (isRemote)
    return (
      <div className="accounts">
        <h3>Multiple Claude accounts</h3>
        {automaticSwitch}
        <ul className="list accounts-list">
          <li className="settings-row">
            <span>Main login (the account signed in on this Mac)</span>
          </li>
          {names.map((n) => (
            <li key={n} className="settings-row">
              <span>
                {n}
                {paused.includes(n) && <span className="muted"> (paused: Automatic skips it)</span>}
              </span>
            </li>
          ))}
        </ul>
        {error && <p className="error">{error}</p>}
        <p className="muted">For security reasons, you can only add or remove Claude accounts in Harness on your Mac.</p>
      </div>
    );

  return (
    <div className="accounts">
      <h3>Multiple Claude accounts</h3>
      {automaticSwitch}
      <p className="muted">With Automatic off, a project's sessions run on the account chosen in its settings.</p>
      <details className="muted">
        <summary>How to add another Claude account (Pro, Max, Team or Enterprise)</summary>
        <ol>
          <li>In your web browser, sign in to claude.ai with that account.</li>
          <li>
            In Terminal, run <code>claude setup-token</code>. It opens the browser: approve access there with that account.
          </li>
          <li>Copy the token it prints and paste it below with a short name.</li>
        </ol>
        <p>
          The token lasts one year and is stored only in this Mac's Keychain. The account signed in on this Mac stays as it
          is. Sessions on an added account cannot use Remote Control or the claude.ai connectors.
        </p>
      </details>
      <ul className="list accounts-list">
        <li className="settings-row">
          <span>Main login (the account signed in on this Mac)</span>
        </li>
        {names.map((n) => (
          <li key={n} className="settings-row">
            {confirming === n ? (
              <>
                <span>Remove {n} and delete its token from the Keychain?</span>
                <span className="accounts-confirm">
                  <button className="close" disabled={busy} onClick={() => run(() => invoke("remove_claude_account", { name: n }))}>
                    Remove
                  </button>
                  <button className="close" autoFocus disabled={busy} onClick={() => setConfirming(null)}>
                    Cancel
                  </button>
                </span>
              </>
            ) : (
              <>
                <span>
                  {n}
                  {paused.includes(n) && <span className="muted"> (paused: Automatic skips it)</span>}
                </span>
                <span className="accounts-confirm">
                  <button
                    className="close"
                    aria-label={`${paused.includes(n) ? "Resume" : "Pause"} ${n}`}
                    title={`${paused.includes(n) ? "Resume" : "Pause"} ${n}`}
                    disabled={busy}
                    onClick={() => run(() => invoke("set_claude_account_paused", { name: n, paused: !paused.includes(n) }))}
                  >
                    {paused.includes(n) ? <PlayIcon /> : <PauseIcon />}
                  </button>
                  <button className="close" aria-label={`Remove ${n}`} onClick={() => setConfirming(n)}>
                    Remove
                  </button>
                </span>
              </>
            )}
          </li>
        ))}
      </ul>
      <form className="settings-row accounts-form" onSubmit={add}>
        <input aria-label="Account name" placeholder="Name" maxLength={32} value={name} onChange={(e) => setName(e.target.value)} />
        <input ref={token} type="password" aria-label="Token" placeholder="Token" autoComplete="off" spellCheck={false} />
        <button className="close" type="submit" disabled={busy || !name.trim()}>
          Add account
        </button>
      </form>
      {error && <p className="error">{error}</p>}
    </div>
  );
}

export { ClaudeAccounts };
