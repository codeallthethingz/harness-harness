#[cfg(windows)]
compile_error!("Harness does not support Windows.");

mod accounts;
mod db;
mod files;
mod git;
mod remote;
mod sessions;
mod shell_path;
mod terminal;
mod tmux;
mod update;
mod workspace;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use db::{instructions_key, Project};
use rusqlite::Connection;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager, RunEvent, State};
use terminal::Terminals;

pub(crate) type Db = Mutex<Connection>;

pub(crate) fn with_db<T>(db: &Db, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
    f(&*db.lock().map_err(|e| e.to_string())?)
}

fn home(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().home_dir().map_err(|e| e.to_string())
}

#[tauri::command]
fn list_projects(db: State<Db>, include_archived: bool) -> Result<Vec<Project>, String> {
    with_db(&db, |c| db::list_projects(c, include_archived))
}

#[tauri::command]
fn create_project(app: AppHandle, db: State<Db>, name: String) -> Result<Project, String> {
    let project = with_db(&db, |c| db::create_project(c, &name))?;
    // Best effort, as at startup: the project is saved either way, and the next launch retries.
    if let Ok(home) = home(&app) {
        let _ = workspace::ensure(&home, &project.id);
    }
    Ok(project)
}

#[tauri::command]
fn rename_project(db: State<Db>, id: String, name: String) -> Result<Project, String> {
    with_db(&db, |c| db::rename_project(c, &id, &name))
}

#[tauri::command]
fn archive_project(db: State<Db>, id: String) -> Result<Project, String> {
    with_db(&db, |c| db::archive_project(c, &id))
}

#[tauri::command]
fn unarchive_project(db: State<Db>, id: String) -> Result<Project, String> {
    with_db(&db, |c| db::unarchive_project(c, &id))
}

/// Forgets the project. Its folders, its folder under ~/harness-harness/projects and its tmux
/// sessions are left as they are; only its rules file goes, since nothing else reads it.
#[tauri::command]
fn delete_project(app: AppHandle, db: State<Db>, id: String) -> Result<(), String> {
    // The id names the rules file, so only a real id may.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    with_db(&db, |c| db::delete_project(c, &id))?;
    // Best effort: the project is gone either way, and a leftover file is never read again.
    if let Ok(dir) = data_dir(&app) {
        let _ = std::fs::remove_file(dir.join(format!("rules-{id}.md")));
    }
    Ok(())
}

#[tauri::command]
fn set_project_session(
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
async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = tauri::async_runtime::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
        .await
        .map_err(|e| e.to_string())?;
    Ok(picked.map(|p| p.to_string()))
}

/// False if the folder was already in the project.
#[tauri::command]
fn add_folder(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    with_db(&db, |c| db::add_folder(c, &id, &path))
}

/// False if the folder was not in the project. Only the database row goes; the folder stays on disk.
#[tauri::command]
fn remove_folder(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    with_db(&db, |c| db::remove_folder(c, &id, &path))
}

#[tauri::command]
async fn repo_suggestions(app: AppHandle) -> Result<Vec<String>, String> {
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || git::repo_suggestions(&home)).await.map_err(|e| e.to_string())?
}

