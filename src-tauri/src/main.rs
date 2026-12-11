#[cfg(windows)]
compile_error!("Harness does not support Windows.");

mod accounts;
mod agent;
mod attachments;
mod db;
mod files;
mod git;
mod notify;
mod personas;
mod prompts;
mod push;
mod queue;
mod remote;
mod secrets;
mod sessions;
mod setup;
mod shell_path;
mod terminal;
mod tmux;
mod tools;
mod update;
mod usage;
mod workspace;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use db::{instructions_key, state_key, Project};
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
async fn list_projects(app: AppHandle, include_archived: bool) -> Result<Vec<Project>, String> {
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

/// Saves the sidebar order of projects, as dragged.
#[tauri::command]
fn reorder_projects(db: State<Db>, ids: Vec<String>) -> Result<(), String> {
    with_db(&db, |c| db::reorder_projects(c, &ids))
}

/// Archives the project, then closes its queue workers' and conversations' panes and ends its cloud sessions. A
/// terminal attached to one exits with it. Archived first so a failure ends nothing; closing a pane cannot fail.
#[tauri::command]
fn archive_project(db: State<Db>, id: String) -> Result<Project, String> {
    let project = with_db(&db, |c| db::archive_project(c, &id))?;
    let items = with_db(&db, db::all_queue_items)?;
    items.iter().filter(|i| i.project_id == id).filter_map(|i| i.worker_pane.as_deref()).for_each(|p| drop(tmux::kill_pane(p)));
    project.cloud_sessions.iter().filter_map(|f| f.tmux_session.as_ref()).for_each(|t| tmux::kill(t));
    Ok(project)
}

#[tauri::command]
fn unarchive_project(db: State<Db>, id: String) -> Result<Project, String> {
    with_db(&db, |c| db::unarchive_project(c, &id))
}

/// Forgets the project. Its folders, its folder under ~/harness-harness/projects and its tmux sessions are left as
/// they are.
#[tauri::command]
fn delete_project(db: State<Db>, id: String) -> Result<(), String> {
    with_db(&db, |c| db::delete_project(c, &id))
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

/// The personas as JSON for Claude Code's `--agents`, in the app's data folder; written at app start and on each
/// Settings save, and read by each queue worker's and conversation's start.
const AGENTS_FILE: &str = "agents.json";

/// The app's identifier, naming its data folder; a debug build's differs, so `cargo tauri dev` never opens the
/// installed app's database and queue.
fn identifier() -> &'static str {
    if cfg!(debug_assertions) { "dev.harness.desktop.dev" } else { "dev.harness.desktop" }
}

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map(|d| d.with_file_name(identifier())).map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
struct Settings {
    rules: String,
    /// One of `tmux::MODELS`, or empty for Claude Code's default.
    model: String,
    relevant_prs_only: bool,
    folders_location: String,
    notify_mac: bool,
    auto_update: bool,
    /// How many queue workers run at the same time (queue.rs).
    agents_at_once: usize,
    /// The `--permission-mode` workers and conversations start with (one of PERMISSION_MODES), or empty for none.
    permission_mode: String,
    /// How new workers and conversations run: `terminal` (in tmux) or `json` (`claude -p`, agent.rs).
    agent_mode: String,
    /// The app-wide Automatic switch (`db::AUTOMATIC`), saved by `set_automatic`, not `save_settings`.
    automatic: bool,
    default_rules: &'static str,
    production_rules: &'static str,
    personas: personas::Store,
    default_personas: Vec<personas::Persona>,
}

/// The setting key of Settings' permission mode, and the modes `claude --permission-mode` accepts.
const PERMISSION_MODE: &str = "permission_mode";
const PERMISSION_MODES: &[&str] = &["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"];
/// The setting key of how new agents run, and its values.
const AGENT_MODE: &str = "agent_mode";
const AGENT_MODES: &[&str] = &["terminal", "json"];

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
        // Never saved: off.
        auto_update: db::get_setting(c, update::AUTO)?.as_deref() == Some("true"),
        agents_at_once: queue::agents_at_once(c)?,
        // Never saved: empty, Claude Code's default.
        permission_mode: db::get_setting(c, PERMISSION_MODE)?.unwrap_or_default(),
        // Never saved: in a terminal.
        agent_mode: db::get_setting(c, AGENT_MODE)?.filter(|m| AGENT_MODES.contains(&m.as_str())).unwrap_or_else(|| "json".into()),
        // Never saved: on.
        automatic: db::get_setting(c, db::AUTOMATIC)?.as_deref() != Some("false"),
        default_rules: tmux::DEFAULT_RULES,
        production_rules: tmux::PRODUCTION_RULES,
        personas: personas::load(c)?,
        default_personas: personas::defaults(),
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
    auto_update: bool,
    agents_at_once: usize,
    permission_mode: String,
    agent_mode: String,
    personas: Vec<personas::Persona>,
    // The newer defaults the user has not yet chosen for, by persona name.
    newer_pending: Vec<String>,
) -> Result<(), String> {
    if !model.is_empty() && !tmux::MODELS.contains(&model.as_str()) {
        return Err(format!("Unknown model {model}."));
    }
    personas::validate(&personas, tmux::MODELS)?;
    if agents_at_once == 0 {
        return Err("Agents at once must be at least 1.".into());
    }
    if !permission_mode.is_empty() && !PERMISSION_MODES.contains(&permission_mode.as_str()) {
        return Err(format!("Unknown permission mode {permission_mode}."));
    }
    if !AGENT_MODES.contains(&agent_mode.as_str()) {
        return Err(format!("Unknown agent mode {agent_mode}."));
    }
    std::fs::write(data_dir(&app)?.join(AGENTS_FILE), personas::agents_json(&personas)).map_err(|e| format!("Could not save the personas file: {e}"))?;
    tmux::write_rules(&data_dir(&app)?, "rules.md", &rules)?;
    with_db(&db, |c| {
        personas::save(c, personas, &newer_pending)?;
        db::set_setting(c, "rules", &rules)?;
        db::set_setting(c, "model", &model)?;
        db::set_setting(c, "relevant_prs_only", &relevant_prs_only.to_string())?;
        db::set_setting(c, "folders_location", &folders_location)?;
        db::set_setting(c, notify::MAC, &notify_mac.to_string())?;
        db::set_setting(c, update::AUTO, &auto_update.to_string())?;
        db::set_setting(c, queue::AGENTS_AT_ONCE, &agents_at_once.to_string())?;
        db::set_setting(c, PERMISSION_MODE, &permission_mode)?;
        db::set_setting(c, AGENT_MODE, &agent_mode)
    })?;
    queue::nudge();
    Ok(())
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

/// The saved JSON object of a project's state, `{}` when none.
fn read_project_state(c: &Connection, id: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    Ok(db::get_setting(c, &state_key(id))?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

/// A project's last view and unsent text, read by each device when it opens the project.
#[tauri::command]
fn get_project_state(db: State<Db>, id: String) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    with_db(&db, |c| read_project_state(c, &id))
}

/// Merges `state` into the saved object: each key given replaces the saved one, and null removes it,
/// so a device saving its view does not overwrite text typed on another.
#[tauri::command]
fn save_project_state(db: State<Db>, id: String, state: serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
    // The id names a settings key, so only a real id may be saved.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    with_db(&db, |c| {
        let mut saved = read_project_state(c, &id)?;
        for (k, v) in state {
            if v.is_null() {
                saved.remove(&k);
            } else {
                saved.insert(k, v);
            }
        }
        db::set_setting(c, &state_key(&id), &serde_json::Value::Object(saved).to_string())
    })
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
                    "Sessions on {name} get no answers from Claude until the limit resets. Queue workers and \
                     conversations of projects set to Automatic move to another account with usage left within a \
                     minute; for other sessions, choose another account in the project's settings."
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

/// One Claude account's limits for the sidebar footer: (percent used, reset time) for the five-hour window, then the
/// weekly one; None for a window not reported yet or already reset.
#[derive(serde::Serialize)]
struct AccountUsage {
    account: String,
    windows: [Option<(f64, u64)>; 2],
    /// The account Automatic starts new sessions on now.
    active: bool,
}

/// Every account in Automatic's order, paused ones too, the main login first, with its last reported usage.
#[tauri::command]
fn account_usage(app: AppHandle, db: State<Db>) -> Result<Vec<AccountUsage>, String> {
    let usage = usage_dir(&app)?;
    let now = usage::now();
    let (order, active) =
        with_db(&db, |c| Ok((accounts::all_order(c)?, accounts::pick(c, Some(accounts::AUTO), &usage)?)))?;
    Ok(order
        .into_iter()
        .map(|account| {
            let w = usage::windows(&usage, &account);
            let pick = |name: &str| w.iter().find(|x| x.2 == name && x.1 > now).map(|x| (x.0, x.1));
            AccountUsage { windows: [pick("five-hour"), pick("weekly")], active: account == active, account }
        })
        .collect())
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

/// Quits and opens Harness again, from the About dialog; tmux sessions and the agents in them keep running, as on an update.
#[tauri::command]
fn restart_app(app: AppHandle) -> Result<(), String> {
    update::restart(&app)
}

/// Empty instructions are saved as "", which means none.
#[tauri::command]
fn save_project_settings(db: State<Db>, id: String, instructions: String) -> Result<(), String> {
    // The id names a settings key, so only a real id may be saved.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    with_db(&db, |c| db::set_setting(c, &instructions_key(&id), instructions.trim()))
}

/// Names of the saved Claude accounts, oldest first; never their tokens.
#[tauri::command]
fn list_claude_accounts(db: State<Db>) -> Result<Vec<String>, String> {
    with_db(&db, accounts::names)
}

/// Names of the saved Claude accounts that Automatic skips.
#[tauri::command]
fn list_paused_claude_accounts(db: State<Db>) -> Result<Vec<String>, String> {
    with_db(&db, accounts::paused)
}

/// Pauses or resumes a saved account for Automatic. Sessions already running stay on it; new ones skip it.
/// Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
fn set_claude_account_paused(db: State<Db>, name: String, paused: bool) -> Result<(), String> {
    with_db(&db, |c| accounts::set_paused(c, &name, paused))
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

/// Puts the project on Automatic (`account` is `accounts::AUTO`), or turns Automatic off for it and puts it on the main
/// login (`account` empty) or a saved account, saving both in one step (see `apply_account`).
#[tauri::command]
fn set_project_account(app: AppHandle, db: State<Db>, id: String, account: String) -> Result<(), String> {
    let auto = account == accounts::AUTO;
    if !auto && !account.is_empty() && !with_db(&db, accounts::names)?.contains(&account) {
        return Err(format!("There is no saved account named {account}."));
    }
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    project.automatic = auto;
    if !auto {
        project.account = Some(account.clone()).filter(|a| !a.is_empty());
    }
    apply_account(&app, &project, |c| {
        if !auto {
            db::set_setting(c, &db::account_key(&id), &account)?;
        }
        db::set_setting(c, &db::automatic_key(&id), if auto { "1" } else { "0" })
    })
}

/// Turns Automatic on or off for this project alone, over the app-wide switch.
#[tauri::command]
fn set_project_automatic(app: AppHandle, db: State<Db>, id: String, on: bool) -> Result<(), String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    project.automatic = on;
    apply_account(&app, &project, |c| db::set_setting(c, &db::automatic_key(&id), if on { "1" } else { "0" }))
}

/// The app-wide Automatic switch, for every project without its own.
#[tauri::command]
fn set_automatic(db: State<Db>, on: bool) -> Result<(), String> {
    with_db(&db, |c| db::set_setting(c, db::AUTOMATIC, &on.to_string()))
}

/// Saves with `save` the account settings `project` already holds, once the account that now applies has its token.
/// Workers and conversations take the account when they start; on Automatic, `queue::move_off_limits` moves them
/// when it reaches a usage limit.
fn apply_account(app: &AppHandle, project: &db::Project, save: impl FnOnce(&Connection) -> Result<(), String>) -> Result<(), String> {
    let db = app.state::<Db>();
    let usage = usage_dir(app)?;
    let now_on = with_db(&db, |c| accounts::pick(c, project.choice(), &usage))?;
    // Read before anything changes, so a missing token leaves the project as it was.
    accounts::token_for(&now_on)?;
    with_db(&db, save)
}

/// Where usage.rs keeps each account's limits.
fn usage_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("usage"))
}

