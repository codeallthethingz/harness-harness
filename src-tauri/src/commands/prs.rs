use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, State};

use crate::db;
use crate::{Db, with_db, home};
use crate::{git, sessions, usage, workspace};

/// The tokens spent on the pull request whose branch is `path` (usePoll's name for it) in the repository at `cwd`, as
/// `usage::pull_request_tokens` counts them, in the transcript folders of that repository, its working tree for the branch,
/// and its project's first folder and own folder: the sessions of the queue workers on the branch, and what was written on
/// the branch in the repository or its working trees.
#[tauri::command]
pub(crate) async fn pull_request_tokens(app: AppHandle, cwd: String, path: String) -> Result<[u64; 4], String> {
    let home = home(&app)?;
    let claude = home.join(".claude");
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, false))?;
    let sessions = with_db(&app.state::<Db>(), |c| db::branch_sessions(c, &path))?;
    tauri::async_runtime::spawn_blocking(move || {
        let tree = git::repo(Path::new(&cwd))?.worktrees.into_iter().find(|w| w.branch.as_ref() == Some(&path)).map(|w| w.path);
        let project = projects.iter().find(|p| p.folders.iter().any(|f| f.path == cwd));
        let own = project.map(|p| workspace::root(&home).join(&p.id).to_string_lossy().into_owned());
        let first = project.and_then(|p| p.folders.first()).map(|f| f.path.clone());
        let trees = home.join("harness-harness/worktrees").join(Path::new(&cwd).file_name().unwrap_or_default()).to_string_lossy().into_owned();
        let dirs: Vec<PathBuf> = [Some(cwd.clone()), tree, first, own].into_iter().flatten().map(|f| sessions::records_dir(&claude, &f)).collect();
        usage::pull_request_tokens(&app.state::<usage::TokenScans>(), &dirs, &cwd, &path, &trees, &sessions)
    })
    .await
    .map_err(|e| e.to_string())?
}

