#[cfg(windows)]
compile_error!("Harness does not support Windows.");

mod accounts;
mod attachments;
mod db;
mod files;
mod git;
mod notify;
mod push;
mod remote;
mod secrets;
mod sessions;
mod setup;
mod shell_path;
mod slack;
mod terminal;
mod tmux;
mod tools;
mod update;
mod usage;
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

/// Off the main thread: it asks tmux, and reads the start of Claude Code's records, for each project.
#[tauri::command]
async fn list_projects(app: AppHandle, include_archived: bool) -> Result<Vec<Project>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, include_archived))?;
        let home = home(&app)?;
        let reconnect: Vec<bool> = projects
            .iter()
            .map(|p| !p.archived && running_orchestrator(&projects, p).is_none() && earlier_orchestrator(&home, p).is_some())
            .collect();
        projects.iter_mut().zip(reconnect).for_each(|(p, r)| p.reconnect = r);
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

/// Archives the project, then ends the tmux sessions Harness started for it: its Orchestrator (with the sub-agents in
/// its panes), any an older version started per folder, and its cloud sessions. A terminal attached to one exits with it.
/// Archived first so a failure ends nothing; ending a session cannot fail.
#[tauri::command]
fn archive_project(db: State<Db>, id: String) -> Result<Project, String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let project = with_db(&db, |c| db::archive_project(c, &id))?;
    // Skip a name another project's Orchestrator has since taken, as `running_orchestrator` does.
    let others = |t: &String| projects.iter().any(|q| q.id != id && q.tmux_session.as_ref() == Some(t));
    let owned = project.tmux_session.iter().chain(project.folders.iter().filter_map(|f| f.tmux_session.as_ref()));
    owned.filter(|t| !others(t)).chain(project.cloud_sessions.iter().filter_map(|f| f.tmux_session.as_ref())).for_each(|t| tmux::kill(t));
    Ok(project)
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

/// Where "Add folder" on the phone looks when the folders location was never saved.
const FOLDERS_LOCATION: &str = "~/Documents";

#[derive(serde::Serialize)]
struct FolderOptions {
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
fn folders_location(c: &Connection) -> Result<String, String> {
    Ok(db::get_setting(c, "folders_location")?
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| FOLDERS_LOCATION.into()))
}