/// Clones `repo` into `<project folder>/<repository name>` and returns that path; a folder already
/// there that is a git repository is used as it is. Adding and starting it is left to the caller.
#[tauri::command]
async fn clone_repo(app: AppHandle, id: String, repo: String) -> Result<String, String> {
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

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
struct Settings {
    rules: String,
    /// One of `tmux::MODELS`, or empty for Claude Code's default.
    model: String,
    relevant_prs_only: bool,
    default_rules: &'static str,
    production_rules: &'static str,
}

fn read_settings(c: &Connection) -> Result<Settings, String> {
    Ok(Settings {
        rules: db::get_setting(c, "rules")?.unwrap_or_else(|| tmux::DEFAULT_RULES.into()),
        // Never saved: fable. Saved empty ("Claude Code's default"): no --model.
        model: db::get_setting(c, "model")?.unwrap_or_else(|| "fable".into()),
        // Never saved: on.
        relevant_prs_only: db::get_setting(c, "relevant_prs_only")?.as_deref() != Some("false"),
        default_rules: tmux::DEFAULT_RULES,
        production_rules: tmux::PRODUCTION_RULES,
    })
}

#[tauri::command]
fn get_settings(db: State<Db>) -> Result<Settings, String> {
    with_db(&db, read_settings)
}

#[tauri::command]
fn save_settings(
    app: AppHandle,
    db: State<Db>,
    rules: String,
    model: String,
    relevant_prs_only: bool,
) -> Result<(), String> {
    if !model.is_empty() && !tmux::MODELS.contains(&model.as_str()) {
        return Err(format!("Unknown model {model}."));
    }
    tmux::write_rules(&data_dir(&app)?, "rules.md", &rules)?;
    with_db(&db, |c| {
        db::set_setting(c, "rules", &rules)?;
        db::set_setting(c, "model", &model)?;
        db::set_setting(c, "relevant_prs_only", &relevant_prs_only.to_string())
    })
}

#[derive(serde::Serialize)]
struct ProjectSettings {
    /// Empty when the project has none.
    instructions: String,
}

#[tauri::command]
fn get_project_settings(db: State<Db>, id: String) -> Result<ProjectSettings, String> {
    let instructions = with_db(&db, |c| db::get_setting(c, &instructions_key(&id)))?.unwrap_or_default();
    Ok(ProjectSettings { instructions })
}

/// Phone access (see remote.rs), looked up again each time Settings asks.
#[tauri::command]
fn remote_access(app: AppHandle) -> Result<remote::Status, String> {
    remote::refresh(&app)
}

/// Saved and applied at once, not with the rest of Settings. The first switch on makes the pairing token.
#[tauri::command]
fn set_remote_access(app: AppHandle, db: State<Db>, on: bool) -> Result<remote::Status, String> {
    with_db(&db, |c| {
        if on && db::get_setting(c, remote::TOKEN)?.is_none() {
            db::set_setting(c, remote::TOKEN, &remote::new_token()?)?;
        }
        db::set_setting(c, remote::ON, &on.to_string())
    })?;
    remote::refresh(&app)
}

/// Replaces the pairing token and closes the terminals of devices paired with the old one; their other requests
/// are refused from now on, as each is checked against the saved token.
#[tauri::command]
fn new_remote_token(app: AppHandle, db: State<Db>) -> Result<remote::Status, String> {
    with_db(&db, |c| db::set_setting(c, remote::TOKEN, &remote::new_token()?))?;
    app.state::<remote::Remote>().cut_off();
    remote::refresh(&app)
}

/// The running version. The page no longer calls it: `update_status` carries the version too, on the phone as well.
#[tauri::command]
fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
fn update_status(app: AppHandle) -> update::Report {
    update::report(&app)
}

/// Starts a check unless one is running; the sidebar's version line follows it with `update_status`.
#[tauri::command]
fn check_for_updates(app: AppHandle) -> update::Report {
    update::check(&app);
    update::report(&app)
}

#[tauri::command]
fn restart_to_update(app: AppHandle) -> Result<(), String> {
    update::restart(&app)
}

/// Empty instructions are saved as "", which means none.
#[tauri::command]
fn save_project_settings(db: State<Db>, id: String, instructions: String) -> Result<(), String> {
    // The id names the project's rules file, so only a real id may be saved.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    with_db(&db, |c| db::set_setting(c, &instructions_key(&id), instructions.trim()))
}

/// Names of the saved Claude accounts, oldest first; never their tokens.
#[tauri::command]
fn list_claude_accounts(db: State<Db>) -> Result<Vec<String>, String> {
    with_db(&db, accounts::names)
}

/// Saves the token in the Keychain. Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
fn add_claude_account(db: State<Db>, name: String, token: String) -> Result<(), String> {
    with_db(&db, |c| accounts::add(c, &name, &token))
}

/// Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
fn remove_claude_account(db: State<Db>, name: String) -> Result<(), String> {
    with_db(&db, |c| accounts::remove(c, &name))
}

/// Puts the project on a saved account, or the main login when `account` is empty, and ends its Orchestrator if it
/// runs. True when it did: the caller starts it again, under the new account.
#[tauri::command]
fn set_project_account(db: State<Db>, id: String, account: String) -> Result<bool, String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let project = projects.iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    if !account.is_empty() {
        if !with_db(&db, accounts::names)?.contains(&account) {
            return Err(format!("There is no saved account named {account}."));
        }
        // Checked before the Orchestrator is ended, so a missing token leaves it running.
        accounts::token(&account)?;
    }
    with_db(&db, |c| db::set_setting(c, &db::account_key(&id), &account))?;
    let running = running_orchestrator(&projects, project);
    if let Some(t) = &running {
        tmux::kill(t);
    }
    Ok(running.is_some())
}

