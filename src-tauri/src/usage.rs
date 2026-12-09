//! Each Claude account's usage limits, as Claude Code reports them, in one file per account in a folder of the app's
//! data folder. The app binary itself is the status line and the `StopFailure` hook of every Orchestrator it starts
//! (`harness statusline <folder>` and `harness limit-hit <folder>`, see `settings`); the account comes from the
//! session's `HARNESS_ACCOUNT` (see `tmux::Launch`). The files hold percentages and times only. No Tauri.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// How long an account counts as at its limit after a refusal when Claude Code gave no reset time: the five-hour window.
const UNKNOWN_RESET: u64 = 5 * 60 * 60;
const WEEK: u64 = 7 * 24 * 60 * 60;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The `--settings` JSON that makes the running binary the status line and the rate-limit hook, writing into `dir`, and
/// lets sandboxed commands reach the secrets socket.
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
        "hooks": { "StopFailure": [{ "matcher": "rate_limit", "hooks": [{ "type": "command", "command": run("limit-hit") }] }] },
        // So `harness secret request` reaches the app from a sandboxed Bash command.
        "sandbox": { "network": { "allowUnixSockets": crate::secrets::socket_paths() } }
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

/// The latest `shares`, written by the app's usage watcher and read by the project list.
pub static SHARES: Mutex<Vec<(String, [f64; 2])>> = Mutex::new(Vec::new());

/// One transcript's price-weighted tokens by hour (unix seconds / 3600), and how far it has been read.
#[derive(Default)]
pub struct Scan {
    offset: u64,
    hours: HashMap<u64, f64>,
    /// A message is written as one line per content block, each carrying the same usage, so it is counted once.
    seen: HashSet<String>,
}

/// Each project's estimated percent of its account's five-hour and weekly limits: the account's reported use, split in
/// proportion to the weighted tokens in the transcripts of each project's folders. `projects` holds each project's id,
/// account and Claude Code transcript folders; `scans` keeps what was read, so a call reads only what was written since.
// shortcut: the account's use outside Harness is spread over its projects; subtract it if the bars read high.
// shortcut: a project that changed account mid-window is counted on its current one; split by record time if accounts change often.
pub fn shares(dir: &Path, scans: &mut HashMap<PathBuf, Scan>, projects: &[(String, String, Vec<PathBuf>)]) -> Vec<(String, [f64; 2])> {
    let now = now();
    let files: Vec<Vec<PathBuf>> = projects.iter().map(|p| p.2.iter().flat_map(|f| transcripts(f, WEEK)).collect()).collect();
    // Files no longer listed are dropped.
    let mut old = std::mem::take(scans);
    for path in files.iter().flatten() {
        if !scans.contains_key(path) {
            let mut scan = old.remove(path).unwrap_or_default();
            read_new(path, &mut scan);
            scan.hours.retain(|h, _| (h + 1) * 3600 + WEEK > now);
            scans.insert(path.clone(), scan);
        }
    }
    let used = |i: usize, start: u64| -> f64 {
        files[i].iter().flat_map(|p| &scans[p].hours).filter(|(h, _)| (*h + 1) * 3600 > start).map(|(_, t)| t).sum()
    };
    projects
        .iter()
        .enumerate()
        .map(|(i, (id, account, _))| {
            let windows = windows(dir, account);
            let share = |name: &str, length: u64| {
                let Some(&(percent, resets, _)) = windows.iter().find(|w| w.2 == name && w.1 > now) else { return 0.0 };
                let start = resets.saturating_sub(length);
                let all: f64 = projects.iter().enumerate().filter(|(_, q)| q.1 == *account).map(|(j, _)| used(j, start)).sum();
                if all > 0.0 { percent * used(i, start) / all } else { 0.0 }
            };
            (id.clone(), [share("five-hour", 5 * 60 * 60), share("weekly", WEEK)])
        })
        .collect()
}

/// The transcripts in Claude Code's folder `dir`, sub-agents' included, written within `max_age` seconds.
fn transcripts(dir: &Path, max_age: u64) -> Vec<PathBuf> {
    let list = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path());
    let subagents = list(dir).filter(|p| p.is_dir()).flat_map(|p| list(&p.join("subagents")));
    list(dir)
        .chain(subagents)
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() < max_age))
        .collect()
}

/// Adds what was written to `path` since the last read to `scan`, reading from the start again when the file got shorter.
fn read_new(path: &Path, scan: &mut Scan) {
    if std::fs::metadata(path).map_or(0, |m| m.len()) < scan.offset {
        *scan = Scan::default();
    }
    let Scan { offset, hours, seen } = scan;
    each_new_line(path, offset, |line| {
        // Most lines carry no usage, so they skip the JSON parser.
        if has(line, b"\"usage\"") {
            if let Some((hour, id, tokens)) = assistant_tokens(line).filter(|(_, id, _)| !seen.contains(id)) {
                *hours.entry(hour).or_default() += tokens;
                seen.insert(id);
            }
        }
    });
}

fn has(line: &[u8], part: &[u8]) -> bool {
    line.windows(part.len()).any(|w| w == part)
}

/// Hands `each` every whole line written to `path` from `offset` on, moving `offset` past it.
fn each_new_line(path: &Path, offset: &mut u64, mut each: impl FnMut(&[u8])) {
    let Ok(file) = std::fs::File::open(path) else { return };
    let mut reader = BufReader::new(file);
    if reader.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut line = Vec::new();
    // A line still being written has no newline yet; it is read whole next time.
    while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) && line.ends_with(b"\n") {
        *offset += line.len() as u64;
        each(&line);
        line.clear();
    }
}

