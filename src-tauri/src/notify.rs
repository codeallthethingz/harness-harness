//! Tells the user, on this Mac and on subscribed phones (push.rs), when a queue worker or conversation stops at a
//! question or permission prompt, and
//! when a pull request they wrote or review becomes ready to merge (`ready_to_merge`, the rule the page's "(1)" count
//! uses): the project's name as the title, the question or the pull request's number and title as the body. State is
//! kept in memory only: the first pass after the app starts, a session seen for the first time and a repository's
//! first read only record.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::{db, git, with_db, Db};

/// The setting for notifications on this Mac; on unless saved as "false".
pub const MAC: &str = "notify_mac";

/// Hands one notification to every sender: `title` the project's name, `body` from `one_line`. Phones get every
/// one, even while this Mac's window is focused or its own notifications are off. `open` is what a tap on a phone
/// opens (public/sw.js, then App.tsx): `{ project }` for its project page, plus `pr` and `repo` (`owner/name`) for a
/// pull request, or `item` for the queue worker that asked. Identifiers only: the page checks them against what it has loaded.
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

/// Starts the loops, each on its own thread: sessions every 5 seconds and pull requests every `PR_PASS`.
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
        }
    });
}

/// Whether a pane whose `asking` went from `old` (None: not seen before) to `asking` has just asked.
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

/// As App.tsx's `readyToMerge`: checks passed (or the repository has none), not a draft, no conflict with the default
/// branch, and no queue worker on its branch. `busy` is the branches of the project's queue workers, as App.tsx's
/// `workersOn` reads them.
fn ready_to_merge(pr: &serde_json::Value, busy: &[&str]) -> bool {
    matches!(pr["checks"]["state"].as_str(), Some("passed" | "none"))
        && pr["isDraft"] != true
        && pr["mergeable"] != "CONFLICTING"
        && !pr["headRefName"].as_str().is_some_and(|b| busy.contains(&b))
}

/// Compares each running queue worker and conversation (working, checks or talking, with a pane) with `seen` (by item
/// id and pane: whether its screen showed a question or permission prompt) and returns what it saw now.
fn check_sessions(app: &AppHandle, seen: &HashMap<(i64, String), bool>) -> HashMap<(i64, String), bool> {
    let mut now = HashMap::new();
    let (Ok(projects), Ok(items)) = (with_db(&app.state::<Db>(), |c| db::list_projects(c, false)), with_db(&app.state::<Db>(), db::all_queue_items)) else {
        return seen.clone();
    };
    for item in items.iter().filter(|i| matches!(i.state.as_str(), "working" | "checks" | "talking")) {
        let (Some(pane), Some(p)) = (&item.worker_pane, projects.iter().find(|p| p.id == item.project_id)) else { continue };
        let asking = if crate::agent::is_json(pane) {
            with_db(&app.state::<Db>(), |c| crate::agent::pending(c, pane)).map(|r| !r.is_empty())
        } else {
            crate::tmux::prompting(pane)
        };
        let Ok(asking) = asking else { continue };
        let key = (item.id, pane.clone());
        if starts_asking(seen.get(&key).copied(), asking) {
            let what = one_line(item.description.as_deref().unwrap_or(&item.text));
            send(app, &p.name, &format!("Waiting for an answer: {what}"), serde_json::json!({ "project": p.id, "item": item.id }));
        }
        now.insert(key, asking);
    }
    now
}

/// One pass, taking `PR_PASS`: compares each pull request in each project folder's GitHub repository that is marked
/// `involved` or has its branch checked out in a linked working tree (as App.tsx's count) with `seen` (by `origin`
/// URL, then number: whether it was ready to merge), records the new state there, and notifies when it became ready. A
/// repository missing from `seen` has not been read yet. Each repository is read once, the reads spread across the
/// pass. A repository whose list cannot be read keeps its old entries; when GitHub reports its rate limit, the rest of
/// the pass reads nothing.
// shortcut: entries for closed pull requests stay in `seen` until the app quits; prune them if that ever matters.
fn check_pull_requests(app: &AppHandle, seen: &mut HashMap<String, HashMap<u64, bool>>) {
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
                let trees = git::repo(Path::new(folder)).map(|r| r.worktrees).unwrap_or_default();
                // Read per repository, not per pass: the pass spreads over `PR_PASS`.
                let items = with_db(&app.state::<Db>(), db::all_queue_items).unwrap_or_default();
                let busy: Vec<&str> = items
                    .iter()
                    .filter(|i| i.project_id == project.id && matches!(i.state.as_str(), "working" | "checks"))
                    // As App.tsx's `workersOn`: a deklonk item whose worker closed waits for its pull request to merge.
                    .filter(|i| !(i.kind.as_deref() == Some("deklonk") && i.state == "checks" && i.worker_pane.is_none()))
                    .filter_map(|i| i.branch.as_deref())
                    .collect();
                let checked_out = |pr: &serde_json::Value| trees.iter().any(|w| w.branch.is_some() && w.branch.as_deref() == pr["headRefName"].as_str());
                for pr in prs.as_array().into_iter().flatten().filter(|pr| pr["involved"] == true || checked_out(pr)) {
                    let Some(n) = pr["number"].as_u64() else { continue };
                    let ready = ready_to_merge(pr, &busy);
                    let was = known.insert(n, ready);
                    // New since the app started: save its view now, so it opens at once when clicked.
                    if !first && was.is_none() {
                        crate::commands::prs::prefetch_pr_view(app, folder, n as u32);
                    }
                    if !first && ready && was != Some(true) {
                        let text = match pr["title"].as_str() {
                            Some(t) if !t.trim().is_empty() => format!("#{n} ready to merge: {t}"),
                            _ => format!("#{n} ready to merge"),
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
fn origin(folder: &str) -> Option<String> {
    let out = Command::new("git").args(["remote", "get-url", "origin"]).current_dir(folder).stdin(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_with_a_queue_worker_on_its_branch_is_not_ready() {
        let pr = serde_json::json!({"headRefName": "q1-fix", "checks": {"state": "passed"}, "isDraft": false, "mergeable": "MERGEABLE"});
        assert!(ready_to_merge(&pr, &["other"]));
        assert!(!ready_to_merge(&pr, &["other", "q1-fix"]));
    }
}