/// The folders directly inside the folders location saved in Settings, for adding a folder from the phone. It takes
/// no path: it lists only the saved location.
#[tauri::command]
async fn folder_options(app: AppHandle, db: State<'_, Db>) -> Result<FolderOptions, String> {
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

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
struct Settings {
    rules: String,
    /// One of `tmux::MODELS`, or empty for Claude Code's default.
    model: String,
    relevant_prs_only: bool,
    folders_location: String,
    notify_mac: bool,
    /// The app-wide Automatic switch (`db::AUTOMATIC`), saved by `set_automatic`, not `save_settings`.
    automatic: bool,
    default_rules: &'static str,
    production_rules: &'static str,
}

fn read_settings(c: &Connection) -> Result<Settings, String> {
    Ok(Settings {
        rules: db::get_setting(c, "rules")?.unwrap_or_else(|| tmux::DEFAULT_RULES.into()),
        // Never saved: opus. Saved empty ("Claude Code's default"): no --model.
        model: db::get_setting(c, "model")?.unwrap_or_else(|| "opus".into()),
        // Never saved: on.
        relevant_prs_only: db::get_setting(c, "relevant_prs_only")?.as_deref() != Some("false"),
        folders_location: folders_location(c)?,
        // Never saved: on.
        notify_mac: db::get_setting(c, notify::MAC)?.as_deref() != Some("false"),
        // Never saved: on.
        automatic: db::get_setting(c, db::AUTOMATIC)?.as_deref() != Some("false"),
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
    folders_location: String,
    notify_mac: bool,
) -> Result<(), String> {
    if !model.is_empty() && !tmux::MODELS.contains(&model.as_str()) {
        return Err(format!("Unknown model {model}."));
    }
    tmux::write_rules(&data_dir(&app)?, "rules.md", &rules)?;
    with_db(&db, |c| {
        db::set_setting(c, "rules", &rules)?;
        db::set_setting(c, "model", &model)?;
        db::set_setting(c, "relevant_prs_only", &relevant_prs_only.to_string())?;
        db::set_setting(c, "folders_location", &folders_location)?;
        db::set_setting(c, notify::MAC, &notify_mac.to_string())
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

/// Replaces the pairing token, closes the terminals of devices paired with the old one and forgets their
/// notification subscriptions; their other requests are refused from now on, as each is checked against the saved token.
#[tauri::command]
fn new_remote_token(app: AppHandle, db: State<Db>) -> Result<remote::Status, String> {
    // Phones paired with the old token stop getting notifications too.
    with_db(&db, |c| {
        db::set_setting(c, remote::TOKEN, &remote::new_token()?)?;
        db::clear_push_subscriptions(c)
    })?;
    app.state::<remote::Remote>().cut_off();
    remote::refresh(&app)
}

/// For the phone's Turn on notifications: the key to subscribe with, and whether the subscription with `endpoint`
/// (the phone's own, if it has one) is still saved here.
#[tauri::command]
fn push_status(db: State<Db>, endpoint: Option<String>) -> Result<push::Status, String> {
    with_db(&db, |c| push::status(c, endpoint.as_deref()))
}

#[tauri::command]
fn push_subscribe(db: State<Db>, endpoint: String, p256dh: String, auth: String, label: String, device: Option<String>) -> Result<(), String> {
    with_db(&db, |c| push::subscribe(c, &endpoint, &p256dh, &auth, &label, device.as_deref()))
}

#[tauri::command]
fn push_unsubscribe(db: State<Db>, endpoint: String) -> Result<(), String> {
    with_db(&db, |c| db::remove_push_subscription(c, &endpoint))
}

/// The phones getting notifications, for the Pair phone dialog. Mac window only: not in remote::REMOTE.
#[tauri::command]
fn push_phones(db: State<Db>) -> Result<Vec<db::PushPhone>, String> {
    with_db(&db, db::push_phones)
}

/// The Mac window had a mouse move, click or key press, so phones skip notifications for a minute (push::send).
/// Mac window only: not in remote::REMOTE, so a phone cannot silence itself.
#[tauri::command]
fn mac_in_use() {
    push::in_use();
}

/// Mac window only: not in remote::REMOTE.
#[tauri::command]
fn remove_push_phone(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::remove_push_phone(c, id))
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

/// A problem the sidebar's status orb shows. It goes to the phone too: never a token, address or host name.
#[derive(serde::Serialize)]
struct Warning {
    title: String,
    description: String,
    /// When it clears by itself (Unix seconds), which the page adds in local time.
    resets_at: Option<u64>,
}

/// Free space below this on the home folder's disk is a warning: macOS has quit the VPN app the phone connects
/// through to free space at a few GB free.
const LOW_DISK: u64 = 10_000_000_000;
/// Share of a usage limit at which an account in use is a warning.
const NEAR_LIMIT: f64 = 90.0;

/// The status orb's list; empty when all is well.
#[tauri::command]
fn health(app: AppHandle) -> Result<Vec<Warning>, String> {
    let mut out = Vec::new();
    let warn = |title: String, description: String, resets_at| Warning { title, description, resets_at };
    if let Some(free) = free_space(&home(&app)?).filter(|&f| f < LOW_DISK) {
        out.push(warn(
            "The Mac's disk is nearly full".into(),
            format!(
                "{:.1} GB free on the Mac's disk. When it gets close to full, macOS quits apps to make room, the VPN app \
                 the phone connects through among them. Empty the Trash and delete large files you no longer need.",
                free as f64 / 1e9
            ),
            None,
        ));
    }
    if remote::phone_cut_off(&app) {
        out.push(warn(
            "The phone cannot connect".into(),
            "Phone access is switched on, but Harness is not listening for the phone. Open Pair phone to see why; \
             most often Tailscale is not running on the Mac."
                .into(),
            None,
        ));
    }
    // The accounts in use: those of the running tmux sessions, the main login for a session started without one.
    let mut in_use: Vec<String> = tmux::sessions().iter().map(|s| tmux::account(s).unwrap_or_else(|| accounts::MAIN.into())).collect();
    in_use.sort();
    in_use.dedup();
    let usage = usage_dir(&app)?;
    let now = usage::now();
    for account in in_use {
        let name = if account == accounts::MAIN { "Main login" } else { account.as_str() };
        if let Some(until) = usage::limited_until(&usage, &account, now) {
            out.push(warn(
                format!("{name} has reached its Claude usage limit"),
                format!(
                    "Sessions on {name} get no answers from Claude until the limit resets. Projects set to Automatic \
                     move to another account; for the others, choose another account in the project's settings."
                ),
                Some(until),
            ));
            continue;
        }
        for (used, resets, window) in usage::windows(&usage, &account) {
            if used >= NEAR_LIMIT && resets > now {
                out.push(warn(
                    format!("{name} has used {used:.0}% of its {window} Claude limit"),
                    format!("At 100%, sessions on {name} get no answers from Claude until the limit resets."),
                    Some(resets),
                ));
            }
        }
    }
    Ok(out)
}

/// Bytes free to an ordinary user on the disk holding `path`.
fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a NUL-terminated path, and a zeroed struct that statvfs fills.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(path.as_ptr(), &mut s) } == 0).then(|| u64::from(s.f_bavail) * u64::from(s.f_frsize))
}

/// Every release's notes, for the About dialog; asked for when it opens.
#[tauri::command]
async fn release_history() -> Result<Vec<update::Notes>, String> {
    tauri::async_runtime::spawn_blocking(update::history).await.map_err(|e| e.to_string())?
}

/// Downloads and installs the version the upgrade button names, then restarts; off the main thread while it downloads.
#[tauri::command]
async fn restart_to_update(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || update::install(&app)).await.map_err(|e| e.to_string())?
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

/// Whether a Slack token is saved; never the token. The phone may call it too.
#[tauri::command]
fn slack_token_status() -> bool {
    slack::has_token()
}

/// Saves the Slack token in the Keychain. Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
fn save_slack_token(db: State<Db>, token: String) -> Result<(), String> {
    with_db(&db, |c| slack::save_token(c, &token))
}

/// Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
fn remove_slack_token() -> Result<(), String> {
    slack::remove_token()
}

/// The project's Slack threads and channels, from memory: asks Slack nothing.
#[tauri::command]
fn slack_threads(db: State<Db>, project: String) -> Result<slack::List, String> {
    with_db(&db, |c| slack::list(c, &project))
}

/// One Slack thread, read from Slack now; off the main thread.
#[tauri::command]
async fn slack_thread(channel: String, ts: String) -> Result<slack::Thread, String> {
    tauri::async_runtime::spawn_blocking(move || slack::thread(&channel, &ts)).await.map_err(|e| e.to_string())?
}

/// `after`: a reply just sent, so the thread stays hidden until a reply newer than it.
#[tauri::command]
fn dismiss_slack_thread(db: State<Db>, channel: String, ts: String, after: Option<String>) -> Result<(), String> {
    with_db(&db, |c| slack::dismiss(c, &channel, &ts, after.as_deref()))
}

#[tauri::command]
fn remove_slack_channel(db: State<Db>, project: String, channel: String) -> Result<(), String> {
    with_db(&db, |c| db::remove_slack_channel(c, &project, &channel))
}

/// Posts a reply as the user; returns its timestamp. Desktop window only: not in remote.rs's `REMOTE`, and not a tool
/// in tools.rs, so neither the phone nor a Claude session can post to Slack.
#[tauri::command]
async fn send_slack_reply(channel: String, ts: String, text: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || slack::reply(&channel, &ts, &text)).await.map_err(|e| e.to_string())?
}

/// Puts the project on Automatic (`account` is `accounts::AUTO`), or turns Automatic off for it and puts it on the main
/// login (`account` empty) or a saved account, saving both in one step. True when its Orchestrator restarted (see
/// `apply_account`).
#[tauri::command]
fn set_project_account(app: AppHandle, db: State<Db>, id: String, account: String) -> Result<bool, String> {
    let auto = account == accounts::AUTO;
    if !auto && !account.is_empty() && !with_db(&db, accounts::names)?.contains(&account) {
        return Err(format!("There is no saved account named {account}."));
    }
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.iter().find(|p| p.id == id).cloned().ok_or_else(|| format!("No project with id {id}."))?;
    project.automatic = auto;
    if !auto {
        project.account = Some(account.clone()).filter(|a| !a.is_empty());
    }
    apply_account(&app, &projects, &project, |c| {
        if !auto {
            db::set_setting(c, &db::account_key(&id), &account)?;
        }
        db::set_setting(c, &db::automatic_key(&id), if auto { "1" } else { "0" })
    })
}

/// Turns Automatic on or off for this project alone, over the app-wide switch. True when its Orchestrator restarted.
#[tauri::command]
fn set_project_automatic(app: AppHandle, db: State<Db>, id: String, on: bool) -> Result<bool, String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.iter().find(|p| p.id == id).cloned().ok_or_else(|| format!("No project with id {id}."))?;
    project.automatic = on;
    apply_account(&app, &projects, &project, |c| db::set_setting(c, &db::automatic_key(&id), if on { "1" } else { "0" }))
}

/// The app-wide Automatic switch, for every project without its own; their running Orchestrators follow as in `apply_account`.
#[tauri::command]
fn set_automatic(app: AppHandle, db: State<Db>, on: bool) -> Result<(), String> {
    let before = with_db(&db, |c| db::list_projects(c, true))?;
    with_db(&db, |c| db::set_setting(c, db::AUTOMATIC, &on.to_string()))?;
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    for p in projects.iter().filter(|p| before.iter().any(|b| b.id == p.id && b.automatic != p.automatic)) {
        let _ = apply_account(&app, &projects, p, |_| Ok(()));
    }
    Ok(())
}

/// Saves with `save` the account settings `project` already holds, and if its Orchestrator runs on another account than
/// the one that now applies, starts it again in place on that one, continuing its conversation. True when it did.
fn apply_account(app: &AppHandle, projects: &[db::Project], project: &db::Project, save: impl FnOnce(&Connection) -> Result<(), String>) -> Result<bool, String> {
    let db = app.state::<Db>();
    let usage = usage_dir(app)?;
    let now_on = with_db(&db, |c| accounts::pick(c, project.choice(), &usage))?;
    // Read before anything changes, so a missing token leaves the project and its Orchestrator as they were.
    let token = accounts::token_for(&now_on)?;
    with_db(&db, save)?;
    let Some(session) = running_orchestrator(projects, project) else { return Ok(false) };
    // Already on it (Main login → Automatic while Main login has usage): a restart would only cut a turn short.
    if tmux::account(&session).unwrap_or_else(|| accounts::MAIN.into()) == now_on {
        return Ok(false);
    }
    restart_orchestrator(app, project, &session, None, &now_on, token.as_deref(), None)?;
    Ok(true)
}

/// Where usage.rs keeps each account's limits.
fn usage_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("usage"))
}

