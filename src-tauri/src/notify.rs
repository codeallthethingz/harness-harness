//! Tells the user, on this Mac and on subscribed phones (push.rs), when a project's Orchestrator asks a question, and
//! when a pull request they wrote or review is opened (or newly asks for their review) or its checks fail or pass: the
//! project's name as the title, the question or the pull request's number, event and title as the body. State is kept in memory only: the first pass after the
//! app starts, a session seen for the first time and a repository's first read only record.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::{db, git, sessions, with_db, Db};

/// The setting for notifications on this Mac; on unless saved as "false".
pub const MAC: &str = "notify_mac";

/// Hands one notification to every sender: `title` the project's name, `body` from `one_line`. Phones get every
/// one, even while this Mac's window is focused or its own notifications are off. `open` is what a tap on a phone
/// opens (public/sw.js, then App.tsx): `{ project }` for its Orchestrator, plus `pr` and `repo` (`owner/name`) for a
/// pull request. Identifiers only: the page checks them against what it has loaded.
pub fn send(app: &AppHandle, title: &str, body: &str, open: serde_json::Value) {
    crate::push::send(app, title, body, &open);
    mac(app, title, body);
}

fn mac(app: &AppHandle, title: &str, body: &str) {
    let on = with_db(&app.state::<Db>(), |c| db::get_setting(c, MAC)).ok().flatten().as_deref() != Some("false");
    let focused = app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false);
    if on && !focused {
        let _ = app.notification().builder().title(title).body(body).show();
    }
}

/// How often each repository's pull requests are read: one `gh pr list` costs 4 of GitHub's 5,000 GraphQL points an hour.
const PR_PASS: Duration = Duration::from_secs(5 * 60);

/// Starts the loops, each on its own thread: sessions every 5 seconds, pull requests every `PR_PASS`, and Slack's.
pub fn watch(app: AppHandle) {
    crate::slack::watch(app.clone());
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
        }
    });
}

/// Whether an Orchestrator whose `asking` went from `old` (None: not seen before) to `asking` has just asked.
fn starts_asking(old: Option<bool>, asking: bool) -> bool {
    old == Some(false) && asking
}

/// `text` as one notification's body: control characters and runs of whitespace as one space, trimmed, at most 200
/// characters (Unicode scalar values) with "…" when cut. "" when nothing is left.
fn one_line(text: &str) -> String {
    let spaced: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let flat = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 200 {
        return flat;
    }
    format!("{}…", flat.chars().take(199).collect::<String>().trim_end())
}

/// The event for an involved pull request whose check state went from `old` to `new`. `old` is None when it was not
/// in the repository's last list as involved; `first` is the repository's first read, which only records.
fn pull_request_event(first: bool, old: Option<&str>, new: &str) -> Option<&'static str> {
    match (first, old, new) {
        (true, ..) => None,
        (false, None, _) => Some("opened"),
        (false, Some(o), "failed") if o != "failed" => Some("checks failed"),
        (false, Some("pending" | "failed"), "passed") => Some("checks passed"),
        _ => None,
    }
}

/// Compares each project's Orchestrator with `seen` (by project id and process id) and returns what it saw now.
fn check_sessions(app: &AppHandle, seen: &HashMap<(String, u32), bool>) -> HashMap<(String, u32), bool> {
    let mut now = HashMap::new();
    let (Ok(projects), Ok(home)) = (with_db(&app.state::<Db>(), |c| db::list_projects(c, true)), crate::home(app)) else {
        return seen.clone();
    };
    let records = sessions::list(&home.join(".claude"));
    for p in projects.iter().filter(|p| !p.archived) {
        let Some(tmux) = crate::running_orchestrator(&projects, p) else { continue };
        let Some(s) = crate::orchestrator_record(&records, p, &tmux) else { continue };
        let key = (p.id.clone(), s.pid);
        if starts_asking(seen.get(&key).copied(), s.asking) {
            let question = one_line(s.question.as_deref().unwrap_or(""));
            let body = if question.is_empty() { "Needs an answer" } else { question.as_str() };
            send(app, &p.name, body, serde_json::json!({ "project": p.id }));
        }
        now.insert(key, s.asking);
    }
    now
}

/// One pass, taking `PR_PASS`: compares each pull request marked `involved` in each project folder's GitHub
/// repository with `seen` (by `origin` URL, then number: its check state), and records the new state there. A
/// repository missing from `seen` has not been read yet. Each repository is read once, the reads spread across the
/// pass. A repository whose list cannot be read keeps its old entries; when GitHub reports its rate limit, the rest of
/// the pass reads nothing.
// shortcut: entries for closed pull requests stay in `seen` until the app quits; prune them if that ever matters.
fn check_pull_requests(app: &AppHandle, seen: &mut HashMap<String, HashMap<u64, String>>) {
    let start = Instant::now();
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, false)).unwrap_or_default();
    // (origin, a folder of it, its project); folders sharing a repository (worktrees, clones) count once.
    let mut repos: Vec<(String, &str, &db::Project)> = Vec::new();
    for p in &projects {
        for f in &p.folders {
            let Some(repo) = origin(&f.path).filter(|r| r.contains("github.com")) else { continue };
            if !repos.iter().any(|r| r.0 == repo) {
                repos.push((repo, f.path.as_str(), p));
            }
        }
    }
    let gap = PR_PASS / repos.len().max(1) as u32;
    for (repo, folder, project) in &repos {
        match pull_requests(folder) {
            // git.rs's sentence while GitHub's limit for this login is used up.
            Err(e) if e.contains("hourly limit") => break,
            Err(_) => {}
            Ok(prs) => {
                let first = !seen.contains_key(repo);
                let known = seen.entry(repo.clone()).or_default();
                for pr in prs.as_array().into_iter().flatten().filter(|pr| pr["involved"] == true) {
                    let (Some(n), Some(state)) = (pr["number"].as_u64(), pr["checks"]["state"].as_str()) else { continue };
                    let old = known.insert(n, state.to_string());
                    if let Some(what) = pull_request_event(first, old.as_deref(), state) {
                        let text = match pr["title"].as_str() {
                            Some(t) if !t.trim().is_empty() => format!("#{n} {what}: {t}"),
                            _ => format!("#{n} {what}"),
                        };
                        let open = serde_json::json!({ "project": project.id, "pr": n, "repo": git::owner_name(repo) });
                        send(app, &project.name, &one_line(&text), open);
                    }
                }
            }
        }
        std::thread::sleep(gap);
    }
    std::thread::sleep(PR_PASS.saturating_sub(start.elapsed()));
}

/// The repository's open pull requests from the shared cache, at most one pass old.
fn pull_requests(folder: &str) -> Result<serde_json::Value, String> {
    git::pull_requests_within(Path::new(folder), PR_PASS)
}

/// The folder's `origin` remote URL; None when it is not a git repository or has no `origin`.
pub(crate) fn origin(folder: &str) -> Option<String> {
    let out = Command::new("git").args(["remote", "get-url", "origin"]).current_dir(folder).stdin(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}