/// Every minute, each project's share of its account's usage limits, for `list_projects`; see `usage::shares`.
fn watch_usage(app: AppHandle) {
    std::thread::spawn(move || {
        let mut scans = std::collections::HashMap::new();
        loop {
            let _ = measure_usage(&app, &mut scans);
            if let Err(e) = queue::move_off_limits(&app) {
                eprintln!("usage: {e}");
            }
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
            // The account it is set to, Automatic as the main login.
            let account = p.choice().filter(|a| *a != accounts::AUTO).map(String::from);
            let own = workspace::root(&home).join(&p.id).to_string_lossy().into_owned();
            // The project's first folder and its own one.
            // shortcut: all of a folder's conversations count, those started outside Harness and other projects' in a shared first folder included; add the workers' working trees if the bars read low.
            let folders = p.folders.first().map(|f| f.path.clone()).into_iter().chain([own]).map(|f| sessions::records_dir(&claude, &f)).collect();
            (p.id.clone(), account.unwrap_or_else(|| accounts::MAIN.into()), folders)
        })
        .collect();
    let shares = usage::shares(&usage_dir(app)?, scans, &list);
    *usage::SHARES.lock().map_err(|e| e.to_string())? = shares;
    Ok(())
}

/// Names of the session panel's collapsed groups, shared by the Mac's window and the phone; None when never saved.
#[tauri::command]
fn get_collapsed_groups(db: State<Db>) -> Result<Option<Vec<String>>, String> {
    let saved = with_db(&db, |c| db::get_setting(c, "collapsed_groups"))?;
    saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()
}

/// Stored as a JSON array of strings under `collapsed_groups`.
#[tauri::command]
fn save_collapsed_groups(db: State<Db>, groups: Vec<String>) -> Result<(), String> {
    check_collapsed_groups(&groups)?;
    let value = serde_json::to_string(&groups).map_err(|e| e.to_string())?;
    with_db(&db, |c| db::set_setting(c, "collapsed_groups", &value))
}

/// No count limit: each project adds up to 9 entries (see seedCollapsed in App.tsx), and a cap made saves fail.
fn check_collapsed_groups(groups: &[String]) -> Result<(), String> {
    if groups.iter().any(|g| g.is_empty() || g.len() > 100) {
        return Err("Each group name must be 1 to 100 bytes.".into());
    }
    Ok(())
}

/// What the user last saw of each thing that can turn blue (`unreadKey` → rank, see `seen` in App.tsx), shared by
/// the Mac's window and the phone; None when never saved.
#[tauri::command]
fn get_seen(db: State<Db>) -> Result<Option<std::collections::BTreeMap<String, u8>>, String> {
    let saved = with_db(&db, |c| db::get_setting(c, "seen"))?;
    saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()
}

/// Merges the changed entries into the map stored under `seen`, under the database lock, so two devices saving at
/// once each keep the other's entries.
#[tauri::command]
fn save_seen(db: State<Db>, changed: std::collections::BTreeMap<String, u8>) -> Result<(), String> {
    check_seen(&changed)?;
    with_db(&db, |c| {
        let mut seen: std::collections::BTreeMap<String, u8> = match db::get_setting(c, "seen")? {
            Some(v) => serde_json::from_str(&v).map_err(|e| e.to_string())?,
            None => Default::default(),
        };
        seen.extend(changed);
        db::set_setting(c, "seen", &serde_json::to_string(&seen).map_err(|e| e.to_string())?)
    })
}

/// A key holds a session id, a tmux session or an agent name; ranks run 0 to 2 (itemRank in App.tsx).
fn check_seen(changed: &std::collections::BTreeMap<String, u8>) -> Result<(), String> {
    if changed.iter().any(|(k, &r)| k.is_empty() || k.len() > 1000 || r > 2) {
        return Err("Each seen key must be 1 to 1000 bytes, and each rank 0 to 2.".into());
    }
    Ok(())
}

/// The project's rules for a queue worker: the project's instructions, and the Production rules when it is set to
/// production quality. A worker gets the rules from Settings first, then these, then the secrets rules and
/// queue::WORKER_RULES.
fn worker_rules(app: &AppHandle, project: &Project) -> Result<String, String> {
    let instructions = with_db(&app.state::<Db>(), |c| db::get_setting(c, &instructions_key(&project.id)))?.unwrap_or_default();
    let mut rules = String::new();
    if !instructions.is_empty() {
        rules = format!("## Instructions for this project\n\n{instructions}");
    }
    if project.production {
        rules = format!("{rules}\n\n{}", tmux::PRODUCTION_RULES.trim_end());
    }
    Ok(rules.trim_start().to_string())
}

/// Held while the assistant starts, so two calls cannot both find none running and start two.
static STARTING: Mutex<()> = Mutex::new(());

/// The tool server start (`tools::Tools::start`) the assistant without a terminal was started for.
static ASSISTANT_START: Mutex<Option<String>> = Mutex::new(None);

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
        let handle = format!("{}{}", agent::PREFIX, tmux::ASSISTANT);
        if with_db(&app.state::<Db>(), read_settings)?.agent_mode != "json" {
            agent::stop(&handle)?;
            tmux::assistant(&dir.to_string_lossy(), &tools.start, &command)?;
            return Ok(tmux::ASSISTANT.to_string());
        }
        let mut started = ASSISTANT_START.lock().unwrap_or_else(|e| e.into_inner());
        if agent::alive(&handle) && started.as_deref() == Some(tools.start.as_str()) {
            return Ok(handle);
        }
        if tmux::sessions().iter().any(|s| s == tmux::ASSISTANT) {
            tmux::kill(tmux::ASSISTANT);
        }
        // One left from an earlier app start holds an old port and token for the tool server: it goes on with --continue.
        agent::stop(&handle)?;
        if agent::session_id(&handle).is_some() {
            command += " --continue";
        }
        with_db(&app.state::<Db>(), |c| agent::reset(c, &handle))?;
        agent::start(tmux::ASSISTANT, &dir.to_string_lossy(), accounts::MAIN, None, &command, None)?;
        *started = Some(tools.start.clone());
        Ok(handle)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Turns the project's production quality switch on or off; queue workers start with the Production rules when on.
/// shortcut: running workers are not told; tell them if a switch mid-task matters.
#[tauri::command]
fn set_project_production(db: State<Db>, id: String, production: bool) -> Result<Project, String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    with_db(&db, |c| db::set_setting(c, &db::production_key(&id), if production { "1" } else { "0" }))?;
    project.production = production;
    Ok(project)
}