/// Typed into an Orchestrator restarted because its account reached a usage limit.
const SWITCHED_PROMPT: &str = "Harness restarted you on another Claude account because the previous one reached its usage limit. Carry on with what you were doing.";

/// Starts the project's Orchestrator, running in tmux session `session`, again in the same pane on `account`, resuming
/// its conversation (found by `record`, else by `orchestrator_record`, else the folder's latest), then sends `prompt`
/// if given. Its rules file is reused as the last start wrote it. A session the user started is then remembered as the
/// project's Orchestrator, as its restart can give it a new Remote Control link.
fn restart_orchestrator(
    app: &AppHandle,
    project: &Project,
    session: &str,
    record: Option<&sessions::Session>,
    account: &str,
    token: Option<&str>,
    prompt: Option<&str>,
) -> Result<(), String> {
    let found;
    let record = match record {
        Some(r) => Some(r),
        None => {
            found = sessions::list(&home(app)?.join(".claude"));
            orchestrator_record(&found, project, session)
        }
    };
    let rules_file = data_dir(app)?.join(format!("rules-{}.md", project.id));
    let model = with_db(&app.state::<Db>(), read_settings)?.model;
    let folders = project.folders.iter().map(|f| f.path.clone());
    // An Orchestrator Harness started restarts as it always has; only a session the user started needs its pane found.
    let own = session.starts_with("harness-");
    let (add_dirs, claude): (Vec<String>, _) = match record {
        Some(r) if !own => (
            folders.filter(|p| *p != r.cwd).collect(),
            r.tmux_pane.as_deref().map(|pane| tmux::Claude { pane, pid: r.pid, cwd: &r.cwd }),
        ),
        _ => (folders.skip(1).collect(), None),
    };
    let pane = claude.as_ref().map(|c| c.pane.to_string());
    let settings = usage::settings(&usage_dir(app)?)?;
    tmux::restart(
        session,
        claude,
        &tmux::Launch {
            slug: &tmux::slug(&project.name),
            add_dirs: &add_dirs,
            model: Some(model.as_str()).filter(|m| !m.is_empty()),
            rules_file: rules_file.exists().then_some(rules_file.as_path()),
            cloud: None,
            account,
            token,
            settings: Some(&settings),
            resume: Some(record.and_then(|r| r.session_id.as_deref())),
            prompt,
        },
    )?;
    if let Some(pane) = pane.filter(|_| project.tmux_session.as_deref() != Some(session)) {
        with_db(&app.state::<Db>(), |c| db::set_project_tmux(c, &project.id, Some(session)))?;
        tmux::set_orchestrator_pane(session, &pane);
    }
    Ok(())
}