/// Names of the session panel's collapsed groups; None when never saved.
#[tauri::command]
fn get_collapsed_groups(db: State<Db>) -> Result<Option<Vec<String>>, String> {
    let saved = with_db(&db, |c| db::get_setting(c, "collapsed_groups"))?;
    saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()
}

/// Stored as a JSON array of strings under `collapsed_groups`.
#[tauri::command]
fn save_collapsed_groups(db: State<Db>, groups: Vec<String>) -> Result<(), String> {
    if groups.len() > 50 || groups.iter().any(|g| g.is_empty() || g.len() > 100) {
        return Err("At most 50 group names of 1 to 100 bytes each.".into());
    }
    let value = serde_json::to_string(&groups).map_err(|e| e.to_string())?;
    with_db(&db, |c| db::set_setting(c, "collapsed_groups", &value))
}

/// The tmux session of the project's Orchestrator if it runs: its own, or one an older version started in a folder,
/// unless another project's Orchestrator has that name since.
fn running_orchestrator(projects: &[Project], project: &Project) -> Option<String> {
    let live = tmux::sessions();
    let others = |t: &String| projects.iter().any(|q| q.id != project.id && q.tmux_session.as_ref() == Some(t));
    let mut running = project.tmux_session.iter().chain(project.folders.iter().filter_map(|f| f.tmux_session.as_ref()));
    running.find(|t| live.contains(t) && !others(t)).cloned()
}

/// Starts the project's Orchestrator in a new tmux session, remembers it, and returns its name. It
/// runs in the project's first folder with the others as extra working directories, or in the
/// project's own folder when it has none.
#[tauri::command]
fn start_orchestrator(app: AppHandle, db: State<Db>, id: String, production: bool) -> Result<String, String> {
    // The id names the rules file and the project's folder, so only a real id may.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let project = projects.iter().find(|p| p.id == id).cloned().ok_or_else(|| format!("No project with id {id}."))?;
    // The sidebar shows a running one, its own or one an older version started in a folder (unless another
    // project's Orchestrator has its name since), as the Orchestrator, so a call now would start a second.
    if let Some(t) = running_orchestrator(&projects, &project) {
        return Err(format!("This project's Orchestrator is already running, in tmux session {t}."));
    }
    // Before anything is written, so a missing token leaves the Orchestrator stopped with the error shown.
    let token = project.account.as_deref().map(accounts::token).transpose()?;
    let settings = with_db(&db, read_settings)?;
    let instructions = with_db(&db, |c| db::get_setting(c, &instructions_key(&id)))?.unwrap_or_default();
    let mut rules = settings.rules.trim_end().to_string();
    if !instructions.is_empty() {
        rules = format!("{rules}\n\n## Instructions for this project\n\n{instructions}");
    }
    if production {
        rules = format!("{rules}\n\n{}", tmux::PRODUCTION_RULES.trim_end());
    }
    let paths: Vec<String> = project.folders.into_iter().map(|f| f.path).collect();
    // Listed per start, which is why every project has its own rules file.
    rules = format!("{rules}\n\n{}", tmux::folders_rules(&paths));
    // Each project gets its own file, so two projects starting at once never share one.
    let file = format!("rules-{id}.md");
    let rules = format!("{}\n", rules.trim_start());
    let rules_file = tmux::write_rules(&data_dir(&app)?, &file, &rules)?;
    let model = Some(settings.model.as_str()).filter(|m| !m.is_empty());
    let (dir, add_dirs) = match paths.split_first() {
        Some((first, rest)) => (first.clone(), rest.to_vec()),
        None => (workspace::ensure(&home(&app)?, &id)?.to_string_lossy().into_owned(), Vec::new()),
    };
    let name = tmux::start(&dir, &tmux::slug(&project.name), &add_dirs, model, rules_file.as_deref(), None, token.as_deref())?;
    with_db(&db, |c| db::set_project_tmux(c, &id, &name))?;
    Ok(name)
}

