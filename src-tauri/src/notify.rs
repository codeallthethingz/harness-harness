//! Tells the user when a project's Orchestrator asks a question or finishes a turn, and when the checks of a pull
//! request they wrote or review fail or pass. State is kept in memory only: the first pass after the app starts, and
//! a session or pull request seen for the first time, only record.

use std::collections::{HashMap, HashSet};
use std::path::Path;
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
        let Some(s) = crate::orchestrator_record(&records, &tmux) else { continue };
        let key = (p.id.clone(), s.pid);
        let turn = (s.working, s.asking);
        if let Some(what) = session_event(seen.get(&key).copied(), turn) {
            send(app, &format!("{}: {what}", p.name));
        }
        now.insert(key, turn);
    }
    now
}

/// Compares the check state of each pull request marked `involved` in each project folder with `seen` (by folder and
/// number), and records the new state there. A folder whose list cannot be read keeps its old entries.
// shortcut: entries for closed pull requests stay in `seen` until the app quits; prune them if that ever matters.
fn check_pull_requests(app: &AppHandle, seen: &mut HashMap<(String, u64), String>) {
    let Ok(projects) = with_db(&app.state::<Db>(), |c| db::list_projects(c, false)) else { return };
    let mut done = HashSet::new();
    for p in &projects {
        // A folder in two projects is read once.
        for f in p.folders.iter().filter(|f| done.insert(f.path.clone())) {
            // Not GitHub, or not a repository: gh fails before going to the network.
            let Ok(prs) = git::pull_requests(Path::new(&f.path)) else { continue };
            for pr in prs.as_array().into_iter().flatten().filter(|pr| pr["involved"] == true) {
                let (Some(n), Some(state)) = (pr["number"].as_u64(), pr["checks"]["state"].as_str()) else { continue };
                let old = seen.insert((f.path.clone(), n), state.to_string());
                if let Some(what) = checks_event(old.as_deref(), state) {
                    send(app, &format!("{}: #{n} {what}", p.name));
                }
            }
        }
    }
}