/// Every 20 seconds, for each project on Automatic whose Orchestrator runs: moves it to the first account in the
/// order with usage left, at once when its own account is at a limit, else (moving back to an earlier one) only
/// while it is neither working nor waiting on an answer. When every account is at a limit it is left alone.
fn watch_accounts(app: AppHandle) {
    std::thread::spawn(move || loop {
        let _ = check_accounts(&app);
        std::thread::sleep(std::time::Duration::from_secs(20));
    });
}

/// Every minute, each project's share of its account's usage limits, for `list_projects`; see `usage::shares`.
fn watch_usage(app: AppHandle) {
    std::thread::spawn(move || {
        let mut scans = std::collections::HashMap::new();
        loop {
            let _ = measure_usage(&app, &mut scans);
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
}

fn measure_usage(app: &AppHandle, scans: &mut std::collections::HashMap<PathBuf, usage::Scan>) -> Result<(), String> {
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, false))?;
    let home = home(app)?;
    let claude = home.join(".claude");
    let list: Vec<_> = projects
        .iter()
        .map(|p| {
            // The account its Orchestrator runs on; while it is not running, the one it is set to, Automatic as the main login.
            let account = match running_orchestrator(&projects, p) {
                Some(session) => tmux::account(&session),
                None => p.choice().filter(|a| *a != accounts::AUTO).map(String::from),
            };
            let own = workspace::root(&home).join(&p.id).to_string_lossy().into_owned();
            // The folders an Orchestrator runs in, as in `earlier_orchestrator`; its teammates' and sub-agents' transcripts are kept there too.
            // shortcut: all of a folder's conversations count, those started outside Harness and other projects' in a shared first folder included; follow the Orchestrator's own conversations and team if the bars read high.
            let folders = p.folders.first().map(|f| f.path.clone()).into_iter().chain([own]).map(|f| sessions::records_dir(&claude, &f)).collect();
            (p.id.clone(), account.unwrap_or_else(|| accounts::MAIN.into()), folders)
        })
        .collect();
    let shares = usage::shares(&usage_dir(app)?, scans, &list);
    *usage::SHARES.lock().map_err(|e| e.to_string())? = shares;
    Ok(())
}

fn check_accounts(app: &AppHandle) -> Result<(), String> {
    let db = app.state::<Db>();
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    let order = with_db(&db, accounts::order)?;
    let usage = usage_dir(app)?;
    let now = usage::now();
    let free = |a: &String| usage::limited_until(&usage, a, now).is_none();
    let mut records = None;
    for p in projects.iter().filter(|p| p.automatic) {
        let Some(session) = running_orchestrator(&projects, p) else { continue };
        let current = tmux::account(&session).unwrap_or_else(|| accounts::MAIN.into());
        let Some(want) = order.iter().find(|a| free(*a)) else { continue };
        if *want == current {
            continue;
        }
        // An account no longer in the order (removed) counts as one to move back from.
        let limited = order.contains(&current) && !free(&current);
        if !limited {
            let records = records.get_or_insert_with(|| home(app).map(|h| sessions::list(&h.join(".claude"))).unwrap_or_default());
            let busy = orchestrator_record(&records[..], p, &session).map_or(true, |s| s.working || s.asking);
            if busy {
                continue;
            }
        }
        let Ok(token) = accounts::token_for(want) else { continue };
        let _ = restart_orchestrator(app, p, &session, None, want, token.as_deref(), limited.then_some(SWITCHED_PROMPT));
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct AccountState {
    id: String,
    /// The account its Orchestrator runs on (`accounts::MAIN` for the main login).
    current: String,
    /// When `current` is at a limit, the time its usage comes back (Unix seconds).
    limited_until: Option<u64>,
    /// An account earlier in the order it will move back to, and when its usage comes back; None for "now", when the
    /// move waits for the Orchestrator to be idle.
    back_to: Option<String>,
    back_at: Option<u64>,
}

/// For the sidebar: each project on Automatic whose Orchestrator runs, with its account and when it moves back.
#[tauri::command]
fn account_states(app: AppHandle, db: State<Db>) -> Result<Vec<AccountState>, String> {
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    let order = with_db(&db, accounts::order)?;
    let usage = usage_dir(&app)?;
    let now = usage::now();
    let until = |a: &String| usage::limited_until(&usage, a, now);
    Ok(projects
        .iter()
        .filter(|p| p.automatic)
        .filter_map(|p| {
            let current = tmux::account(&running_orchestrator(&projects, p)?).unwrap_or_else(|| accounts::MAIN.into());
            let earlier = &order[..order.iter().position(|a| *a == current).unwrap_or(order.len())];
            let back = earlier.iter().find(|a| until(*a).is_none()).map(|a| (a, None)).or_else(|| earlier.iter().map(|a| (a, until(a))).min_by_key(|x| x.1));
            Some(AccountState {
                id: p.id.clone(),
                limited_until: until(&current),
                back_to: back.map(|b| b.0.clone()),
                back_at: back.and_then(|b| b.1),
                current,
            })
        })
        .collect())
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
/// unless another project's Orchestrator has that name since; with neither running, that of the first session linked
/// to the project that runs in tmux on this computer (see `linked_record`), as the page's Orchestrator row shows it.
fn running_orchestrator(projects: &[Project], project: &Project) -> Option<String> {
    let live = tmux::sessions();
    let others = |t: &String| projects.iter().any(|q| q.id != project.id && q.tmux_session.as_ref() == Some(t));
    let mut running = project.tmux_session.iter().chain(project.folders.iter().filter_map(|f| f.tmux_session.as_ref()));
    running.find(|t| live.contains(t) && !others(t)).cloned().or_else(|| {
        if project.session_ids.is_empty() {
            return None;
        }
        let records = sessions::list(&PathBuf::from(std::env::var_os("HOME")?).join(".claude"));
        linked_record(&records, project, |t| live.iter().any(|l| l == t) && !others(&t.to_string()))?.tmux_session.clone()
    })
}

/// The first session linked to the project, in the order linked, that runs in tmux on this computer, in a tmux session
/// Harness did not start for which `keep` holds; `harness-` ones are other Orchestrators' and cloud sessions'.
fn linked_record<'a>(records: &'a [sessions::Session], project: &Project, keep: impl Fn(&str) -> bool) -> Option<&'a sessions::Session> {
    project.session_ids.iter().find_map(|id| {
        records.iter().find(|s| {
            let in_tmux = s.tmux_session.as_deref().is_some_and(|t| !t.starts_with("harness-") && keep(t));
            s.bridge_session_id.as_ref() == Some(id) && s.tmux_pane.is_some() && in_tmux
        })
    })
}

/// The record of the project's Orchestrator in its tmux session `session`: the one named `-orchestrator`, else a
/// session linked to the project that `running_orchestrator` took as its Orchestrator.
fn orchestrator_record<'a>(records: &'a [sessions::Session], project: &Project, session: &str) -> Option<&'a sessions::Session> {
    records
        .iter()
        .find(|s| s.tmux_session.as_deref() == Some(session) && s.name.as_deref().is_some_and(|n| n.ends_with("-orchestrator")))
        .or_else(|| linked_record(records, project, |t| t == session))
}