#[derive(serde::Serialize)]
struct CloudStarted {
    name: String,
    /// `text` named an existing cloud session, so `claude --teleport` runs, not `claude --cloud`.
    teleport: bool,
}

/// Runs `claude --teleport <session ID>` when `text` is an existing cloud session's ID or link, else
/// `claude --cloud <text>` (see `tmux::start_cloud`), in the folder (the home folder when `path` is empty)
/// in a new tmux session, remembers it as one of the project's cloud sessions with `path` as given
/// and returns its name.
#[tauri::command]
fn start_cloud(app: AppHandle, db: State<Db>, id: String, path: String, text: String) -> Result<CloudStarted, String> {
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

/// `owner/name` of each folder's `origin` remote, in order; `None` for a folder without one.
#[tauri::command]
async fn folder_repos(paths: Vec<String>) -> Result<Vec<Option<String>>, String> {
    tauri::async_runtime::spawn_blocking(move || paths.iter().map(|p| git::origin_owner_name(Path::new(p))).collect())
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
        let handle = format!("{}{}", agent::PREFIX, tmux::ASSISTANT);
        if agent::alive(&handle) {
            // Before its first message it has no session yet; its page shows the introduction meanwhile.
            return Some(agent::session_id(&handle).map_or_else(|| sessions::Assistant::starting(&handle), |id| sessions::assistant_in(&claude, Some(handle.clone()), id)));
        }
        let mut a = sessions::assistant(&claude);
        if let Some(a) = a.as_mut() {
            a.pane = a.pane.take().filter(|p| tmux::choosing(p) == Ok(false));
        }
        a
    })
    .await
    .map_err(|e| e.to_string())
}

/// `pane`: the agent's tmux pane (`%<number>`), read for a call it shows running before the transcript has it.
#[tauri::command]
fn transcript_log(app: AppHandle, session_id: String, transcript: String, pane: Option<String>) -> Result<Vec<sessions::Entry>, String> {
    let running = pane.as_deref().and_then(tmux::running_command);
    let mut log = sessions::transcript_log(&home(&app)?.join(".claude"), &session_id, &transcript, running.as_deref())?;
    // shortcut: these go after the transcript's entries, not at their place in it; give them times if order matters.
    if let Some(p) = pane.filter(|p| agent::is_json(p) && transcript == session_id) {
        log.extend(sessions::raw_entries(&agent::unknown(&p)));
    }
    Ok(log)
}