#[derive(serde::Serialize)]
struct CloudStarted {
    name: String,
    /// `text` named an existing cloud session, so `claude --teleport` runs, not `claude --cloud`.
    teleport: bool,
}

/// Runs `claude --teleport <session ID>` when `text` is an existing cloud session's ID or link, else
/// `claude --cloud <text>` (see `tmux::start`), in the folder (the home folder when `path` is empty)
/// in a new tmux session, remembers it as one of the project's cloud sessions with `path` as given
/// (the project's Orchestrator is left as it is), and returns its name.
#[tauri::command]
fn start_cloud(app: AppHandle, db: State<Db>, id: String, path: String, text: String) -> Result<CloudStarted, String> {
    let dir = if path.is_empty() { home(&app)?.to_string_lossy().into_owned() } else { path.clone() };
    let account = with_db(&db, |c| db::get_setting(c, &db::account_key(&id)))?.filter(|a| !a.is_empty());
    let token = account.as_deref().map(accounts::token).transpose()?;
    let name = tmux::start(&dir, "", &[], None, None, Some(&text), token.as_deref())?;
    with_db(&db, |c| db::add_cloud_session(c, &id, &path, &name))?;
    Ok(CloudStarted { name, teleport: tmux::cloud_session_id(text.trim()).is_some() })
}

/// Ends one of the project's cloud sessions and forgets it.
#[tauri::command]
fn end_cloud(db: State<Db>, id: String, name: String) -> Result<(), String> {
    tmux::kill(&name);
    with_db(&db, |c| db::remove_cloud_session(c, &id, &name))
}

/// `[owner/name, line]` once the session's pane shows that `claude --teleport` must run in a checkout of owner/name.
#[tauri::command]
fn teleport_repo(name: String) -> Result<Option<(String, String)>, String> {
    tmux::teleport_repo(&name)
}

/// The first of the project's folders whose `origin` is GitHub's `repo`, if any.
#[tauri::command]
async fn repo_folder(db: State<'_, Db>, id: String, repo: String) -> Result<Option<String>, String> {
    let project = with_db(&db, |c| db::list_projects(c, true))?.into_iter().find(|p| p.id == id);
    let paths: Vec<String> = project.map(|p| p.folders.into_iter().map(|f| f.path).collect()).unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || paths.into_iter().find(|p| git::origin_is(Path::new(p), &repo)))
        .await
        .map_err(|e| e.to_string())
}

// The first of `paths` that is a checkout of the GitHub repository `repo` ("owner/name"), for a pull request
// link clicked in a terminal.
#[tauri::command]
async fn checkout_folder(paths: Vec<String>, repo: String) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || paths.into_iter().find(|p| git::origin_is(Path::new(p), &repo)))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn tmux_sessions() -> Vec<String> {
    tmux::sessions()
}

#[tauri::command]
fn list_remote_sessions(app: AppHandle) -> Result<Vec<sessions::Session>, String> {
    Ok(sessions::list(&home(&app)?.join(".claude")))
}

#[tauri::command]
fn transcript_log(app: AppHandle, session_id: String, transcript: String) -> Result<Vec<sessions::Entry>, String> {
    sessions::transcript_log(&home(&app)?.join(".claude"), &session_id, &transcript)
}

// usePoll names its one argument `cwd`; here it is the session id. On a blocking thread, as a first scan reads megabytes.
#[tauri::command]
async fn session_artifacts(app: AppHandle, cwd: String) -> Result<Vec<sessions::Artifact>, String> {
    let claude = home(&app)?.join(".claude");
    tauri::async_runtime::spawn_blocking(move || {
        sessions::session_artifacts(&claude, &app.state::<sessions::ArtifactScans>(), &cwd)
    })
    .await
    .map_err(|e| e.to_string())?
}