/// The newest earlier conversation of the project's Orchestrator, in its first folder or its own one, whose folder
/// still exists: its id and that folder.
fn earlier_orchestrator(home: &Path, project: &Project) -> Option<(String, String)> {
    let claude = home.join(".claude");
    let name = format!("{}-orchestrator", tmux::slug(&project.name));
    let own = workspace::root(home).join(&project.id).to_string_lossy().into_owned();
    project
        .folders
        .first()
        .map(|f| f.path.clone())
        .into_iter()
        .chain([own])
        .filter(|dir| Path::new(dir).is_dir())
        .filter_map(|dir| sessions::named_conversation(&claude, &dir, &name).map(|(time, id)| (time, id, dir)))
        .max_by_key(|(time, ..)| *time)
        .map(|(_, id, dir)| (id, dir))
}

/// Writes the project's rules file as an Orchestrator starts with it: the rules from Settings, the project's
/// instructions, the Production rules when it is set to production quality, then its folders and `started_in`, the folder it runs in when
/// that is not the first. None when there are no rules.
fn write_project_rules(app: &AppHandle, project: &Project, started_in: Option<&str>) -> Result<Option<PathBuf>, String> {
    let db = app.state::<Db>();
    let settings = with_db(&db, read_settings)?;
    let instructions = with_db(&db, |c| db::get_setting(c, &instructions_key(&project.id)))?.unwrap_or_default();
    let mut rules = settings.rules.trim_end().to_string();
    if !instructions.is_empty() {
        rules = format!("{rules}\n\n## Instructions for this project\n\n{instructions}");
    }
    if project.production {
        rules = format!("{rules}\n\n{}", tmux::PRODUCTION_RULES.trim_end());
    }
    let paths: Vec<String> = project.folders.iter().map(|f| f.path.clone()).collect();
    // Listed per start, which is why every project has its own rules file.
    rules = format!("{rules}\n\n{}", tmux::folders_rules(&paths, started_in));
    rules = format!("{rules}\n\n{}", tmux::secrets_rules());
    // Each project gets its own file, so two projects starting at once never share one.
    let file = format!("rules-{}.md", project.id);
    let rules = format!("{}\n", rules.trim_start());
    tmux::write_rules(&data_dir(app)?, &file, &rules)
}

/// Held while an Orchestrator starts, so two calls cannot both find none running and start two.
static STARTING: Mutex<()> = Mutex::new(());

/// Starts the project's Orchestrator in a new tmux session, remembers it, and returns its name. It
/// runs in the project's first folder with the others as extra working directories, or in the
/// project's own folder when it has none; with an earlier conversation (see `earlier_orchestrator`) it
/// resumes that one, in the folder it started in.
#[tauri::command]
fn start_orchestrator(app: AppHandle, id: String) -> Result<String, String> {
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    launch_orchestrator(&app, &id, None)
}