// Async and on a blocking thread, so a slow `git` or `gh` never holds up the window or other commands.
#[tauri::command]
pub(crate) async fn git_repo(cwd: String) -> Result<git::Repo, String> {
    tauri::async_runtime::spawn_blocking(move || git::repo(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

/// The folder's `origin` remote URL; None when it has no `origin` or is not a git repository.
#[tauri::command]
pub(crate) async fn origin_url(cwd: String) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || git::run("git", Path::new(&cwd), &["remote", "get-url", "origin"]).ok().map(|u| u.trim().to_string()))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn commented_pull_requests(cwd: String) -> Result<Vec<u64>, String> {
    tauri::async_runtime::spawn_blocking(move || git::commented_pull_requests(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn pull_requests(cwd: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_requests(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

/// The judge's verdicts on open pull requests (queue.rs `judge_prs`), for the 🤖 on those it may merge.
#[tauri::command]
pub(crate) fn pr_verdicts(db: State<'_, Db>) -> Result<Vec<db::Verdict>, String> {
    with_db(&db, db::verdicts)
}

// For the sidebar's sweep of every project: one answer per repository shared for 5 minutes by the Mac and the phone.
#[tauri::command]
pub(crate) async fn swept_pull_requests(cwd: String) -> Result<serde_json::Value, String> {
    let age = std::time::Duration::from_secs(300);
    tauri::async_runtime::spawn_blocking(move || git::pull_requests_within(Path::new(&cwd), age)).await.map_err(|e| e.to_string())?
}

// `number` is a u32, so anything but a whole number is refused before `gh` sees it.
#[tauri::command]
pub(crate) async fn pull_request_diff(app: AppHandle, cwd: String, number: u32) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || fetch_pr_view(&app, &cwd, number)).await.map_err(|e| e.to_string())?
}

/// Fetches pull request `number` in `cwd` as `git::pull_request_diff` does and saves it for `saved_pull_request_diff`.
/// A failed save is logged, not returned: the fetched view is still good.
pub(crate) fn fetch_pr_view(app: &AppHandle, cwd: &str, number: u32) -> Result<serde_json::Value, String> {
    let pr = git::pull_request_diff(Path::new(cwd), number)?;
    if let Err(e) = with_db(&app.state::<Db>(), |c| db::save_pr_view(c, cwd, number.into(), &pr.to_string())) {
        eprintln!("pull request #{number}: could not save its view: {e}");
    }
    Ok(pr)
}

/// Fetches and saves pull request `number`'s view on a thread of its own, so it opens at once later. Failures are
/// ignored: the view fetches on open as well.
pub(crate) fn prefetch_pr_view(app: &AppHandle, cwd: &str, number: u32) {
    let (app, cwd) = (app.clone(), cwd.to_string());
    std::thread::spawn(move || drop(fetch_pr_view(&app, &cwd, number)));
}

/// The view `pull_request_diff` last saved for pull request `number` in `cwd`, or null; never touches the network.
#[tauri::command]
pub(crate) fn saved_pull_request_diff(db: State<'_, Db>, cwd: String, number: u32) -> Result<Option<serde_json::Value>, String> {
    let data = with_db(&db, |c| db::pr_view(c, &cwd, number.into()))?;
    Ok(data.and_then(|d| serde_json::from_str(&d).ok()))
}

#[tauri::command]
pub(crate) async fn pull_request_image(cwd: String, url: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_request_image(Path::new(&cwd), &url)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn merge_pull_request(app: AppHandle, db: State<'_, Db>, cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
    let folders = all_folders(&db);
    tauri::async_runtime::spawn_blocking(move || {
        git::merge_pull_request(Path::new(&cwd), number, &head).map(|mut r| {
            pr_action(&app, &cwd, number.into(), "merge");
            if let Err(e) = with_db(&app.state::<Db>(), |c| db::delete_pr_view(c, &cwd, number.into())) {
                eprintln!("pull request #{number}: could not delete its saved view: {e}");
            }
            r["note"] = swept(r["note"].as_str().unwrap_or(""), &folders).into();
            r
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Records what the user did to pull request `number` in `cwd` on the queue item that opened it, if one did.
pub(crate) fn pr_action(app: &AppHandle, cwd: &str, number: i64, action: &str) {
    let recorded = with_db(&app.state::<Db>(), |c| match db::item_for_pr(c, cwd, number)? {
        Some(id) => db::add_event(c, id, "action", Some(action)),
        None => Ok(()),
    });
    if let Err(e) = recorded {
        eprintln!("queue: pull request #{number}: {e}");
    }
}

/// Records what the user did to the queue item or conversation in tmux pane `pane`, if one runs there.
pub(crate) fn pane_action(app: &AppHandle, pane: &str, action: &str) {
    if let Err(e) = with_db(&app.state::<Db>(), |c| db::pane_action(c, pane, action)) {
        eprintln!("queue: pane {pane}: {e}");
    }
}

/// Every folder of every project, archived ones too, for `git::sweep`. Empty if the database cannot be read.
pub(crate) fn all_folders(db: &Db) -> Vec<String> {
    with_db(db, |c| db::list_projects(c, true)).unwrap_or_default().into_iter().flat_map(|p| p.folders.into_iter().map(|f| f.path)).collect()
}

/// A merge clean-up's `note` with the lines of a sweep of every project's working trees (see `git::sweep`) added.
fn swept(note: &str, folders: &[String]) -> String {
    std::iter::once(note.to_string()).chain(git::sweep(folders)).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

#[tauri::command]
pub(crate) async fn ready_pull_request(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::ready_pull_request(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn update_and_merge(app: AppHandle, db: State<'_, Db>, cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
    let folders = all_folders(&db);
    tauri::async_runtime::spawn_blocking(move || {
        git::update_and_merge(Path::new(&cwd), number, &head).map(|mut r| {
            if r["state"] == "merged" {
                pr_action(&app, &cwd, number.into(), "merge");
                if let Err(e) = with_db(&app.state::<Db>(), |c| db::delete_pr_view(c, &cwd, number.into())) {
                    eprintln!("pull request #{number}: could not delete its saved view: {e}");
                }
                r["note"] = swept(r["note"].as_str().unwrap_or(""), &folders).into();
            }
            r
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn update_pull_request_branch(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::update_pull_request_branch(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn enable_auto_merge(cwd: String, number: u32, head: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::enable_auto_merge(Path::new(&cwd), number, &head)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn disable_auto_merge(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::disable_auto_merge(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn clean_up_merged(db: State<'_, Db>, cwd: String, number: u32) -> Result<Option<serde_json::Value>, String> {
    let folders = all_folders(&db);
    tauri::async_runtime::spawn_blocking(move || {
        git::clean_up_merged(Path::new(&cwd), number).map(|r| {
            r.map(|mut r| {
                r["note"] = swept(r["note"].as_str().unwrap_or(""), &folders).into();
                r
            })
        })
    })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn approve_pull_request(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::approve_pull_request(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn add_reviewer_and_approve(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::add_reviewer_and_approve(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

// For a phone, which opens the pull request itself rather than on the Mac's screen.
#[tauri::command]
pub(crate) async fn pull_request_url(cwd: String, number: u32) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_request_url(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

// Called from Rust only, like the dialog, so the webview needs no opener permission.
#[tauri::command]
pub(crate) async fn open_pull_request(app: AppHandle, cwd: String, number: u32) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = tauri::async_runtime::spawn_blocking(move || git::pull_request_url(Path::new(&cwd), number))
        .await
        .map_err(|e| e.to_string())??;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}
