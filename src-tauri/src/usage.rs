//! Each Claude account's usage limits, as Claude Code reports them, in one file per account in a folder of the app's
//! data folder. The app binary itself is the status line and the `StopFailure` hook of every Orchestrator it starts
//! (`harness statusline <folder>` and `harness limit-hit <folder>`, see `settings`); the account comes from the
//! session's `HARNESS_ACCOUNT` (see `tmux::Launch`). The files hold percentages and times only. No Tauri.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// How long an account counts as at its limit after a refusal when Claude Code gave no reset time: the five-hour window.
const UNKNOWN_RESET: u64 = 5 * 60 * 60;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The `--settings` JSON that makes the running binary the status line and the rate-limit hook, writing into `dir`.
pub fn settings(dir: &Path) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let run = |what: &str| {
        format!(
            "{} {what} {}",
            crate::tmux::shell_quote(&exe.to_string_lossy()),
            crate::tmux::shell_quote(&dir.to_string_lossy())
        )
    };
    Ok(json!({
        "statusLine": { "type": "command", "command": run("statusline") },
        "hooks": { "StopFailure": [{ "matcher": "rate_limit", "hooks": [{ "type": "command", "command": run("limit-hit") }] }] }
    })
    .to_string())
}

/// The session's account if it is a name the app gave (see `accounts`): no path separators can come from it.
fn account() -> Option<String> {
    let a = std::env::var("HARNESS_ACCOUNT").ok()?;
    let ok = !a.is_empty() && a.len() <= 40 && a.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b));
    ok.then_some(a)
}

fn file(dir: &Path, account: &str, ext: &str) -> PathBuf {
    dir.join(format!("{account}.{ext}"))
}

/// Replaces `path` whole, so a reader never sees half a file.
fn write(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).and_then(|_| std::fs::write(&tmp, text)).and_then(|_| std::fs::rename(&tmp, path));
}

/// `harness <what> <dir>`, run by Claude Code; returns the exit code.
pub fn run(what: &str, dir: &Path) -> i32 {
    let mut input = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut input);
    let account = account();
    match what {
        "limit-hit" => {
            // Refused: at the limit until the most used open window resets, or for five hours when none is known.
            if let Some(a) = account {
                let now = now();
                let open = windows(dir, &a).into_iter().filter(|w| w.1 > now);
                let until = open.max_by(|x, y| x.0.total_cmp(&y.0)).map_or(now + UNKNOWN_RESET, |w| w.1);
                write(&file(dir, &a, "hit"), &until.to_string());
            }
            0
        }
        _ => {
            let data: Value = serde_json::from_slice(&input).unwrap_or(Value::Null);
            if let (Some(a), Some(limits)) = (account, data.get("rate_limits")) {
                // Only the two windows' numbers are kept.
                let pick = |w: &str| limits.get(w).map(|l| json!({ "used_percentage": l.get("used_percentage"), "resets_at": l.get("resets_at") }));
                write(&file(dir, &a, "json"), &json!({ "five_hour": pick("five_hour"), "seven_day": pick("seven_day") }).to_string());
            }
            users_status_line(&data, &input)
        }
    }
}

/// Runs the status line the user configured, if any, with the same input, its output going straight to Claude Code:
/// `--settings` replaced it for this session. Looked up as Claude Code ranks the files, local project settings first.
// shortcut: managed settings and the user's `padding` are not read; add them if someone uses them.
fn users_status_line(data: &Value, input: &[u8]) -> i32 {
    let cwd = data.get("cwd").and_then(Value::as_str).map(PathBuf::from).or_else(|| std::env::current_dir().ok());
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")));
    let mut files = Vec::new();
    if let Some(c) = &cwd {
        files.push(c.join(".claude/settings.local.json"));
        files.push(c.join(".claude/settings.json"));
    }
    if let Some(c) = &config {
        files.push(c.join("settings.json"));
    }
    let command = files.iter().find_map(|f| {
        let v: Value = serde_json::from_slice(&std::fs::read(f).ok()?).ok()?;
        v.get("statusLine")?.get("command")?.as_str().map(String::from)
    });
    let Some(command) = command else { return 0 };
    let child = Command::new("/bin/sh").args(["-c", &command]).stdin(Stdio::piped()).spawn();
    let Ok(mut child) = child else { return 1 };
    if let Some(mut s) = child.stdin.take() {
        let _ = s.write_all(input);
    }
    child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
}

/// The account's windows as last reported: (percent used, reset time, the window's name for the user).
pub fn windows(dir: &Path, account: &str) -> Vec<(f64, u64, &'static str)> {
    let usage: Value = std::fs::read(file(dir, account, "json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    [("five_hour", "five-hour"), ("seven_day", "weekly")]
        .iter()
        .filter_map(|&(w, name)| {
            let w = usage.get(w)?;
            Some((w.get("used_percentage")?.as_f64()?, w.get("resets_at")?.as_u64()?, name))
        })
        .collect()
}

/// When the account's usage comes back, if it is at a limit now: the reset of a used-up window, or the time the hook
/// wrote at a refusal.
pub fn limited_until(dir: &Path, account: &str, now: u64) -> Option<u64> {
    let full = windows(dir, account).into_iter().filter(|w| w.0 >= 100.0 && w.1 > now).map(|w| w.1).max();
    let hit = std::fs::read_to_string(file(dir, account, "hit")).ok().and_then(|t| t.trim().parse::<u64>().ok()).filter(|&t| t > now);
    full.max(hit)
}
