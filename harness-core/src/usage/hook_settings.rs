//! The Claude Code settings that make this binary every session's status line and hooks.

use super::*;

/// The `--settings` JSON that makes `command_binary` the status line, the rate-limit hook, the hook of every other failed
/// turn, the hook of every turn's end and the hook of every compaction's start, writing into `dir`, and lets sandboxed
/// commands reach the secrets socket and kache's (`unix_sockets`) and write where builds write (`writable_paths`).
pub fn settings(dir: &Path) -> Result<String, String> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let exe = crate::command_binary(std::env::current_exe().map_err(|e| e.to_string())?);
    let run = |what: &str| {
        format!(
            "{} {what} {}",
            crate::tmux::shell_quote(&exe.to_string_lossy()),
            crate::tmux::shell_quote(&dir.to_string_lossy())
        )
    };
    Ok(json!({
        "statusLine": { "type": "command", "command": run("statusline") },
        "hooks": { "StopFailure": [
            { "matcher": "rate_limit", "hooks": [{ "type": "command", "command": run("limit-hit") }] },
            // No matcher: every error type, the usage limit too.
            { "hooks": [{ "type": "command", "command": run("stop-failure") }] }
        ], "Stop": [
            // The end of every turn that did not fail.
            { "hooks": [{ "type": "command", "command": run("turn-end") }] }
        ], "PreCompact": [
            // No matcher: `auto` and `manual` alike.
            { "hooks": [{ "type": "command", "command": run("compact-start") }] }
        ] },
        "sandbox": {
            // So `harness secret request` reaches the app from a sandboxed Bash command.
            "network": { "allowUnixSockets": unix_sockets(&home) },
            "filesystem": { "allowWrite": writable_paths(&home) }
        }
    })
    .to_string())
}

/// The sockets a sandboxed command may connect to, under `home`: the secrets socket, for `harness secret request`, and
/// those of kache's background process, for a build that compiles through kache.
pub(super) fn unix_sockets(home: &Path) -> Vec<String> {
    let kache = crate::kache::socket_paths(home).map(|p| p.to_string_lossy().into_owned());
    crate::secrets::socket_paths().into_iter().chain(kache).collect()
}

/// Where a sandboxed command may write besides its working folder, under `home`: cargo's registry and git checkouts in
/// `~/.cargo`, the build caches a slot's `target` links to (git `caches_root`), outside the slot, the servers' copies
/// of working trees (`servers::servers_root`), which `harness server` makes and its server writes in, and kache's store
/// and logs (`kache::writable_paths`).
pub(super) fn writable_paths(home: &Path) -> Vec<String> {
    let folders = [home.join(".cargo"), crate::git::caches_root(home), crate::servers::servers_root(home)];
    folders.into_iter().chain(crate::kache::writable_paths(home)).map(|p| p.to_string_lossy().into_owned()).collect()
}