/// The body of `start_orchestrator`, with `prompt` as Claude's first prompt; the caller holds `STARTING`.
fn launch_orchestrator(app: &AppHandle, id: &str, prompt: Option<&str>) -> Result<String, String> {
    let db = app.state::<Db>();
    // The id names the rules file and the project's folder, so only a real id may.
    uuid::Uuid::parse_str(id).map_err(|_| format!("No project with id {id}."))?;
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let project = projects.iter().find(|p| p.id == id).cloned().ok_or_else(|| format!("No project with id {id}."))?;
    // The sidebar shows a running one, its own or one an older version started in a folder (unless another
    // project's Orchestrator has its name since), as the Orchestrator, so a call now would start a second.
    if let Some(t) = running_orchestrator(&projects, &project) {
        return Err(format!("This project's Orchestrator is already running, in tmux session {t}."));
    }
    // Before anything is written, so a missing token leaves the Orchestrator stopped with the error shown.
    let usage = usage_dir(app)?;
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &usage))?;
    let token = accounts::token_for(&account)?;
    let settings = with_db(&db, read_settings)?;
    let earlier = earlier_orchestrator(&home(app)?, &project);
    let paths: Vec<String> = project.folders.iter().map(|f| f.path.clone()).collect();
    let model = Some(settings.model.as_str()).filter(|m| !m.is_empty());
    let (dir, add_dirs) = match (&earlier, paths.split_first()) {
        // `--resume` finds a conversation only from the folder it started in.
        (Some((_, d)), Some((first, _))) if d != first => (d.clone(), paths.clone()),
        (_, Some((first, rest))) => (first.clone(), rest.to_vec()),
        (_, None) => (workspace::ensure(&home(app)?, id)?.to_string_lossy().into_owned(), Vec::new()),
    };
    let rules_file = write_project_rules(app, &project, Some(dir.as_str()).filter(|_| !paths.is_empty()))?;
    let settings = usage::settings(&usage)?;
    let launch = tmux::Launch {
        slug: &tmux::slug(&project.name),
        add_dirs: &add_dirs,
        model,
        rules_file: rules_file.as_deref(),
        cloud: None,
        account: &account,
        token: token.as_deref(),
        settings: Some(&settings),
        resume: earlier.as_ref().map(|(conversation, _)| Some(conversation.as_str())),
        prompt,
    };
    let name = tmux::start(&dir, &launch)?;
    with_db(&db, |c| db::set_project_tmux(c, id, Some(name.as_str())))?;
    Ok(name)
}

/// Starts the assistant (see tools.rs), or finds it running, and returns its tmux session's name: Claude Code in a
/// folder of its own, on the main login, with the tool server as its only tools and no Remote Control.
#[tauri::command]
async fn start_assistant(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        let tools = app.try_state::<tools::Tools>().ok_or("The assistant's tools did not start with Harness. Quit Harness and open it again.")?;
        let dir = home(&app)?.join("harness-harness").join("assistant");
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let rules = tmux::write_rules(&data_dir(&app)?, "assistant-rules.md", tools::RULES)?.ok_or("The assistant has no rules.")?;
        let model = with_db(&app.state::<Db>(), read_settings)?.model;
        let mut command = format!("claude --name {}", tmux::ASSISTANT);
        if tmux::MODELS.contains(&model.as_str()) {
            command += &format!(" --model {model}");
        }
        // Manual, so a default mode in the user's settings cannot skip the questions for the tools that ask first.
        command += &format!(
            " --append-system-prompt-file {} --mcp-config {} --strict-mcp-config --permission-mode manual --tools '' --allowedTools {}",
            tmux::shell_quote(&rules.to_string_lossy()),
            tmux::shell_quote(&tools::config_file(&app)?.to_string_lossy()),
            tmux::shell_quote(&tools::allowed()),
        );
        tmux::assistant(&dir.to_string_lossy(), &tools.start, &command)?;
        Ok(tmux::ASSISTANT.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Turns the project's production quality switch on or off; its Orchestrator starts with the Production rules
/// when on. Running sessions are not told: a caller changing it on a running project must tell them.
#[tauri::command]
fn set_project_production(db: State<Db>, id: String, production: bool) -> Result<Project, String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    with_db(&db, |c| db::set_setting(c, &db::production_key(&id), if production { "1" } else { "0" }))?;
    project.production = production;
    Ok(project)
}

/// The most text `send_task` takes, in bytes; on a fresh start it is typed into a shell as part of the command line.
const MAX_TASK_BYTES: usize = 100_000;

/// Hands the project's Orchestrator a task as the page's Bug, Feature and Research buttons do (`Bug: <text>`):
/// types it into its terminal when it runs, or starts it with the task as its first prompt when it does not.
/// An error, and nothing sent, while its terminal shows a question or permission prompt.
#[tauri::command]
fn send_task(app: AppHandle, id: String, kind: String, text: String) -> Result<(), String> {
    let prefix = match kind.as_str() {
        "bug" => "Bug",
        "feature" => "Feature",
        "research" => "Research",
        _ => return Err("The kind of task must be bug, feature or research.".into()),
    };
    let text = text.trim();
    if text.is_empty() {
        return Err("The task has no text.".into());
    }
    if text.len() > MAX_TASK_BYTES {
        return Err(format!("The task is longer than {MAX_TASK_BYTES} bytes."));
    }
    let message = format!("{prefix}: {text}");
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, true))?;
    let project = projects.iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    let Some(session) = running_orchestrator(&projects, project) else {
        return launch_orchestrator(&app, &id, Some(message.as_str())).map(drop);
    };
    // As the page finds it: the session's `-orchestrator` or the linked session taken as it, else any Claude in that tmux session.
    let records = sessions::list(&home(&app)?.join(".claude"));
    let record = orchestrator_record(&records, project, &session)
        .or_else(|| records.iter().find(|s| s.tmux_session.as_deref() == Some(session.as_str())));
    let Some(pane) = record.and_then(|r| r.tmux_pane.as_deref()) else {
        return Err("Claude Code is not running in this project's Orchestrator's terminal yet. Try again in a moment.".into());
    };
    if tmux::prompting(pane)? {
        return Err("Not sent: the Orchestrator is asking a question or for permission in its terminal. Answer it there, then send again.".into());
    }
    send_message(&app, pane, &message)
}

