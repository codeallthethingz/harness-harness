use std::path::Path;

use rusqlite::Connection;
use tauri::{AppHandle, Manager, State};

use crate::db::{self, Project};
use crate::{Db, with_db, home};
use crate::commands::settings::usage_dir;
use crate::{accounts, git, tmux, usage, workspace};

#[tauri::command]
pub(crate) async fn list_projects(app: AppHandle, include_archived: bool) -> Result<Vec<Project>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, include_archived))?;
        let shares = usage::SHARES.lock().map_err(|e| e.to_string())?;
        for p in &mut projects {
            p.usage = shares.iter().find(|s| s.0 == p.id && s.1.iter().any(|&u| u > 0.0)).map(|s| s.1);
        }
        Ok(projects)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) fn create_project(app: AppHandle, db: State<Db>, name: String) -> Result<Project, String> {
    let project = with_db(&db, |c| db::create_project(c, &name))?;
    // Best effort, as at startup: the project is saved either way, and the next launch retries.
    if let Ok(home) = home(&app) {
        let _ = workspace::ensure(&home, &project.id);
    }
    Ok(project)
}

#[tauri::command]
pub(crate) fn rename_project(db: State<Db>, id: String, name: String) -> Result<Project, String> {
    with_db(&db, |c| db::rename_project(c, &id, &name))
}

/// Saves the sidebar order of projects, as dragged.
#[tauri::command]
pub(crate) fn reorder_projects(db: State<Db>, ids: Vec<String>) -> Result<(), String> {
    with_db(&db, |c| db::reorder_projects(c, &ids))
}

/// Archives the project, then closes its queue workers' and conversations' panes and ends its cloud sessions. A
/// terminal attached to one exits with it. Archived first so a failure ends nothing; closing a pane cannot fail.
#[tauri::command]
pub(crate) fn archive_project(db: State<Db>, id: String) -> Result<Project, String> {
    let project = with_db(&db, |c| db::archive_project(c, &id))?;
    let items = with_db(&db, db::all_queue_items)?;
    items.iter().filter(|i| i.project_id == id).filter_map(|i| i.worker_pane.as_deref()).for_each(|p| drop(tmux::kill_pane(p)));
    project.cloud_sessions.iter().filter_map(|f| f.tmux_session.as_ref()).for_each(|t| tmux::kill(t));
    Ok(project)
}

#[tauri::command]
pub(crate) fn unarchive_project(db: State<Db>, id: String) -> Result<Project, String> {
    with_db(&db, |c| db::unarchive_project(c, &id))
}

/// Forgets the project. Its folders, its folder under ~/harness-harness/projects and its tmux sessions are left as
/// they are.
#[tauri::command]
pub(crate) fn delete_project(db: State<Db>, id: String) -> Result<(), String> {
    with_db(&db, |c| db::delete_project(c, &id))
}

#[tauri::command]
pub(crate) fn set_project_session(
    db: State<Db>,
    id: String,
    session_id: String,
    connected: bool,
) -> Result<Project, String> {
    with_db(&db, |c| db::set_project_session(c, &id, &session_id, connected))
}

// The plugin is called from Rust only, so the webview needs no dialog permission. Async and on a
// blocking thread so the window keeps drawing while the picker is open.
#[tauri::command]
pub(crate) async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = tauri::async_runtime::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
        .await
        .map_err(|e| e.to_string())?;
    Ok(picked.map(|p| p.to_string()))
}

/// False if the folder was already in the project.
#[tauri::command]
pub(crate) fn add_folder(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    with_db(&db, |c| db::add_folder(c, &id, &path))
}

/// False if the folder was not in the project. Only the database row goes; the folder stays on disk.
#[tauri::command]
pub(crate) fn remove_folder(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    with_db(&db, |c| db::remove_folder(c, &id, &path))
}

#[tauri::command]
pub(crate) async fn repo_suggestions(app: AppHandle) -> Result<Vec<String>, String> {
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || git::repo_suggestions(&home)).await.map_err(|e| e.to_string())?
}

