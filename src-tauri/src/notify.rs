//! Tells the user when a project's Orchestrator asks a question or finishes a turn, and when the checks of a pull
//! request they wrote or review fail or pass. State is kept in memory only: the first pass after the app starts, and
//! a session or pull request seen for the first time, only record.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::{db, git, sessions, with_db, Db};

/// The setting for notifications on this Mac; on unless saved as "false".
pub const MAC: &str = "notify_mac";

/// Hands one notification's text to every sender.
pub fn send(app: &AppHandle, text: &str) {
    mac(app, text);
}

fn mac(app: &AppHandle, text: &str) {
    let on = with_db(&app.state::<Db>(), |c| db::get_setting(c, MAC)).ok().flatten().as_deref() != Some("false");
    let focused = app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false);
    if on && !focused {
        let _ = app.notification().builder().title("Harness").body(text).show();
    }
}

/// Starts the two loops, each on its own thread: sessions every 5 seconds, pull requests every 60.
pub fn watch(app: AppHandle) {
    let a = app.clone();
    std::thread::spawn(move || {
        let mut seen = HashMap::new();
        loop {
            seen = check_sessions(&a, &seen);
            std::thread::sleep(Duration::from_secs(5));
        }
    });
    std::thread::spawn(move || {
        let mut seen = HashMap::new();
        loop {
            check_pull_requests(&app, &mut seen);
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

/// (working, asking)
type Turn = (bool, bool);

/// The event for an Orchestrator whose state went from `old` (None: not seen before) to `new`.
fn session_event(old: Option<Turn>, new: Turn) -> Option<&'static str> {
    let ((was_working, was_asking), (working, asking)) = (old?, new);
    if asking && !was_asking {
        Some("needs an answer")
    } else if was_working && !working && !asking {
        Some("finished")
    } else {
        None
    }
}

/// The event for a pull request whose check state went from `old` (None: not seen before) to `new`.
fn checks_event(old: Option<&str>, new: &str) -> Option<&'static str> {
    match (old?, new) {
        (o, "failed") if o != "failed" => Some("checks failed"),
        ("pending" | "failed", "passed") => Some("checks passed"),
        _ => None,
    }
}

/// Compares each project's Orchestrator with `seen` (by project id and process id) and returns what it saw now.
fn check_sessions(app: &AppHandle, seen: &HashMap<(String, u32), Turn>) -> HashMap<(String, u32), Turn> {
    let mut now = HashMap::new();
    let (Ok(projects), Ok(home)) = (with_db(&app.state::<Db>(), |c| db::list_projects(c, true)), crate::home(app)) else {
        return seen.clone();
    };
    let records = sessions::list(&home.join(".claude"));
    for p in projects.iter().filter(|p| !p.archived) {
        let Some(tmux) = crate::running_orchestrator(&projects, p) else { continue };
        let Some(s) = orchestrator_record(&records, &tmux) else { continue };
        let key = (p.id.clone(), s.pid);
        let turn = (s.working, s.asking);
        if let Some(what) = session_event(seen.get(&key).copied(), turn) {
            send(app, &format!("{}: {what}", p.name));
        }
        now.insert(key, turn);
    }
    now
}

// shortcut: a copy of send_task's lookup; call main.rs's shared `orchestrator_record` once it is on main.
/// The Orchestrator's Claude session in its tmux session `tmux`, as the page finds it: the one named `-orchestrator`,
/// else any Claude in that tmux session.
fn orchestrator_record<'a>(records: &'a [sessions::Session], tmux: &str) -> Option<&'a sessions::Session> {
    let in_session = |s: &&sessions::Session| s.tmux_session.as_deref() == Some(tmux);
    records
        .iter()
        .filter(in_session)
        .find(|s| s.name.as_deref().is_some_and(|n| n.ends_with("-orchestrator")))
        .or_else(|| records.iter().find(in_session))
}

/// Compares the check state of each pull request marked `involved` in each project folder's repository with `seen`
/// (by `origin` URL and number), and records the new state there. A repository whose list cannot be read keeps its
/// old entries.
// shortcut: entries for closed pull requests stay in `seen` until the app quits; prune them if that ever matters.
fn check_pull_requests(app: &AppHandle, seen: &mut HashMap<(String, u64), String>) {
    let Ok(projects) = with_db(&app.state::<Db>(), |c| db::list_projects(c, false)) else { return };
    let mut done = HashSet::new();
    for p in &projects {
        for f in &p.folders {
            // No origin: not a repository, or nothing to ask GitHub about. Folders sharing a repository read it once.
            let Some(repo) = origin(&f.path).filter(|r| done.insert(r.clone())) else { continue };
            let Some(prs) = pull_requests(&f.path) else { continue };
            for pr in prs.as_array().into_iter().flatten().filter(|pr| pr["involved"] == true) {
                let (Some(n), Some(state)) = (pr["number"].as_u64(), pr["checks"]["state"].as_str()) else { continue };
                let old = seen.insert((repo.clone(), n), state.to_string());
                if let Some(what) = checks_event(old.as_deref(), state) {
                    send(app, &format!("{}: #{n} {what}", p.name));
                }
            }
        }
    }
}

/// The repository's open pull requests, as `git::pull_requests` gives them; None when gh fails (a remote that is not
/// GitHub, no network).
// shortcut: one gh call per repository per pass; read the shared per-repository cache instead once it is on main.
fn pull_requests(folder: &str) -> Option<serde_json::Value> {
    git::pull_requests(Path::new(folder)).ok()
}

/// The folder's `origin` remote URL; None when it is not a git repository or has no `origin`.
fn origin(folder: &str) -> Option<String> {
    let out = Command::new("git").args(["remote", "get-url", "origin"]).current_dir(folder).stdin(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}