/// Makes the running Claude session `session_id`, started by the user in tmux on this computer, the project's
/// Orchestrator: writes the project's rules file as `start_orchestrator` does, remembers its tmux session as the
/// project's, and starts Claude again in its pane on the same conversation, with the rules, name and account an
/// Orchestrator gets.
#[tauri::command]
fn make_orchestrator(app: AppHandle, db: State<Db>, id: String, session_id: String) -> Result<(), String> {
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    // The id names the rules file, so only a real id may.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let project = projects.iter().find(|p| p.id == id).cloned().ok_or_else(|| format!("No project with id {id}."))?;
    let running = running_orchestrator(&projects, &project);
    let records = sessions::list(&home(&app)?.join(".claude"));
    let record = records.iter().find(|s| s.session_id.as_deref() == Some(session_id.as_str())).ok_or("This session is no longer running.")?;
    let (Some(session), Some(_)) = (record.tmux_session.clone(), record.tmux_pane.as_ref()) else {
        return Err("This session is not running in tmux on this computer.".into());
    };
    // A linked session already shown as the Orchestrator may still become it, to get its name and rules.
    if running.is_some_and(|t| t != session) {
        return Err("This project's Orchestrator is already running, so another session cannot become it.".into());
    }
    // Its tmux session would then be two things at once: running_orchestrator skips a name another project holds.
    let taken = projects.iter().any(|q| {
        let folders = q.folders.iter().chain(&q.cloud_sessions).filter_map(|f| f.tmux_session.as_ref());
        q.tmux_session.iter().chain(folders).any(|t| *t == session)
    });
    // `harness-` names are Harness's own, which restart_orchestrator restarts by their lowest pane.
    if taken || session.starts_with("harness-") {
        return Err("This session's tmux session already belongs to an Orchestrator or a cloud session.".into());
    }
    if record.working {
        return Err("This session is working. Try again when it is idle.".into());
    }
    if record.asking {
        return Err("This session is waiting for an answer to a question. Try again once it is answered.".into());
    }
    // Before anything is written, so a missing token leaves everything as it was.
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &usage_dir(&app)?))?;
    let token = accounts::token_for(&account)?;
    write_project_rules(&app, &project, Some(record.cwd.as_str()))?;
    // restart_orchestrator remembers it as the project's Orchestrator once restarted.
    restart_orchestrator(&app, &project, &session, Some(record), &account, token.as_deref(), None)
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
    let project = with_db(&db, |c| db::list_projects(c, true))?.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &usage_dir(&app)?))?;
    let token = accounts::token_for(&account)?;
    let launch = tmux::Launch {
        slug: "",
        add_dirs: &[],
        model: None,
        rules_file: None,
        cloud: Some(&text),
        account: &account,
        token: token.as_deref(),
        settings: None,
        resume: None,
        prompt: None,
    };
    let name = tmux::start(&dir, &launch)?;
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

/// The assistant's session for its conversation page, with no pane while one of Claude Code's choices shows in
/// its terminal, so nothing is typed into it; None while Claude Code is starting.
#[tauri::command]
async fn assistant_state(app: AppHandle) -> Result<Option<sessions::Assistant>, String> {
    let claude = home(&app)?.join(".claude");
    tauri::async_runtime::spawn_blocking(move || {
        let mut a = sessions::assistant(&claude);
        if let Some(a) = a.as_mut() {
            a.pane = a.pane.take().filter(|p| tmux::choosing(p) == Ok(false));
        }
        a
    })
    .await
    .map_err(|e| e.to_string())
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

// For the sidebar's sweep of every project: one answer per repository shared for 5 minutes by the Mac and the phone.
#[tauri::command]
async fn swept_pull_requests(cwd: String) -> Result<serde_json::Value, String> {
    let age = std::time::Duration::from_secs(300);
    tauri::async_runtime::spawn_blocking(move || git::pull_requests_within(Path::new(&cwd), age)).await.map_err(|e| e.to_string())?
}

// `number` is a u32, so anything but a whole number is refused before `gh` sees it.
#[tauri::command]
async fn pull_request_diff(cwd: String, number: u32) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_request_diff(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pull_request_image(cwd: String, url: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_request_image(Path::new(&cwd), &url)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn merge_pull_request(cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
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

/// Saves an image added to a message at the Mac; the page sends its bytes as the raw body. The phone's comes
/// through remote.rs `attach`.
#[tauri::command]
async fn save_attachment(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("No image was sent.".into()) };
    let bytes = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || attachments::save(&app, &bytes)).await.map_err(|e| e.to_string())?
}

/// Types `text` into a session's own tmux pane (`%<number>`) and presses Enter.
#[tauri::command]
async fn send_to_pane(app: AppHandle, pane: String, text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || send_message(&app, &pane, &text)).await.map_err(|e| e.to_string())?
}

/// Every message typed into a session's pane goes through here: the saved images it carries are pasted on their own,
/// so Claude Code attaches them (attachments::split, tmux::send).
fn send_message(app: &AppHandle, pane: &str, text: &str) -> Result<(), String> {
    let (images, text) = attachments::split(app, text)?;
    tmux::send(pane, &images, &text)
}

/// Whether a session's own tmux pane (`%<number>`) shows a question or permission prompt; only the answer leaves the Mac.
#[tauri::command]
async fn pane_prompting(pane: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || tmux::prompting(&pane)).await.map_err(|e| e.to_string())?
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

/// What Harness needs on this Mac and whether each is found, for the first-start setup page. Mac window only:
/// not in remote::REMOTE.
#[tauri::command]
async fn setup_check(db: State<'_, Db>) -> Result<setup::Check, String> {
    let saved_accounts = !with_db(&db, accounts::names)?.is_empty();
    tauri::async_runtime::spawn_blocking(move || setup::check(saved_accounts)).await.map_err(|e| e.to_string())
}

/// The setup page's terminal id, fixed so a second open replaces the first instead of leaving a Claude Code running.
const SETUP_TERMINAL: &str = "setup";

/// The temporary folder the setup session runs in, under the app's data folder.
fn setup_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("setup"))
}