/// Clones `repo` into `<project folder>/<repository name>` and returns that path; a folder already
/// there that is a git repository is used as it is. Adding and starting it is left to the caller.
#[tauri::command]
pub(crate) async fn clone_repo(app: AppHandle, id: String, repo: String) -> Result<String, String> {
    // The id names the project's folder, so only a real id may.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo.trim();
        let dest = workspace::ensure(&home, &id)?.join(git::repo_name(repo)?);
        if !dest.join(".git").exists() {
            if dest.exists() {
                return Err(format!("{} already exists and is not a git repository.", dest.display()));
            }
            git::clone(repo, &dest)?;
        }
        Ok(dest.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Where "Add folder" on the phone looks when the folders location was never saved.
const FOLDERS_LOCATION: &str = "~/Documents";

#[derive(serde::Serialize)]
pub(crate) struct FolderOptions {
    /// As saved in Settings, `~` not expanded.
    location: String,
    folders: Vec<FolderOption>,
}

#[derive(serde::Serialize)]
struct FolderOption {
    name: String,
    path: String,
}

/// The saved folders location; never saved or saved blank, `FOLDERS_LOCATION`.
pub(crate) fn folders_location(c: &Connection) -> Result<String, String> {
    Ok(db::get_setting(c, "folders_location")?
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| FOLDERS_LOCATION.into()))
}

/// The folders directly inside the folders location saved in Settings, for adding a folder from the phone. It takes
/// no path: it lists only the saved location.
#[tauri::command]
pub(crate) async fn folder_options(app: AppHandle, db: State<'_, Db>) -> Result<FolderOptions, String> {
    let location = with_db(&db, folders_location)?;
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let dir = workspace::location(&home, &location);
        let entries = std::fs::read_dir(&dir).map_err(|e| {
            // macOS guards Documents, Desktop and Downloads; a refused prompt gives "Operation not permitted".
            let allow = if e.kind() == std::io::ErrorKind::PermissionDenied {
                " On the Mac, allow it in System Settings > Privacy & Security > Files and Folders > Harness."
            } else {
                ""
            };
            format!("Could not read {location}: {e}.{allow} The folders location is set in Settings.")
        })?;
        let mut folders: Vec<FolderOption> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                // fs::metadata follows symlinks, so a link to a folder counts as one.
                let dir = !name.starts_with('.') && std::fs::metadata(e.path()).ok()?.is_dir();
                dir.then(|| FolderOption { name, path: e.path().to_string_lossy().into_owned() })
            })
            .collect();
        folders.sort_by_key(|f| f.name.to_lowercase());
        Ok(FolderOptions { location, folders })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Turns the project's production quality switch on or off; queue workers start with the Production rules when on.
/// shortcut: running workers are not told; tell them if a switch mid-task matters.
#[tauri::command]
pub(crate) fn set_project_production(db: State<Db>, id: String, production: bool) -> Result<Project, String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    with_db(&db, |c| db::set_setting(c, &db::production_key(&id), if production { "1" } else { "0" }))?;
    project.production = production;
    Ok(project)
}

#[derive(serde::Serialize)]
pub(crate) struct CloudStarted {
    name: String,
    /// `text` named an existing cloud session, so `claude --teleport` runs, not `claude --cloud`.
    teleport: bool,
}

/// Runs `claude --teleport <session ID>` when `text` is an existing cloud session's ID or link, else
/// `claude --cloud <text>` (see `tmux::start_cloud`), in the folder (the home folder when `path` is empty)
/// in a new tmux session, remembers it as one of the project's cloud sessions with `path` as given
/// and returns its name.
#[tauri::command]
pub(crate) fn start_cloud(app: AppHandle, db: State<Db>, id: String, path: String, text: String) -> Result<CloudStarted, String> {
    let dir = if path.is_empty() { home(&app)?.to_string_lossy().into_owned() } else { path.clone() };
    let project = with_db(&db, |c| db::list_projects(c, true))?.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &usage_dir(&app)?))?;
    let token = accounts::token_for(&account)?;
    let name = tmux::start_cloud(&dir, &text, &account, token.as_deref())?;
    with_db(&db, |c| db::add_cloud_session(c, &id, &path, &name))?;
    Ok(CloudStarted { name, teleport: tmux::cloud_session_id(text.trim()).is_some() })
}

/// Ends one of the project's cloud sessions and forgets it.
#[tauri::command]
pub(crate) fn end_cloud(db: State<Db>, id: String, name: String) -> Result<(), String> {
    tmux::kill(&name);
    with_db(&db, |c| db::remove_cloud_session(c, &id, &name))
}

/// `[owner/name, line]` once the session's pane shows that `claude --teleport` must run in a checkout of owner/name.
#[tauri::command]
pub(crate) fn teleport_repo(name: String) -> Result<Option<(String, String)>, String> {
    tmux::teleport_repo(&name)
}

/// The first of the project's folders whose `origin` is GitHub's `repo`, if any.
#[tauri::command]
pub(crate) async fn repo_folder(db: State<'_, Db>, id: String, repo: String) -> Result<Option<String>, String> {
    let project = with_db(&db, |c| db::list_projects(c, true))?.into_iter().find(|p| p.id == id);
    let paths: Vec<String> = project.map(|p| p.folders.into_iter().map(|f| f.path).collect()).unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || paths.into_iter().find(|p| git::origin_is(Path::new(p), &repo)))
        .await
        .map_err(|e| e.to_string())
}

/// `owner/name` of each folder's `origin` remote, in order; `None` for a folder without one.
#[tauri::command]
pub(crate) async fn folder_repos(paths: Vec<String>) -> Result<Vec<Option<String>>, String> {
    tauri::async_runtime::spawn_blocking(move || paths.iter().map(|p| git::origin_owner_name(Path::new(p))).collect())
        .await
        .map_err(|e| e.to_string())
}

// The first of `paths` that is a checkout of the GitHub repository `repo` ("owner/name"), for a pull request
// link clicked in a terminal.
#[tauri::command]
pub(crate) async fn checkout_folder(paths: Vec<String>, repo: String) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || paths.into_iter().find(|p| git::origin_is(Path::new(p), &repo)))
        .await
        .map_err(|e| e.to_string())
}