/// What queue item `item_id`'s agent was started with, for its Raw prompt tab (queue.rs `raw_prompt`).
#[tauri::command]
fn raw_prompt(app: AppHandle, item_id: i64) -> Result<String, String> {
    queue::raw_prompt(&app, item_id)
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

/// The tokens spent on the pull request whose branch is `path` (usePoll's name for it) in the repository at `cwd`, as
/// `usage::pull_request_tokens` counts them, in the transcript folders of that repository, its working tree for the branch,
/// and its project's first folder and own folder: the sessions of the queue workers on the branch, and what was written on
/// the branch in the repository or its working trees.
#[tauri::command]
async fn pull_request_tokens(app: AppHandle, cwd: String, path: String) -> Result<[u64; 4], String> {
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
async fn git_repo(cwd: String) -> Result<git::Repo, String> {
    tauri::async_runtime::spawn_blocking(move || git::repo(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

/// The folder's `origin` remote URL; None when it has no `origin` or is not a git repository.
#[tauri::command]
async fn origin_url(cwd: String) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || git::run("git", Path::new(&cwd), &["remote", "get-url", "origin"]).ok().map(|u| u.trim().to_string()))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn commented_pull_requests(cwd: String) -> Result<Vec<u64>, String> {
    tauri::async_runtime::spawn_blocking(move || git::commented_pull_requests(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pull_requests(cwd: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_requests(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

/// The judge's verdicts on open pull requests (queue.rs `judge_prs`), for the 🤖 on those it may merge.
#[tauri::command]
fn pr_verdicts(db: State<'_, Db>) -> Result<Vec<db::Verdict>, String> {
    with_db(&db, db::verdicts)
}

// For the sidebar's sweep of every project: one answer per repository shared for 5 minutes by the Mac and the phone.
#[tauri::command]
async fn swept_pull_requests(cwd: String) -> Result<serde_json::Value, String> {
    let age = std::time::Duration::from_secs(300);
    tauri::async_runtime::spawn_blocking(move || git::pull_requests_within(Path::new(&cwd), age)).await.map_err(|e| e.to_string())?
}

// `number` is a u32, so anything but a whole number is refused before `gh` sees it.
#[tauri::command]
async fn pull_request_diff(app: AppHandle, cwd: String, number: u32) -> Result<serde_json::Value, String> {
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
fn saved_pull_request_diff(db: State<'_, Db>, cwd: String, number: u32) -> Result<Option<serde_json::Value>, String> {
    let data = with_db(&db, |c| db::pr_view(c, &cwd, number.into()))?;
    Ok(data.and_then(|d| serde_json::from_str(&d).ok()))
}

#[tauri::command]
async fn pull_request_image(cwd: String, url: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_request_image(Path::new(&cwd), &url)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn merge_pull_request(app: AppHandle, db: State<'_, Db>, cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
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
fn pr_action(app: &AppHandle, cwd: &str, number: i64, action: &str) {
    let recorded = with_db(&app.state::<Db>(), |c| match db::item_for_pr(c, cwd, number)? {
        Some(id) => db::add_event(c, id, "action", Some(action)),
        None => Ok(()),
    });
    if let Err(e) = recorded {
        eprintln!("queue: pull request #{number}: {e}");
    }
}

/// Records what the user did to the queue item or conversation in tmux pane `pane`, if one runs there.
fn pane_action(app: &AppHandle, pane: &str, action: &str) {
    if let Err(e) = with_db(&app.state::<Db>(), |c| db::pane_action(c, pane, action)) {
        eprintln!("queue: pane {pane}: {e}");
    }
}

/// Every folder of every project, archived ones too, for `git::sweep`. Empty if the database cannot be read.
fn all_folders(db: &Db) -> Vec<String> {
    with_db(db, |c| db::list_projects(c, true)).unwrap_or_default().into_iter().flat_map(|p| p.folders.into_iter().map(|f| f.path)).collect()
}

/// A merge clean-up's `note` with the lines of a sweep of every project's working trees (see `git::sweep`) added.
fn swept(note: &str, folders: &[String]) -> String {
    std::iter::once(note.to_string()).chain(git::sweep(folders)).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

#[tauri::command]
async fn ready_pull_request(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::ready_pull_request(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_and_merge(app: AppHandle, db: State<'_, Db>, cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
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
async fn update_pull_request_branch(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::update_pull_request_branch(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn enable_auto_merge(cwd: String, number: u32, head: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::enable_auto_merge(Path::new(&cwd), number, &head)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn disable_auto_merge(cwd: String, number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || git::disable_auto_merge(Path::new(&cwd), number)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn clean_up_merged(db: State<'_, Db>, cwd: String, number: u32) -> Result<Option<serde_json::Value>, String> {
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

// The `unstable` feature (for the artifact webview) makes every webview a child of tao's view, `TaoView`. A key the
// page leaves unhandled, such as → at the end of a text box, goes up to `TaoView`, whose `keyDown:` runs
// `interpretKeyEvents:`; AppKit then types the key's legacy character (→ is 0x1D) into the focused text box.
// Nothing here uses tao's own key text, so `TaoView` skips that step. Call after the main window exists.
#[cfg(target_os = "macos")]
fn ignore_unhandled_keys() {
    use std::ffi::{c_char, c_void};
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn class_addMethod(class: *mut c_void, sel: *const c_void, imp: *const c_void, types: *const c_char) -> bool;
    }
    extern "C" fn ignore(_this: *mut c_void, _cmd: *const c_void, _events: *mut c_void) {}
    // SAFETY: `ignore` has the `v@:@` signature of `interpretKeyEvents:`; adding it overrides only the one NSResponder
    // inherits, for `TaoView` alone.
    unsafe {
        let class = objc_getClass(c"TaoView".as_ptr());
        if class.is_null() {
            eprintln!("TaoView not found: → at the end of a text box may type a character");
            return;
        }
        class_addMethod(class, sel_registerName(c"interpretKeyEvents:".as_ptr()), ignore as *const c_void, c"v@:@".as_ptr());
    }
}

#[tauri::command]
async fn markdown_files(app: AppHandle, cwd: String) -> Result<Vec<files::Entry>, String> {
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || files::list(Path::new(&cwd), &home)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn read_markdown(app: AppHandle, db: State<'_, Db>, cwd: String, path: String) -> Result<files::File, String> {
    let home = home(&app)?;
    let added = with_db(&db, db::added_files)?;
    tauri::async_runtime::spawn_blocking(move || files::read(Path::new(&cwd), &home, &added, &path)).await.map_err(|e| e.to_string())?
}

fn project_folders(db: &Db, id: &str) -> Result<Vec<String>, String> {
    let projects = with_db(db, |c| db::list_projects(c, true))?;
    let p = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    Ok(p.folders.into_iter().map(|f| f.path).collect())
}

/// `folders` and the working trees of their repositories, which can sit outside them: where the file trees in the
/// left-hand navigation may list and read.
fn with_worktrees(mut folders: Vec<String>) -> Vec<String> {
    let trees: Vec<String> =
        folders.iter().filter_map(|f| git::repo(Path::new(f)).ok()).flat_map(|r| r.worktrees.into_iter().map(|w| w.path)).collect();
    folders.extend(trees);
    folders
}

/// A folder's entries for the Add an important file dialog and the file trees in the left-hand navigation, if it is
/// inside one of the project's folders or their working trees.
#[tauri::command]
async fn browse_files(db: State<'_, Db>, id: String, dir: String) -> Result<Vec<files::DirEntry>, String> {
    let contexts = project_folders(&db, &id)?;
    tauri::async_runtime::spawn_blocking(move || files::browse(Path::new(&dir), &with_worktrees(contexts))).await.map_err(|e| e.to_string())?
}

/// A file picked in a file tree in the left-hand navigation, if it is inside one of the project's folders or their
/// working trees.
#[tauri::command]
async fn read_file(db: State<'_, Db>, id: String, path: String) -> Result<files::File, String> {
    let contexts = project_folders(&db, &id)?;
    tauri::async_runtime::spawn_blocking(move || files::read_inside(Path::new(&path), &with_worktrees(contexts))).await.map_err(|e| e.to_string())?
}

/// False if the file was already added. Only a file inside one of the project's folders can be added.
#[tauri::command]
fn add_important_file(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    if !files::inside(Path::new(&path), &project_folders(&db, &id)?)?.is_file() {
        return Err(format!("{path} is not a file."));
    }
    with_db(&db, |c| db::add_file(c, &id, &path))
}

/// False if the file was not added. Only the database row goes; the file stays on disk.
#[tauri::command]
fn remove_important_file(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    with_db(&db, |c| db::remove_file(c, &id, &path))
}

/// Saves an image added to a message at the Mac; the page sends its bytes as the raw body. The phone's comes
/// through remote.rs `attach`.
#[tauri::command]
async fn save_attachment(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("No image was sent.".into()) };
    let bytes = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || attachments::save(&app, &bytes)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn read_attachment(app: AppHandle, name: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || attachments::read(&app, &name)).await.map_err(|e| e.to_string())?
}

/// Types `text` into a session's own tmux pane (`%<number>`) and presses Enter.
#[tauri::command]
async fn send_to_pane(app: AppHandle, pane: String, text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        send_message(&app, &pane, &text)?;
        pane_action(&app, &pane, "message");
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Presses Escape in a session's own tmux pane, to stop the task it is running.
#[tauri::command]
async fn interrupt_pane(pane: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || tmux::interrupt(&pane)).await.map_err(|e| e.to_string())?
}

/// Every message typed into a session's pane goes through here: the saved images it carries are pasted on their own,
/// so Claude Code attaches them (attachments::split, tmux::send).
fn send_message(app: &AppHandle, pane: &str, text: &str) -> Result<(), String> {
    let (images, text) = attachments::split(app, text)?;
    tmux::send(pane, &images, &text)
}

/// Moves item `id`'s agent without a terminal into a tmux terminal (queue.rs `open_in_terminal`).
#[tauri::command]
async fn open_in_terminal(app: AppHandle, id: i64) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || queue::open_in_terminal(&app, id)).await.map_err(|e| e.to_string())?
}

/// Moves item `id`'s agent from its terminal back to running without one (queue.rs `back_to_json`).
#[tauri::command]
async fn back_to_json(app: AppHandle, id: i64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || queue::back_to_json(&app, id)).await.map_err(|e| e.to_string())?
}

/// Ends the queue worker, conversation or agent in tmux pane `pane` by closing the pane: no message is sent, so it
/// spends no tokens. Any other pane is refused.
#[tauri::command]
async fn end_agent(app: AppHandle, pane: String) -> Result<(), String> {
    let claude = home(&app)?.join(".claude");
    tauri::async_runtime::spawn_blocking(move || {
        // A queue worker's item goes to Stopped, so it does not start again until the user says; a worker kept while
        // its checks run just closes, and the item waits on the checks.
        let db = app.state::<Db>();
        if let Some(item) = with_db(&db, db::all_queue_items)?.into_iter().find(|i| matches!(i.state.as_str(), "working" | "checks") && i.worker_pane.as_deref() == Some(pane.as_str())) {
            with_db(&db, |c| db::add_event(c, item.id, "action", Some("stop")))?;
            with_db(&db, |c| db::stop_work(c, item.id))?;
            // Without its pane recorded, a JSON agent is not started again (queue.rs `restart_agents`).
            with_db(&db, |c| db::close_checks_worker(c, item.id))?;
            queue::record_usage(&app, &item);
            queue::remove_worker_files(&app, item.id);
            queue::nudge();
            return tmux::kill_pane(&pane);
        }
        // A conversation ends with its pane.
        if let Some(item) = with_db(&db, db::all_queue_items)?.into_iter().find(|i| i.state == "talking" && i.worker_pane.as_deref() == Some(pane.as_str())) {
            with_db(&db, |c| db::add_event(c, item.id, "action", Some("end")))?;
            queue::record_usage(&app, &item);
            with_db(&db, |c| db::archive_queue_item(c, item.id, false))?;
            queue::remove_worker_files(&app, item.id);
            return tmux::kill_pane(&pane);
        }
        if !sessions::is_agent_pane(&claude, &pane) {
            return Err("That pane is not an agent's.".into());
        }
        tmux::kill_pane(&pane)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Brings an agent's tmux pane (`%<number>`) to the front of its session and returns the session's name, so the
/// agent's page can show that session's terminal; see `tmux::show_pane`.
#[tauri::command]
async fn show_pane(pane: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || tmux::show_pane(&pane)).await.map_err(|e| e.to_string())?
}

/// Answers the AskUserQuestion showing in an agent's own tmux pane (`%<number>`); see `tmux::answer`.
#[tauri::command]
async fn answer_question(app: AppHandle, pane: String, answers: Vec<tmux::Answer>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if agent::is_json(&pane) {
            with_db(&app.state::<Db>(), |c| agent::answer(c, &pane, &answers))?;
        } else {
            tmux::answer(&pane, &answers)?;
        }
        pane_action(&app, &pane, "answer");
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Whether a session's own tmux pane (`%<number>`) shows a question or permission prompt; only the answer leaves the Mac.
#[tauri::command]
async fn pane_prompting(app: AppHandle, pane: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if agent::is_json(&pane) {
            return with_db(&app.state::<Db>(), |c| agent::pending(c, &pane)).map(|r| !r.is_empty());
        }
        tmux::prompting(&pane)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The Claude Code dialog showing in a queue worker's or conversation's tmux pane (`%<number>`), if any; see `sessions::on_screen`.
#[tauri::command]
async fn pane_dialog(app: AppHandle, pane: String) -> Result<Option<sessions::Asked>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if agent::is_json(&pane) {
            return with_db(&app.state::<Db>(), |c| agent::pending(c, &pane)).ok().and_then(|r| r.first().map(agent::asked));
        }
        sessions::on_screen(Some(&pane))
    })
    .await
    .map_err(|e| e.to_string())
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

/// The project's queue in order (see queue.rs).
#[tauri::command]
async fn list_queue(app: AppHandle, project: String) -> Result<Vec<db::QueueItem>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::list(&app, &project)).await.map_err(|e| e.to_string())?
}

/// The project's archived items and conversations, newest first; discarded ones too with `deleted`.
#[tauri::command]
fn list_archived_queue(db: State<Db>, project: String, deleted: bool) -> Result<Vec<db::Archived>, String> {
    with_db(&db, |c| db::archived_queue_items(c, &project, deleted))
}

/// The project's archived items in figures, narrowed by `filters` (`db::project_metrics`).
#[tauri::command]
fn project_metrics(db: State<Db>, project: String, filters: db::MetricFilters) -> Result<db::Metrics, String> {
    with_db(&db, |c| db::project_metrics(c, &project, &filters))
}

/// The archived items behind one figure of `project_metrics` (`db::metric_items`).
#[tauri::command]
fn metric_items(db: State<Db>, project: String, filters: db::MetricFilters, figure: String) -> Result<Vec<db::Archived>, String> {
    with_db(&db, |c| db::metric_items(c, &project, &filters, &figure))
}

/// The project's archived items' tool calls by tool, narrowed by mode, model and archive dates (`db::tool_counts`).
#[tauri::command]
fn queue_tool_counts(db: State<Db>, project: String, mode: Option<String>, model: Option<String>, from: Option<String>, to: Option<String>) -> Result<Vec<db::ToolCount>, String> {
    with_db(&db, |c| db::tool_counts(c, &project, mode.as_deref(), model.as_deref(), from.as_deref(), to.as_deref()))
}

/// Every project's queue items and conversations; the page takes its workers from them and marks the unseen ones blue.
#[tauri::command]
async fn list_all_queue(app: AppHandle) -> Result<Vec<db::QueueItem>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::list_all(&app)).await.map_err(|e| e.to_string())?
}

/// Starts a conversation in the project, outside the queue, whose first message is `text` with `images` (paths
/// `save_attachment` returned), as the chat persona (`persona` may be None); returns its row, which list_all_queue lists.
#[tauri::command]
async fn start_conversation(app: AppHandle, project: String, text: String, images: Vec<String>, model: Option<String>, persona: Option<String>) -> Result<db::QueueItem, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if text.trim().is_empty() && images.is_empty() {
            return Err("Write what you want to talk about, or add an image.".to_string());
        }
        if !images.iter().all(|i| attachments::is_saved(&app, i)) {
            return Err("An image is no longer on the Mac. Remove it and add it again.".into());
        }
        queue::start_conversation(&app, &project, text.trim(), &images, model.as_deref(), persona.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The project whose queue must empty before this one's starts, and its count of waiting items (see queue::ahead).
#[tauri::command]
async fn queue_ahead(app: AppHandle, project: String) -> Result<Option<(String, usize)>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::ahead(&app, &project)).await.map_err(|e| e.to_string())?
}

/// Whether project `project`'s queue is paused: no new worker starts in it until it is resumed.
#[tauri::command]
fn queue_paused(db: State<Db>, project: String) -> Result<bool, String> {
    Ok(with_db(&db, queue::paused)?.contains(&project))
}

/// Pauses or resumes project `project`'s queue; workers already running carry on either way.
#[tauri::command]
fn set_queue_paused(db: State<Db>, project: String, on: bool) -> Result<(), String> {
    with_db(&db, |c| queue::set_paused(c, &project, on))?;
    queue::nudge();
    Ok(())
}

/// How many queue items may be worked on at a time, and the "Agents at once" setting that bounds it.
#[tauri::command]
fn queue_working_limit(db: State<Db>) -> Result<(usize, usize), String> {
    with_db(&db, |c| {
        let max = queue::agents_at_once(c)?;
        Ok((queue::working_limit(c, max)?, max))
    })
}

/// Caps how many queue items are worked on at a time; lowering it stops new starts, running workers carry on.
#[tauri::command]
fn set_queue_working_limit(db: State<Db>, n: usize) -> Result<(), String> {
    with_db(&db, |c| queue::set_working_limit(c, n, queue::agents_at_once(c)?))?;
    queue::nudge();
    Ok(())
}

/// Starts a triager on an item already marked Triaging under `session`; a triager that cannot start marks it failed.
fn start_triager(app: &AppHandle, id: i64, session: &str) -> Result<(), String> {
    if let Err(e) = queue::start(app, id, session) {
        with_db(&app.state::<Db>(), |c| db::fail_triage(c, id, session, &e))?;
    }
    // A Triaging item holds back the projects below its own.
    queue::nudge();
    Ok(())
}

/// Adds an item at the bottom of the project's queue and starts its triager. `images` are paths `save_attachment`
/// returned; `agent_written` is set by the orchestrator's `add_task`.
#[tauri::command]
async fn add_queue_item(app: AppHandle, project: String, text: String, images: Vec<String>, agent_written: Option<bool>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if text.trim().is_empty() && images.is_empty() {
            return Err("Write what the work is, or add an image.".to_string());
        }
        if !images.iter().all(|i| attachments::is_saved(&app, i)) {
            return Err("An image of this item is no longer on the Mac. Remove it and add it again.".into());
        }
        let session = uuid::Uuid::new_v4().to_string();
        let item = with_db(&app.state::<Db>(), |c| db::add_queue_item(c, &project, text.trim(), &images, &session, agent_written.unwrap_or(false)))?;
        with_db(&app.state::<Db>(), |c| db::add_event(c, item.id, "action", Some("add")))?;
        start_triager(&app, item.id, &session)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Adds an item a conversation proposed: Triaging, with its triager started. Refused unless it is still proposed.
#[tauri::command]
async fn confirm_queue_item(app: AppHandle, id: i64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let session = uuid::Uuid::new_v4().to_string();
        with_db(&app.state::<Db>(), |c| db::confirm_proposed(c, id, &session))?;
        with_db(&app.state::<Db>(), |c| db::add_event(c, id, "action", Some("accept")))?;
        start_triager(&app, id, &session)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `harness queue add <file>`, run by a conversation: proposes the file's text as an item of the conversation's
/// project, found from `caller_pane`, and prints its number. Writes to the database without the app.
fn queue_add(args: &[String]) -> Result<i64, String> {
    let (conn, text) = queue_cli(args, "add")?;
    let (project, ..) = conversation(&conn)?;
    let id = db::add_proposed_queue_item(&conn, &project, &text)?;
    spawned_by_pane(&conn, id, "proposed")?;
    Ok(id)
}

/// Marks item `id` as spawned by the conversation or worker in this tmux pane (`caller_pane`), as `kind`.
fn spawned_by_pane(conn: &Connection, id: i64, kind: &str) -> Result<(), String> {
    let pane = caller_pane().unwrap_or_default();
    db::pane_item(conn, &pane)?.map_or(Ok(()), |parent| db::set_spawn(conn, id, parent, kind))
}

/// `harness queue cleanup <file>`, run by a conversation or a queue worker on Fable: adds the file's text to the
/// caller's project as a chore, without the user, marked as added by that caller, found from `caller_pane`. The app's
/// queue loop starts its triager.
fn queue_cleanup(args: &[String]) -> Result<i64, String> {
    let (conn, text) = queue_cli(args, "cleanup")?;
    let pane = caller_pane().ok_or("Not run by Harness: only a Harness conversation or queue worker can add a cleanup item.")?;
    let (project, model, first_line) = db::cleanup_caller(&conn, &pane)?
        .ok_or("This pane is not a Harness conversation or a queue worker at work: only those can add a cleanup item.")?;
    cleanup_allowed(model.as_deref())?;
    let id = db::add_cleanup_item(&conn, &project, &text, &first_line)?;
    spawned_by_pane(&conn, id, "cleanup")?;
    Ok(id)
}

/// Only a conversation or a queue worker Harness started on Fable may queue without the user; the model is the one Harness recorded at
/// its start, never one the caller names.
fn cleanup_allowed(model: Option<&str>) -> Result<(), String> {
    if model == Some("fable") {
        return Ok(());
    }
    Err("Only a conversation or queue worker running on Fable may add a cleanup item without the user. Propose it instead with \
`harness queue add <file>`: it waits in the queue until the user adds or discards it."
        .into())
}

/// The database and the trimmed text of `<file>`, for `harness queue <verb> <file>`.
fn queue_cli(args: &[String], verb: &str) -> Result<(Connection, String), String> {
    let [file] = args else { return Err(format!("Usage: harness queue {verb} <file>")) };
    let text = std::fs::read_to_string(file).map_err(|e| format!("Could not read {file}: {e}"))?;
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("{file} is empty: write the item's text in it."));
    }
    if text.chars().count() > tools::MAX_TEXT {
        return Err(format!("{file} is longer than {} characters.", tools::MAX_TEXT));
    }
    Ok((app_db()?, text.to_string()))
}

/// `harness item tick <number> "<box text>"`: ticks the one matching box in queue item `<number>`'s brief file
/// (queue.rs `tick`), changing nothing else in it. Works on the file, without the app.
fn item_tick(args: &[String]) -> Result<(), String> {
    let [number, text] = args else { return Err("Usage: harness item tick <number> \"<box text>\"".into()) };
    let number: i64 = number.trim_start_matches('#').parse().map_err(|_| format!("{number} is not a queue item number."))?;
    let home = std::env::var("HOME").map_err(|_| "HOME is not set.".to_string())?;
    // queue.rs `brief_path`, under `data_dir` on macOS.
    let path = Path::new(&home).join(format!("Library/Application Support/{}/queue-briefs/{number}.md", identifier()));
    let brief = std::fs::read_to_string(&path).map_err(|e| format!("Could not read the brief of item {number} at {}: {e}", path.display()))?;
    let ticked = queue::tick(&brief, text)?;
    std::fs::write(&path, ticked).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

/// The app's database, opened from outside the app.
fn app_db() -> Result<Connection, String> {
    let home = std::env::var("HOME").map_err(|_| "HOME is not set.".to_string())?;
    // `data_dir` on macOS.
    let path = Path::new(&home).join(format!("Library/Application Support/{}/harness.db", identifier()));
    db::open_existing(&path).map_err(|e| format!("Could not open {}: {e}", path.display()))
}

/// `harness worktree <branch>`, run by a conversation or its agents in a repository's folder: takes a slot of that
/// repository's pool (queue.rs `take_slot_for`) with `<branch>` checked out, made from the default branch if it does
/// not exist, records it on the conversation found from `caller_pane`, and returns its path.
// shortcut: a conversation holds one slot; a second `harness worktree` moves its hold to the new one, so the first can
// be taken while its agent still works there. Store several per item if conversations run parallel agents.
fn worktree_cli(args: &[String]) -> Result<String, String> {
    let [branch] = args else { return Err("Usage: harness worktree <branch>".into()) };
    let pane = caller_pane().ok_or("Not run by Harness: only a Harness conversation can take a working tree.")?;
    let conn = app_db()?;
    let item = db::pane_item(&conn, &pane)?.map(|id| db::queue_item(&conn, id)).transpose()?;
    let item = item.ok_or("This pane is not a Harness conversation: only a conversation can take a working tree.")?;
    if item.state != "talking" {
        return Err(format!("Harness gave this queue worker its working tree already: {}", item.worktree.unwrap_or_default()));
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    // The main checkout, also when run inside a linked working tree, so the pool is the repository's.
    let folder = git::main_checkout(&cwd).ok_or_else(|| format!("{} is not in a git repository.", cwd.display()))?;
    let home = std::env::var("HOME").map_err(|_| "HOME is not set.".to_string())?;
    queue::take_slot_for(Path::new(&home), &folder, item.id, git::Checkout::Branch(branch), &|| db::all_queue_items(&conn), &|slot| db::set_worktree(&conn, item.id, Some(slot)))
}

/// The tmux pane, or the `json:` handle of the agent without a terminal (agent.rs `start`), this command runs in.
fn caller_pane() -> Option<String> {
    std::env::var("HARNESS_PANE").or_else(|_| std::env::var("TMUX_PANE")).ok().filter(|p| !p.is_empty())
}

/// The conversation in this tmux pane (`caller_pane`): its project, model and first line.
fn conversation(conn: &Connection) -> Result<(String, Option<String>, String), String> {
    let pane = caller_pane().ok_or("Not run by Harness: only a Harness conversation can add a queue item.")?;
    db::talking_conversation(conn, &pane)?.ok_or_else(|| "This pane is not a Harness conversation: only a conversation can add a queue item.".into())
}

/// Runs the triager again on an item whose triager failed.
#[tauri::command]
async fn retry_queue_item(app: AppHandle, id: i64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let session = uuid::Uuid::new_v4().to_string();
        with_db(&app.state::<Db>(), |c| db::start_triage(c, id, &session, None))?;
        with_db(&app.state::<Db>(), |c| db::add_event(c, id, "action", Some("restart")))?;
        start_triager(&app, id, &session)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Starts the worker again on an item whose worker failed or was ended, without a new brief.
#[tauri::command]
fn retry_work(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::retry_work(c, id))?;
    with_db(&db, |c| db::add_event(c, id, "action", Some("restart")))?;
    queue::nudge();
    Ok(())
}

/// Gives the triager the user's note and the current brief; the new brief puts the item at the bottom of the queue.
#[tauri::command]
async fn revise_queue_item(app: AppHandle, id: i64, note: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if note.trim().is_empty() {
            return Err("Write what to change.".to_string());
        }
        let session = uuid::Uuid::new_v4().to_string();
        with_db(&app.state::<Db>(), |c| db::start_triage(c, id, &session, Some(note.trim())))?;
        with_db(&app.state::<Db>(), |c| db::add_event(c, id, "action", Some("message")))?;
        start_triager(&app, id, &session)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Puts a queued item on hold while the user writes what to change.
#[tauri::command]
fn hold_queue_item(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::set_queue_state(c, id, "hold"))
}

/// Moves a queued or held item to the bottom of another project's queue, on hold.
#[tauri::command]
fn move_queue_item_to_project(db: State<Db>, id: i64, project: String) -> Result<(), String> {
    with_db(&db, |c| db::move_queue_item_to_project(c, id, &project))?;
    // The old project's queue may now be free to start its next item.
    queue::nudge();
    Ok(())
}

/// Returns an item on hold to the queue, in the same place.
#[tauri::command]
fn unhold_queue_item(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::set_queue_state(c, id, "queued"))?;
    queue::nudge();
    Ok(())
}

/// "Do it now": starts a queued or held item's worker at once, past its project's pause, the agent limit and the
/// project order (queue::force_start).
#[tauri::command]
async fn start_queue_item_now(app: AppHandle, id: i64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        // A held item goes back to the queue first: `db::start_work` takes only queued items.
        with_db(&app.state::<Db>(), |c| db::set_queue_state(c, id, "queued"))?;
        queue::force_start(&app, id)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Marks an item to start overnight (queue.rs `to_start`), or clears the mark.
#[tauri::command]
fn set_queue_item_overnight(db: State<Db>, id: i64, on: bool) -> Result<(), String> {
    with_db(&db, |c| db::set_queue_overnight(c, id, on))?;
    queue::nudge();
    Ok(())
}

/// Adds an item at the front of a project's queue for pull request `number` in folder `cwd`: `kind` `checks` fixes its
/// failed checks, `conflict` resolves its conflicts, `change` makes the change `note` asks for (queue.rs `add_finishing`).
/// Returns `added`, `started` or `skipped`.
#[tauri::command]
async fn add_finishing_item(app: AppHandle, cwd: String, kind: String, number: i64, title: String, branch: String, note: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let done = queue::add_finishing(&app, &cwd, &kind, number, &title, &branch, &note)?;
        // A requested change, a checks fix or a conflict fix touches the item that opened the pull request.
        pr_action(&app, &cwd, number, if kind == "change" { "request change" } else { &kind });
        Ok(done.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Discards an item: archives it as deleted, closing its worker if it has one. The name stays for older phone clients.
#[tauri::command]
fn delete_queue_item(app: AppHandle, db: State<Db>, id: i64) -> Result<(), String> {
    let pane = with_db(&db, |c| db::queue_item(c, id))?.worker_pane;
    with_db(&db, |c| db::add_event(c, id, "action", Some("discard")))?;
    with_db(&db, |c| db::archive_queue_item(c, id, true))?;
    if let Some(p) = pane {
        let _ = tmux::kill_pane(&p);
    }
    queue::remove_worker_files(&app, id);
    queue::remove_brief(&app, id);
    Ok(())
}

/// The brief's files and approach, in markdown.
#[tauri::command]
fn queue_brief(app: AppHandle, id: i64) -> String {
    queue::brief(&app, id)
}

/// One of an item's images, as a `data:` URL.
#[tauri::command]
fn queue_image(app: AppHandle, path: String) -> Result<String, String> {
    if !attachments::is_saved(&app, &path) {
        return Err("This image is no longer on the Mac.".into());
    }
    git::data_url(&std::fs::read(&path).map_err(|e| e.to_string())?)
}

/// Moves an item before `before`, or to the bottom when None.
#[tauri::command]
fn move_queue_item(db: State<Db>, id: i64, before: Option<i64>) -> Result<(), String> {
    with_db(&db, |c| db::move_queue_item(c, id, before))?;
    queue::nudge();
    Ok(())
}

/// Keeps a queue item from starting while the user has it selected (`on`), or lets it go (see queue::hold).
#[tauri::command]
fn select_queue_item(id: i64, on: bool) {
    queue::hold(id, on);
}

/// Ends a queue item's hold and its wait after its brief, so it starts as soon as a place is free (queue::start_now).
#[tauri::command]
fn start_queue_item(app: AppHandle, id: i64) -> Result<(), String> {
    queue::start_now(&app, id)
}

/// Changes an item's `model` (one of tmux::MODELS), `size` (one of queue::SIZES) or `persona` (a persona's name, or empty for none).
#[tauri::command]
fn set_queue_item(db: State<Db>, id: i64, field: String, value: String) -> Result<(), String> {
    with_db(&db, |c| {
        let known = match field.as_str() {
            "model" => tmux::MODELS.contains(&value.as_str()),
            "size" => queue::SIZES.contains(&value.as_str()),
            _ => value.is_empty() || personas::load(c)?.personas.iter().any(|p| p.name == value),
        };
        if !known {
            return Err(format!("There is no {field} named {value}."));
        }
        db::set_queue_choice(c, id, &field, &value)?;
        // A worker running without a terminal changes model now; one in a terminal keeps it until its next start.
        if field == "model" && !value.is_empty() {
            if let Some(pane) = db::queue_item(c, id)?.worker_pane.filter(|p| agent::is_json(p) && agent::alive(p)) {
                let _ = agent::set_model(&pane, &value);
            }
        }
        Ok(())
    })
}

const USAGE: &str = "\
Usage: harness [command]

With no command, opens the Harness app. Commands:
  secret request <name> \"<why it is needed>\"   Ask the user for a secret; prints the path of a file that holds it.
  secret done <path>                           Delete that file.
  queue add <file>                             Propose the file's text as a queue item of this conversation's project.
  queue cleanup <file>                         Add the file's text to this project's queue as a chore.
  item tick <number> \"<box text>\"             Tick the one box in queue item <number>'s brief whose text matches.
  worktree <branch>                            Take a working tree of this repository with the branch checked out; prints its path.
  -h, --help                                   Show this text.
";

#[derive(Debug, PartialEq)]
enum Launch {
    Open,
    Help,
    Unknown,
}

/// What to do with arguments no command took: open the window only for none, or for those macOS adds (`-psn_…`).
/// Tauri's "Restart to update" passes on the arguments this process had, which already got here.
fn launch(args: &[String]) -> Launch {
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => Launch::Help,
        _ if args.iter().all(|a| a.starts_with("-psn_")) => Launch::Open,
        _ => Launch::Unknown,
    }
}

fn main() {
    // Claude Code runs this binary as a session's status line and hook (see usage.rs): no window then.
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
    // A conversation proposing a queue item (queue.rs `conversation_rules`): no window then.
    if args.get(1).is_some_and(|a| a == "queue") && args.get(2).is_some_and(|a| a == "add" || a == "cleanup") {
        match if args[2] == "add" { queue_add(&args[3..]) } else { queue_cleanup(&args[3..]) } {
            Ok(id) => println!("{id}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    // A queue worker ticking a box of its item's brief (queue.rs `worker_tick_rules`): no window then.
    if args.get(1).is_some_and(|a| a == "item") && args.get(2).is_some_and(|a| a == "tick") {
        if let Err(e) = item_tick(&args[3..]) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    // A conversation taking a working tree (queue.rs `conversation_rules`): no window then.
    if args.get(1).is_some_and(|a| a == "worktree") {
        match worktree_cli(&args[2..]) {
            Ok(path) => println!("{path}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    match launch(&args[1..]) {
        Launch::Open => {}
        Launch::Help => return print!("{USAGE}"),
        Launch::Unknown => {
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
    // First, while this is the only thread: it sets PATH, which other threads may be reading.
    shell_path::fix();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            ignore_unhandled_keys();
            let dir = data_dir(app.handle())?;
            std::fs::create_dir_all(&dir)?;
            agent::init(&dir);
            agent::watch();
            let conn = db::open(dir.join("harness.db"))?;
            db::forget_orchestrator_rules(&conn)?;
            // Best effort: a folder that cannot be made must not stop the app from starting.
            if let (Ok(home), Ok(projects)) = (home(app.handle()), db::list_projects(&conn, true)) {
                for p in projects {
                    let _ = workspace::ensure(&home, &p.id);
                }
            }
            let _ = setup::install_skill();
            // Best effort: without it a session given a new working tree stops on Claude Code's folder trust dialog.
            if let Err(e) = home(app.handle()).and_then(|h| tmux::trust_worktrees(&h)) {
                eprintln!("Could not mark the working trees folder as trusted: {e}");
            }
            // Best effort, like the skill: workers then start with the personas last written.
            if let (Ok(dir), Ok(s)) = (data_dir(app.handle()), personas::sync(&conn)) {
                let _ = std::fs::write(dir.join(AGENTS_FILE), personas::agents_json(&s.personas));
            }
            // A triager does not outlive the app (see queue.rs).
            let _ = db::fail_all_triage(&conn);
            app.manage::<Db>(Mutex::new(conn));
            let handle = app.handle().clone();
            std::thread::spawn(move || queue::retry_failed(&handle));
            // Working trees left from merges while the app was closed; on a thread, as it fetches and asks GitHub.
            // shortcut: its lines go to stderr only, as no notice exists before a window shows; after a merge they join the merge note.
            let folders = all_folders(&app.state::<Db>());
            let items = with_db(&app.state::<Db>(), db::all_queue_items).unwrap_or_default();
            let home_dir = home(app.handle());
            std::thread::spawn(move || {
                if let Ok(h) = home_dir {
                    queue::rename_old_slots(&h, &folders, &items);
                }
                git::sweep(&folders).iter().for_each(|l| eprintln!("{l}"));
            });
            app.manage(Terminals::default());
            app.manage(sessions::ArtifactScans::default());
            app.manage(usage::TokenScans::default());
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
            queue::watch(app.handle().clone());
            queue::judge_prs(app.handle().clone());
            watch_usage(app.handle().clone());
            notify::watch(app.handle().clone());
            secrets::start(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_projects,
            create_project,
            rename_project,
            reorder_projects,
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
            start_assistant,
            start_cloud,
            end_cloud,
            teleport_repo,
            repo_folder,
            checkout_folder,
            folder_repos,
            get_settings,
            save_settings,
            get_project_settings,
            save_project_settings,
            get_project_state,
            save_project_state,
            list_claude_accounts,
            list_paused_claude_accounts,
            set_claude_account_paused,
            add_claude_account,
            remove_claude_account,
            set_project_account,
            set_project_automatic,
            set_automatic,
            set_project_production,
            get_collapsed_groups,
            save_collapsed_groups,
            get_seen,
            save_seen,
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
            account_usage,
            release_history,
            restart_to_update,
            restart_app,
            tmux_sessions,
            list_remote_sessions,
            transcript_log,
            raw_prompt,
            assistant_state,
            session_artifacts,
            git_repo,
            origin_url,
            pull_requests,
            pr_verdicts,
            swept_pull_requests,
            commented_pull_requests,
            pull_request_diff,
            saved_pull_request_diff,
            pull_request_tokens,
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
            enable_auto_merge,
            disable_auto_merge,
            clean_up_merged,
            approve_pull_request,
            add_reviewer_and_approve,
            markdown_files,
            read_markdown,
            browse_files,
            read_file,
            add_important_file,
            remove_important_file,
            send_to_pane,
            interrupt_pane,
            save_attachment,
            read_attachment,
            pane_prompting,
            pane_dialog,
            answer_question,
            end_agent,
            open_in_terminal,
            back_to_json,
            show_pane,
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
            cancel_secret,
            list_queue,
            list_all_queue,
            start_conversation,
            queue_ahead,
            queue_paused,
            set_queue_paused,
            queue_working_limit,
            set_queue_working_limit,
            add_queue_item,
            confirm_queue_item,
            retry_queue_item,
            retry_work,
            revise_queue_item,
            hold_queue_item,
            move_queue_item_to_project,
            unhold_queue_item,
            start_queue_item_now,
            set_queue_item_overnight,
            delete_queue_item,
            list_archived_queue,
            queue_tool_counts,
            project_metrics,
            metric_items,
            add_finishing_item,
            queue_brief,
            queue_image,
            move_queue_item,
            select_queue_item,
            start_queue_item,
            set_queue_item
        ])
        .build(tauri::generate_context!())
        .expect("error while running Harness")
        .run(|app, event| {
            // Detach every tmux client; the tmux sessions themselves keep running. Also on Restart to update and Restart.
            if let RunEvent::Exit = event {
                update::hold();
                app.state::<Terminals>().close_all();
                remote::stop(app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_launcher_arguments_open_the_window() {
        let launch = |a: &[&str]| launch(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(launch(&[]), Launch::Open);
        assert_eq!(launch(&["-psn_0_123"]), Launch::Open);
        assert_eq!(launch(&["--help"]), Launch::Help);
        assert_eq!(launch(&["-h"]), Launch::Help);
        for a in [&["queue"][..], &["queue", "list"], &["bogus"], &["statusline"]] {
            assert_eq!(launch(a), Launch::Unknown);
        }
    }

    #[test]
    fn collapsed_groups_have_no_count_limit() {
        // The panel stores `<project id>/` plus `<project id>/<group>` for each of its 8 groups, and "/".
        let groups = ["", "Workers", "Pull requests", "Agents", "Contexts", "Important files", "Artifacts", "Branches", "Working trees"];
        let mut all = vec!["/".to_string()];
        for p in 0..200 {
            let id = format!("{p:08}-0000-0000-0000-000000000000");
            all.extend(groups.iter().map(|g| format!("{id}/{g}")));
        }
        assert_eq!(check_collapsed_groups(&all), Ok(()));
        assert!(all.len() > 1000);
        assert!(check_collapsed_groups(&["".to_string()]).is_err());
        assert!(check_collapsed_groups(&["x".repeat(101)]).is_err());
    }

    #[test]
    fn seen_rejects_empty_keys_and_unknown_ranks() {
        let one = |k: &str, r: u8| std::collections::BTreeMap::from([(k.to_string(), r)]);
        assert_eq!(check_seen(&one("q\n1", 2)), Ok(()));
        assert!(check_seen(&one("", 1)).is_err());
        assert!(check_seen(&one("q\n1", 3)).is_err());
    }

    #[test]
    fn only_a_fable_caller_adds_cleanup_items() {
        assert!(cleanup_allowed(Some("fable")).is_ok());
        for model in [Some("opus"), Some("sonnet"), Some("haiku"), None] {
            assert!(cleanup_allowed(model).unwrap_err().contains("harness queue add"));
        }
    }
}