/// One transcript as `pull_request_tokens` needs it, and how far it has been read.
#[derive(Default)]
pub struct TokenScan {
    offset: u64,
    /// By message and request id, as a message is written once per content block: the record's folder, branch,
    /// and its input, output, cache read and cache write tokens.
    messages: HashMap<String, (String, String, [u64; 4])>,
    /// Working-tree paths in the session's own folders, tool calls and text.
    trees: HashSet<String>,
    /// Whether this is an Orchestrator's own conversation, started with `--name <project>-orchestrator`.
    orchestrator: bool,
}

/// Scans by transcript path, so a poll reads only what was written since the last one.
pub type TokenScans = Mutex<HashMap<PathBuf, TokenScan>>;

/// The input, output, cache read and cache write tokens of the sessions in Claude Code's folders `dirs` that worked
/// on `branch` of the repository at `repo`: every message written on that branch in the repository or in its working
/// tree `tree`, and every message of a session that named `tree` in its own tool calls or text, as a teammate that
/// works there by `cd` keeps the lead's folder and branch. Orchestrators' own conversations are left out.
// shortcut: a session that worked in several working trees counts whole toward each; split by record if one agent
// takes on several pull requests.
pub fn pull_request_tokens(scans: &TokenScans, dirs: &[PathBuf], repo: &str, branch: &str, tree: Option<&str>) -> Result<[u64; 4], String> {
    let under = |p: &str, root: &str| p == root || p.strip_prefix(root).is_some_and(|r| r.starts_with('/'));
    let mut scans = scans.lock().map_err(|e| e.to_string())?;
    let mut counted: HashMap<&str, [u64; 4]> = HashMap::new();
    let paths: HashSet<PathBuf> = dirs.iter().flat_map(|d| transcripts(d, u64::MAX)).collect();
    for path in &paths {
        let scan = scans.entry(path.clone()).or_default();
        if std::fs::metadata(path).map_or(0, |m| m.len()) < scan.offset {
            *scan = TokenScan::default();
        }
        let TokenScan { offset, messages, trees, orchestrator } = scan;
        each_new_line(path, offset, |line| read_tokens(line, messages, trees, orchestrator));
    }
    for path in &paths {
        let scan = &scans[path];
        if scan.orchestrator {
            continue;
        }
        let tied = tree.is_some_and(|t| scan.trees.iter().any(|p| under(p, t)));
        for (id, (cwd, b, tokens)) in &scan.messages {
            if tied || (b == branch && (under(cwd, repo) || tree.is_some_and(|t| under(cwd, t)))) {
                counted.insert(id, *tokens);
            }
        }
    }
    Ok(counted.values().fold([0; 4], |a, t| std::array::from_fn(|i| a[i] + t[i])))
}

/// Adds one transcript line to a `TokenScan`'s parts.
fn read_tokens(line: &[u8], messages: &mut HashMap<String, (String, String, [u64; 4])>, trees: &mut HashSet<String>, orchestrator: &mut bool) {
    let path = has(line, b"/worktrees/");
    // Most lines carry none of these, so they skip the JSON parser.
    if !path && !has(line, b"\"usage\"") && !has(line, b"\"customTitle\"") {
        return;
    }
    let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
    *orchestrator |= v["customTitle"].as_str().is_some_and(|t| t.ends_with("-orchestrator"));
    let cwd = v["cwd"].as_str().unwrap_or_default();
    if path {
        let mut texts = vec![cwd];
        // Tool output and messages to the session are skipped, so a `git worktree list` or a brief naming another tree does not tie it.
        if v["type"] == "assistant" {
            crate::sessions::strings(&v["message"]["content"], &mut texts);
        }
        trees.extend(texts.iter().flat_map(|t| crate::sessions::worktree_paths(t)));
    }
    let usage = &v["message"]["usage"];
    let (true, Some(id)) = (v["type"] == "assistant" && usage.is_object(), v["message"]["id"].as_str()) else { return };
    let n = |k: &str| usage[k].as_u64().unwrap_or(0);
    let tokens = [n("input_tokens"), n("output_tokens"), n("cache_read_input_tokens"), n("cache_creation_input_tokens")];
    let key = format!("{id}/{}", v["requestId"].as_str().unwrap_or_default());
    messages.insert(key, (cwd.to_string(), v["gitBranch"].as_str().unwrap_or_default().to_string(), tokens));
}

/// The hour, message id and price-weighted tokens of an assistant record.
fn assistant_tokens(line: &[u8]) -> Option<(u64, String, f64)> {
    let v: Value = serde_json::from_slice(line).ok()?;
    if v["type"] != "assistant" {
        return None;
    }
    let usage = &v["message"]["usage"];
    let n = |k: &str| usage[k].as_f64().unwrap_or(0.0);
    // shortcut: every model is weighted alike, by its ratios of input, cache and output prices; use each model's prices if projects run on different models.
    let tokens = n("input_tokens") + 1.25 * n("cache_creation_input_tokens") + 0.1 * n("cache_read_input_tokens") + 5.0 * n("output_tokens");
    Some((hour(v["timestamp"].as_str()?)?, v["message"]["id"].as_str()?.to_string(), tokens))
}

/// The unix hour of a UTC time such as `2026-12-06T12:34:56.789Z`, by Howard Hinnant's `days_from_civil`.
fn hour(t: &str) -> Option<u64> {
    let num = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, m, d, h) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    u64::try_from((era * 146_097 + doe - 719_468) * 24 + h).ok()
}