// Async and on a blocking thread, so a slow `git` or `gh` never holds up the window or other commands.
#[tauri::command]
async fn git_repo(cwd: String) -> Result<git::Repo, String> {
    tauri::async_runtime::spawn_blocking(move || git::repo(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn commented_pull_requests(cwd: String) -> Result<Vec<u64>, String> {
    tauri::async_runtime::spawn_blocking(move || git::commented_pull_requests(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pull_requests(cwd: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_requests(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn dependabot_open(cwd: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || git::dependabot_open(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

// `number` is a u32, so anything but a whole number is refused before `gh` sees it.
#[tauri::command]
async fn pull_request_diff(cwd: String, number: u32) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_request_diff(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn merge_pull_request(cwd: String, number: u32, head: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || git::merge_pull_request(Path::new(&cwd), number, &head)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ready_pull_request(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::ready_pull_request(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_and_merge(cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || git::update_and_merge(Path::new(&cwd), number, &head)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_pull_request_branch(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::update_pull_request_branch(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn disable_auto_merge(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::disable_auto_merge(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn clean_up_merged(cwd: String, number: u32) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || git::clean_up_merged(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn approve_pull_request(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::approve_pull_request(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn add_reviewer_and_approve(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::add_reviewer_and_approve(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

// For a phone, which opens the pull request itself rather than on the Mac's screen.
#[tauri::command]
async fn pull_request_url(cwd: String, number: u32) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_request_url(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

// Called from Rust only, like the dialog, so the webview needs no opener permission.
#[tauri::command]
async fn open_pull_request(app: AppHandle, cwd: String, number: u32) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = tauri::async_runtime::spawn_blocking(move || git::pull_request_url(Path::new(&cwd), number))
        .await
        .map_err(|e| e.to_string())??;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

// A link clicked in a Markdown file or agent log; anything but http(s) is refused.
#[tauri::command]
fn open_url(app: AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("not an http(s) link: {url}"));
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

// An artifact's claude.ai page, shown over the main area by a webview of its own in the main window: claude.ai
// refuses to be framed (`frame-ancestors 'self'`), so an iframe cannot show it. No capability names this webview,
// and Tauri refuses every command from a remote page that no `remote` capability allows, so the page gets no access
// to the app. It uses the default WebKit data store, like the main webview, so a claude.ai sign-in carries over.
// `bounds` is x, y, width and height in CSS pixels from the window's top-left corner.
// shortcut: sign-in pop-ups (window.open) are dropped, since no new-window handler is set; add one if sign-in needs it.
// shortcut: not async, so calls apply in order on the main thread; add_child deadlocks there on Windows, so make
// these async with an ordering of their own if the app ships for Windows.
#[tauri::command]
fn open_artifact(app: AppHandle, url: String, bounds: [f64; 4]) -> Result<(), String> {
    if !url.starts_with("https://claude.ai/") {
        return Err(format!("not a claude.ai link: {url}"));
    }
    let parsed: tauri::Url = url.parse().map_err(|e| format!("{url}: {e}"))?;
    if let Some(webview) = app.get_webview(ARTIFACT) {
        webview.navigate(parsed).map_err(|e| e.to_string())?;
        return place_artifact(app, Some(bounds));
    }
    let window = app.get_window("main").ok_or("the main window is gone")?;
    let [x, y, width, height] = bounds;
    window
        .add_child(
            tauri::webview::WebviewBuilder::new(ARTIFACT, tauri::WebviewUrl::External(parsed)),
            tauri::LogicalPosition::new(x, y),
            tauri::LogicalSize::new(width, height),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

// Moves the artifact's webview over `bounds` and shows it, or hides it when there are none.
#[tauri::command]
fn place_artifact(app: AppHandle, bounds: Option<[f64; 4]>) -> Result<(), String> {
    let Some(webview) = app.get_webview(ARTIFACT) else { return Ok(()) };
    match bounds {
        Some([x, y, width, height]) => webview
            .set_bounds(tauri::Rect {
                position: tauri::LogicalPosition::new(x, y).into(),
                size: tauri::LogicalSize::new(width, height).into(),
            })
            .and_then(|()| webview.show()),
        None => webview.hide(),
    }
    .map_err(|e| e.to_string())
}

const ARTIFACT: &str = "artifact";

#[tauri::command]
async fn markdown_files(app: AppHandle, cwd: String) -> Result<Vec<files::Entry>, String> {
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || files::list(Path::new(&cwd), &home)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn read_markdown(app: AppHandle, cwd: String, path: String) -> Result<files::File, String> {
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || files::read(Path::new(&cwd), &home, &path)).await.map_err(|e| e.to_string())?
}

/// Types `text` into a session's own tmux pane (`%<number>`) and presses Enter.
#[tauri::command]
async fn send_to_pane(pane: String, text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || tmux::send(&pane, &text)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_terminal(
    terms: State<Terminals>,
    id: String,
    session: String,
    rows: u16,
    cols: u16,
    on_output: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    terms.open(&id, &session, rows, cols, move |bytes| {
        let _ = on_output.send(InvokeResponseBody::Raw(bytes));
    })
}

#[tauri::command]
fn write_terminal(terms: State<Terminals>, id: String, data: String) -> Result<(), String> {
    terms.write(&id, data.as_bytes())
}

#[tauri::command]
fn resize_terminal(terms: State<Terminals>, id: String, rows: u16, cols: u16) -> Result<(), String> {
    terms.resize(&id, rows, cols)
}

#[tauri::command]
fn close_terminal(terms: State<Terminals>, id: String) -> Result<(), String> {
    terms.close(&id)
}

fn main() {
    // First, while this is the only thread: it sets PATH, which other threads may be reading.
    shell_path::fix();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let conn = db::open(dir.join("harness.db"))?;
            // Best effort: a folder that cannot be made must not stop the app from starting.
            if let (Ok(home), Ok(projects)) = (home(app.handle()), db::list_projects(&conn, true)) {
                for p in projects {
                    let _ = workspace::ensure(&home, &p.id);
                }
            }
            app.manage::<Db>(Mutex::new(conn));
            app.manage(Terminals::default());
            app.manage(sessions::ArtifactScans::default());
            app.manage(remote::Remote::default());
            remote::watch(app.handle().clone());
            app.manage(update::Updates::default());
            update::start(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_projects,
            create_project,
            rename_project,
            archive_project,
            unarchive_project,
            delete_project,
            set_project_session,
            pick_folder,
            add_folder,
            remove_folder,
            repo_suggestions,
            clone_repo,
            start_orchestrator,
            start_cloud,
            end_cloud,
            teleport_repo,
            repo_folder,
            checkout_folder,
            get_settings,
            save_settings,
            get_project_settings,
            save_project_settings,
            list_claude_accounts,
            add_claude_account,
            remove_claude_account,
            set_project_account,
            get_collapsed_groups,
            save_collapsed_groups,
            remote_access,
            set_remote_access,
            new_remote_token,
            app_version,
            update_status,
            check_for_updates,
            restart_to_update,
            tmux_sessions,
            list_remote_sessions,
            transcript_log,
            session_artifacts,
            git_repo,
            pull_requests,
            dependabot_open,
            commented_pull_requests,
            pull_request_diff,
            pull_request_url,
            open_pull_request,
            open_url,
            open_artifact,
            place_artifact,
            merge_pull_request,
            ready_pull_request,
            update_and_merge,
            update_pull_request_branch,
            disable_auto_merge,
            clean_up_merged,
            approve_pull_request,
            add_reviewer_and_approve,
            markdown_files,
            read_markdown,
            send_to_pane,
            open_terminal,
            write_terminal,
            resize_terminal,
            close_terminal
        ])
        .build(tauri::generate_context!())
        .expect("error while running Harness")
        .run(|app, event| {
            // Detach every tmux client; the tmux sessions themselves keep running. Also on Restart to update.
            if let RunEvent::Exit = event {
                app.state::<Terminals>().close_all();
                remote::stop(app);
            }
        });
}