/// Starts the temporary Claude Code session that installs what is missing, in a terminal of its own (not tmux).
/// `missing` names checklist items; only those the app knows reach the first prompt.
#[tauri::command]
fn open_setup_terminal(
    app: AppHandle,
    terms: State<Terminals>,
    missing: Vec<String>,
    rows: u16,
    cols: u16,
    on_output: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let dir = setup_dir(&app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    terms.spawn(SETUP_TERMINAL, setup::command(&dir, &missing)?, rows, cols, move |bytes| {
        let _ = on_output.send(InvokeResponseBody::Raw(bytes));
    })
}

/// Runs `gh auth login` in the setup terminal, in place of the Claude Code session, for the user to answer.
#[tauri::command]
fn open_gh_login(
    app: AppHandle,
    terms: State<Terminals>,
    rows: u16,
    cols: u16,
    on_output: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let dir = setup_dir(&app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    terms.spawn(SETUP_TERMINAL, setup::gh_login(&dir)?, rows, cols, move |bytes| {
        let _ = on_output.send(InvokeResponseBody::Raw(bytes));
    })
}

/// Ends the setup session and removes its folder if it is empty.
#[tauri::command]
fn end_setup(app: AppHandle, terms: State<Terminals>) -> Result<(), String> {
    terms.close(SETUP_TERMINAL)?;
    // remove_dir refuses a folder with anything in it, which is then left for the user.
    let _ = std::fs::remove_dir(setup_dir(&app)?);
    Ok(())
}

/// The secrets agents are waiting for (see secrets.rs): name and reason, never a value.
#[tauri::command]
fn secret_requests() -> Vec<secrets::Request> {
    secrets::requests()
}

#[tauri::command]
fn save_secret(id: String, value: String) -> Result<(), String> {
    secrets::save(&id, &value)
}

#[tauri::command]
fn cancel_secret(id: String) {
    secrets::cancel(&id)
}

fn main() {
    // Claude Code runs this binary as an Orchestrator's status line and hook (see usage.rs): no window then.
    let args: Vec<String> = std::env::args().collect();
    if let [_, what, dir] = args.as_slice() {
        if what == "statusline" || what == "limit-hit" {
            std::process::exit(usage::run(what, Path::new(dir)));
        }
    }
    // An agent asking for a secret (see secrets.rs): no window then.
    if args.get(1).is_some_and(|a| a == "secret") {
        std::process::exit(secrets::run(&args[2..]));
    }
    // First, while this is the only thread: it sets PATH, which other threads may be reading.
    shell_path::fix();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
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
            let _ = setup::install_skill();
            app.manage::<Db>(Mutex::new(conn));
            app.manage(Terminals::default());
            app.manage(sessions::ArtifactScans::default());
            app.manage(remote::Remote::default());
            remote::watch(app.handle().clone());
            let handle = app.handle().clone();
            std::thread::spawn(move || attachments::clean(&handle));
            // Without it the app still runs; `start_assistant` says the tools did not start.
            if let Ok(tools) = tools::start(app.handle()) {
                app.manage(tools);
            }
            app.manage(update::Updates::default());
            update::start(app.handle().clone());
            watch_accounts(app.handle().clone());
            watch_usage(app.handle().clone());
            notify::watch(app.handle().clone());
            secrets::start(app.handle().clone());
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
            folder_options,
            clone_repo,
            start_orchestrator,
            start_assistant,
            make_orchestrator,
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
            slack_token_status,
            save_slack_token,
            remove_slack_token,
            slack_threads,
            slack_thread,
            dismiss_slack_thread,
            remove_slack_channel,
            send_slack_reply,
            set_project_account,
            set_project_automatic,
            set_automatic,
            set_project_production,
            send_task,
            account_states,
            get_collapsed_groups,
            save_collapsed_groups,
            remote_access,
            set_remote_access,
            new_remote_token,
            push_status,
            push_subscribe,
            push_unsubscribe,
            push_phones,
            remove_push_phone,
            mac_in_use,
            app_version,
            update_status,
            health,
            release_history,
            restart_to_update,
            tmux_sessions,
            list_remote_sessions,
            transcript_log,
            assistant_state,
            session_artifacts,
            git_repo,
            pull_requests,
            swept_pull_requests,
            commented_pull_requests,
            pull_request_diff,
            pull_request_image,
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
            save_attachment,
            pane_prompting,
            open_terminal,
            write_terminal,
            resize_terminal,
            close_terminal,
            setup_check,
            open_setup_terminal,
            open_gh_login,
            end_setup,
            secret_requests,
            save_secret,
            cancel_secret
        ])
        .build(tauri::generate_context!())
        .expect("error while running Harness")
        .run(|app, event| {
            // Detach every tmux client; the tmux sessions themselves keep running. Also on Restart to update.
            if let RunEvent::Exit = event {
                update::hold();
                app.state::<Terminals>().close_all();
                remote::stop(app);
            }
        });
}
