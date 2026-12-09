#[cfg(windows)]
compile_error!("Harness does not support Windows.");

mod accounts;
mod attachments;
mod db;
mod files;
mod git;
mod notify;
mod personas;
mod push;
mod queue;
mod remote;
mod secrets;
mod sessions;
mod setup;
mod shell_path;
mod terminal;
mod teammate;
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
/// `looking`: the project id and the place (`orchestrator` or a research agent's name) the page is showing, whose
/// replies are seen as they arrive.
#[tauri::command]
async fn list_projects(app: AppHandle, include_archived: bool, looking: Option<(String, String)>) -> Result<Vec<Project>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, include_archived))?;
        let home = home(&app)?;
        let running: Vec<Option<String>> =
            projects.iter().map(|p| (!p.archived).then(|| running_orchestrator(&projects, p)).flatten()).collect();
        let reconnect: Vec<bool> =
            projects.iter().zip(&running).map(|(p, r)| !p.archived && r.is_none() && earlier_orchestrator(&home, p).is_some()).collect();
        let records = sessions::list(&home.join(".claude"));
        let counts: Vec<Vec<String>> = with_db(&app.state::<Db>(), |c| {
            Ok(projects
                .iter()
                .zip(&running)
                .map(|(p, r)| r.as_ref().and_then(|t| orchestrator_record(&records, p, t)).map_or(Vec::new(), |s| unread(c, &p.id, s, looking.as_ref().filter(|l| l.0 == p.id).map(|l| l.1.as_str()))))
                .collect())
        })?;
        projects.iter_mut().zip(reconnect.into_iter().zip(counts)).for_each(|(p, (r, u))| (p.reconnect, p.unread, p.unread_places) = (r, u.len(), u));
        let shares = usage::SHARES.lock().map_err(|e| e.to_string())?;
        for p in &mut projects {
            p.usage = shares.iter().find(|s| s.0 == p.id && s.1.iter().any(|&u| u > 0.0)).map(|s| s.1);
        }
        Ok(projects)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The places (`orchestrator` or a research agent's name) that hold a reply newer than the `seen:<project>:…` time saved for it: the Orchestrator `s` and each
/// of its live research agents are listed once, however many such replies they hold. An Orchestrator with no saved time starts from its newest reply, so
/// replies from before this count existed are not counted. The place `looking` is on screen: its replies are seen.
/// A place still working is not counted: a turn can end while a background job runs, which wakes it again.
fn unread(c: &Connection, project: &str, s: &sessions::Session, looking: Option<&str>) -> Vec<String> {
    let after = |place: &str, times: &[String], start: bool, working: bool| {
        let key = format!("seen:{project}:{place}");
        if looking == Some(place) {
            let _ = times.first().map(|t| see(c, &key, t));
            return false;
        }
        if working {
            return false;
        }
        let Some(seen) = db::get_setting(c, &key).ok().flatten() else {
            // "0" sorts before any timestamp, so every later reply counts.
            let _ = db::set_setting(c, &key, times.first().filter(|_| start).map_or("0", |t| t));
            return !start && !times.is_empty();
        };
        // Claude Code writes every timestamp in one ISO 8601 UTC form, so text order is time order.
        times.first().is_some_and(|t| *t > seen)
    };
    let orchestrator = after("orchestrator", &s.replies.times, true, s.working).then_some("orchestrator");
    let research = s.research_replies().filter(|(name, times, working)| after(name, times, false, *working)).map(|r| r.0);
    orchestrator.into_iter().chain(research).map(String::from).collect()
}

/// Saves `time` as `key`'s seen time unless a later one is saved.
fn see(c: &Connection, key: &str, time: &str) -> Result<(), String> {
    if db::get_setting(c, key)?.is_some_and(|seen| *seen >= *time) {
        return Ok(());
    }
    db::set_setting(c, key, time)
}

/// The page shows project `id`'s Orchestrator terminal: if its newest reply is on the pane's screen, it is seen.
/// Off the main thread, as it asks tmux.
#[tauri::command]
async fn orchestrator_on_screen(app: AppHandle, id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, true))?;
        let project = projects.iter().find(|p| p.id == id).ok_or("No such project.")?;
        let Some(session) = running_orchestrator(&projects, project) else { return Ok(()) };
        let records = sessions::list(&home(&app)?.join(".claude"));
        let Some(s) = orchestrator_record(&records, project, &session) else { return Ok(()) };
        let (Some(pane), Some(time), Some(last)) = (&s.tmux_pane, s.replies.times.first(), &s.replies.last_lines) else {
            return Ok(());
        };
        if sessions::shows(&tmux::screen_lines(pane)?.join("\n"), last) {
            with_db(&app.state::<Db>(), |c| see(c, &format!("seen:{id}:orchestrator"), time))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Project `id`'s research agent `name` has been read, scrolled to the bottom, up to `time`.
#[tauri::command]
fn research_seen(db: State<Db>, id: String, name: String, time: String) -> Result<(), String> {
    with_db(&db, |c| see(c, &format!("seen:{id}:{name}"), &time))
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

/// The personas as JSON for Claude Code's `--agents`, in the app's data folder; written at app start and on each
/// Settings save, and read by each Orchestrator start.
const AGENTS_FILE: &str = "agents.json";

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
    /// How many queue workers run at the same time (queue.rs).
    agents_at_once: usize,
    /// The `--permission-mode` workers and conversations start with (one of PERMISSION_MODES), or empty for none.
    permission_mode: String,
    /// The app-wide Automatic switch (`db::AUTOMATIC`), saved by `set_automatic`, not `save_settings`.
    automatic: bool,
    default_rules: &'static str,
    production_rules: &'static str,
    personas: personas::Store,
    default_personas: Vec<personas::Persona>,
    default_persona_guide: &'static str,
}

/// The setting key of Settings' permission mode, and the modes `claude --permission-mode` accepts.
const PERMISSION_MODE: &str = "permission_mode";
const PERMISSION_MODES: &[&str] = &["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"];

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
        agents_at_once: queue::agents_at_once(c)?,
        // Never saved: empty, as the Orchestrator started with no --permission-mode.
        permission_mode: db::get_setting(c, PERMISSION_MODE)?.unwrap_or_default(),
        // Never saved: on.
        automatic: db::get_setting(c, db::AUTOMATIC)?.as_deref() != Some("false"),
        default_rules: tmux::DEFAULT_RULES,
        production_rules: tmux::PRODUCTION_RULES,
        personas: personas::load(c)?,
        default_personas: personas::defaults(),
        default_persona_guide: personas::DEFAULT_GUIDE,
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
    agents_at_once: usize,
    permission_mode: String,
    personas: Vec<personas::Persona>,
    persona_guide: String,
    // The newer defaults the user has not yet chosen for, by persona name, and whether the guide's is one.
    newer_pending: Vec<String>,
    newer_guide_pending: bool,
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
    std::fs::write(data_dir(&app)?.join(AGENTS_FILE), personas::agents_json(&personas)).map_err(|e| format!("Could not save the personas file: {e}"))?;
    tmux::write_rules(&data_dir(&app)?, "rules.md", &rules)?;
    with_db(&db, |c| {
        personas::save(c, personas, persona_guide.trim(), &newer_pending, newer_guide_pending)?;
        db::set_setting(c, "rules", &rules)?;
        db::set_setting(c, "model", &model)?;
        db::set_setting(c, "relevant_prs_only", &relevant_prs_only.to_string())?;
        db::set_setting(c, "folders_location", &folders_location)?;
        db::set_setting(c, notify::MAC, &notify_mac.to_string())?;
        db::set_setting(c, queue::AGENTS_AT_ONCE, &agents_at_once.to_string())?;
        db::set_setting(c, PERMISSION_MODE, &permission_mode)
    })?;
    queue::nudge();
    update_rules_when_idle(app, None);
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

/// One Claude account's limits for the sidebar footer: (percent used, reset time) for the five-hour window, then the
/// weekly one; None for a window not reported yet or already reset.
#[derive(serde::Serialize)]
struct AccountUsage {
    account: String,
    windows: [Option<(f64, u64)>; 2],
}

/// Every account in Automatic's order, the main login first, with its last reported usage.
#[tauri::command]
fn account_usage(app: AppHandle, db: State<Db>) -> Result<Vec<AccountUsage>, String> {
    let usage = usage_dir(&app)?;
    let now = usage::now();
    Ok(with_db(&db, accounts::order)?
        .into_iter()
        .map(|account| {
            let w = usage::windows(&usage, &account);
            let pick = |name: &str| w.iter().find(|x| x.2 == name && x.1 > now).map(|x| (x.0, x.1));
            AccountUsage { windows: [pick("five-hour"), pick("weekly")], account }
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

/// Empty instructions are saved as "", which means none.
#[tauri::command]
fn save_project_settings(app: AppHandle, db: State<Db>, id: String, instructions: String) -> Result<(), String> {
    // The id names the project's rules file, so only a real id may be saved.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    with_db(&db, |c| db::set_setting(c, &instructions_key(&id), instructions.trim()))?;
    update_rules_when_idle(app, Some(id));
    Ok(())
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
    let rules_file = data_dir(app)?.join(rules_file(&project.id));
    let agents_file = data_dir(app)?.join(AGENTS_FILE);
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
            agents_file: agents_file.exists().then_some(agents_file.as_path()),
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

/// Every 20 seconds, and within 2 seconds of any session refusing a turn at a usage limit, for each project on
/// Automatic whose Orchestrator runs: moves it to the first account in the order with usage left, at once when its own
/// account is at a limit, else (moving back to an earlier one) only while it is neither working nor waiting on an
/// answer. When every account is at a limit it is left alone.
fn watch_accounts(app: AppHandle) {
    std::thread::spawn(move || {
        let usage = usage_dir(&app).ok();
        let mut seen = None;
        let mut checked = std::time::Instant::now() - std::time::Duration::from_secs(20);
        loop {
            let hit = usage.as_deref().and_then(last_hit);
            if hit != seen || checked.elapsed().as_secs() >= 20 {
                seen = hit;
                checked = std::time::Instant::now();
                let _ = check_accounts(&app);
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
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
        let records = records.get_or_insert_with(|| home(app).map(|h| sessions::list(&h.join(".claude"))).unwrap_or_default());
        let record = orchestrator_record(&records[..], p, &session);
        if !limited && record.map_or(true, |s| s.working || s.asking) {
            continue;
        }
        let Ok(token) = accounts::token_for(want) else { continue };
        // Its sub-agents run inside it and restart with it; its teammates share the used-up account, so they move too.
        // Moving back to an earlier account leaves them on the one that still has usage.
        let teammates: Vec<(String, String)> =
            record.filter(|_| limited).map(|r| r.teammate_panes().map(|(p, t)| (p.into(), t.into())).collect()).unwrap_or_default();
        if restart_orchestrator(app, p, &session, record, want, token.as_deref(), limited.then_some(SWITCHED_PROMPT)).is_ok() {
            for (pane, transcript) in &teammates {
                let _ = tmux::restart_teammate(&session, pane, transcript, SWITCHED_PROMPT);
            }
        }
    }
    Ok(())
}

/// When any session's `harness limit-hit` hook last wrote (see usage.rs), as the newest `.hit` file's change time.
fn last_hit(usage: &Path) -> Option<std::time::SystemTime> {
    std::fs::read_dir(usage)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "hit"))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()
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

/// Writes the project's rules file as an Orchestrator starts with it (see `project_rules`). None when there are no rules.
fn write_project_rules(app: &AppHandle, project: &Project, started_in: Option<&str>) -> Result<Option<PathBuf>, String> {
    let rules = project_rules(app, project, started_in)?;
    tmux::write_rules(&data_dir(app)?, &rules_file(&project.id), &rules)
}

/// Each project gets its own file, so two projects starting at once never share one. It holds the rules the running
/// Orchestrator has: every start writes it, and `update_rules` when it tells a running one of new rules.
fn rules_file(id: &str) -> String {
    format!("rules-{id}.md")
}

/// The project's rules as an Orchestrator gets them: the rules from Settings, the project's instructions, the
/// Production rules when it is set to production quality, then its folders and `started_in`, the folder it runs in when
/// that is not the first, then the secrets and personas rules.
fn project_rules(app: &AppHandle, project: &Project, started_in: Option<&str>) -> Result<String, String> {
    let settings = with_db(&app.state::<Db>(), read_settings)?;
    let mut rules = settings.rules.trim_end().to_string();
    let shared = worker_rules(app, project)?;
    if !shared.is_empty() {
        rules = format!("{rules}\n\n{shared}");
    }
    let paths: Vec<String> = project.folders.iter().map(|f| f.path.clone()).collect();
    // Listed per start, which is why every project has its own rules file.
    rules = format!("{rules}\n\n{}", tmux::folders_rules(&paths, started_in));
    rules = format!("{rules}\n\n{}", tmux::secrets_rules());
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let start = format!("{} teammate {}", tmux::shell_quote(&exe.to_string_lossy()), tmux::shell_quote(&data_dir(app)?.to_string_lossy()));
    let team = personas::rules(&settings.personas.personas, &settings.personas.guide, &start);
    if !team.is_empty() {
        rules = format!("{rules}\n\n{team}");
    }
    Ok(format!("{}\n", rules.trim_start()))
}

/// The rules an Orchestrator and a queue worker share: the project's instructions, and the Production rules when it
/// is set to production quality. A worker gets the rules from Settings first, then these, then the secrets rules and
/// queue::WORKER_RULES; not the folders rules, since it works only in its own working tree.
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

/// Restarts each running Orchestrator (of project `only`, else of every project) whose rules changed since it started
/// (see `tmux::rules_update`), resuming its conversation with the new rules. True while one waits to be idle. One that
/// is not running or not named as an Orchestrator is skipped.
fn update_rules(app: &AppHandle, only: Option<&str>) -> bool {
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    let (Ok(projects), Ok(home), Ok(data)) = (with_db(&app.state::<Db>(), |c| db::list_projects(c, true)), home(app), data_dir(app)) else { return false };
    let records = sessions::list(&home.join(".claude"));
    let mut waiting = false;
    for project in projects.iter().filter(|p| only.is_none_or(|id| p.id == id)) {
        let Some(session) = running_orchestrator(&projects, project) else { continue };
        // Only a session started or made the Orchestrator was given the rules; a linked one shown as it was not.
        let named = |s: &&sessions::Session| s.tmux_session.as_deref() == Some(session.as_str()) && s.name.as_deref().is_some_and(|n| n.ends_with("-orchestrator"));
        let Some(record) = records.iter().find(named) else { continue };
        let Some(pane) = record.tmux_pane.as_deref() else { continue };
        // As the start passed it: none for one in the project's own folder when it has no folders.
        let own = project.folders.is_empty() && Path::new(&record.cwd) == workspace::root(&home).join(&project.id);
        let Ok(now) = project_rules(app, project, Some(record.cwd.as_str()).filter(|_| !own)) else { continue };
        let file = rules_file(&project.id);
        let had = std::fs::read_to_string(data.join(&file)).unwrap_or_default();
        let busy = record.working || record.asking || tmux::prompting(pane) != Ok(false);
        match tmux::rules_update(&had, &now, busy) {
            tmux::RulesUpdate::Same => {}
            tmux::RulesUpdate::Wait => waiting = true,
            tmux::RulesUpdate::Restart => {
                let account = tmux::account(&session).unwrap_or_else(|| accounts::MAIN.into());
                let Ok(token) = accounts::token_for(&account) else { continue };
                // restart_orchestrator starts it with the rules file as written, so the new rules go in first.
                if tmux::write_rules(&data, &file, &now).is_ok() && restart_orchestrator(app, project, &session, Some(record), &account, token.as_deref(), None).is_err() {
                    // Still on the old rules: the next check tries again.
                    let _ = tmux::write_rules(&data, &file, &had);
                }
            }
        }
    }
    waiting
}

/// Runs `update_rules` now and every 10 seconds after while an Orchestrator with changed rules is busy.
fn update_rules_when_idle(app: AppHandle, only: Option<String>) {
    std::thread::spawn(move || {
        while update_rules(&app, only.as_deref()) {
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    });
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
    let agents_file = data_dir(app)?.join(AGENTS_FILE);
    let launch = tmux::Launch {
        slug: &tmux::slug(&project.name),
        add_dirs: &add_dirs,
        model,
        rules_file: rules_file.as_deref(),
        agents_file: agents_file.exists().then_some(agents_file.as_path()),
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

/// Hands the project's Orchestrator a task as `Bug: <text>`, `Feature: <text>` or `Research: <text>`:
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
        agents_file: None,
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

/// The tokens spent on the pull request whose branch is `path` (usePoll's name for it) in the repository at `cwd`, as
/// `usage::pull_request_tokens` counts them, in the transcript folders of that repository, its working tree for the branch,
/// and the folders its project's Orchestrator runs in, where teammates' transcripts are kept.
#[tauri::command]
async fn pull_request_tokens(app: AppHandle, cwd: String, path: String) -> Result<[u64; 4], String> {
    let home = home(&app)?;
    let claude = home.join(".claude");
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, false))?;
    tauri::async_runtime::spawn_blocking(move || {
        let tree = git::repo(Path::new(&cwd))?.worktrees.into_iter().find(|w| w.branch.as_ref() == Some(&path)).map(|w| w.path);
        let project = projects.iter().find(|p| p.folders.iter().any(|f| f.path == cwd));
        let own = project.map(|p| workspace::root(&home).join(&p.id).to_string_lossy().into_owned());
        let first = project.and_then(|p| p.folders.first()).map(|f| f.path.clone());
        let dirs: Vec<PathBuf> = [Some(cwd.clone()), tree.clone(), first, own].into_iter().flatten().map(|f| sessions::records_dir(&claude, &f)).collect();
        usage::pull_request_tokens(&app.state::<usage::TokenScans>(), &dirs, &cwd, &path, tree.as_deref())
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
async fn merge_pull_request(db: State<'_, Db>, cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
    let folders = all_folders(&db);
    tauri::async_runtime::spawn_blocking(move || {
        git::merge_pull_request(Path::new(&cwd), number, &head).map(|mut r| {
            r["note"] = swept(r["note"].as_str().unwrap_or(""), &folders).into();
            r
        })
    })
    .await
    .map_err(|e| e.to_string())?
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
async fn update_and_merge(db: State<'_, Db>, cwd: String, number: u32, head: String) -> Result<serde_json::Value, String> {
    let folders = all_folders(&db);
    tauri::async_runtime::spawn_blocking(move || {
        git::update_and_merge(Path::new(&cwd), number, &head).map(|mut r| {
            if r["state"] == "merged" {
                r["note"] = swept(r["note"].as_str().unwrap_or(""), &folders).into();
            }
            r
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn only_default_merged(cwd: String, number: u32, ready: String, head: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || git::only_default_merged(Path::new(&cwd), number, &ready, &head)).await.map_err(|e| e.to_string())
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
async fn clean_up_merged(db: State<'_, Db>, cwd: String, number: u32) -> Result<Option<String>, String> {
    let folders = all_folders(&db);
    tauri::async_runtime::spawn_blocking(move || git::clean_up_merged(Path::new(&cwd), number).map(|n| n.map(|n| swept(&n, &folders))))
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

/// A folder's entries for the Add an important file dialog, if it is inside one of the project's folders.
#[tauri::command]
async fn browse_files(db: State<'_, Db>, id: String, dir: String) -> Result<Vec<files::DirEntry>, String> {
    let contexts = project_folders(&db, &id)?;
    tauri::async_runtime::spawn_blocking(move || files::browse(Path::new(&dir), &contexts)).await.map_err(|e| e.to_string())?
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

/// Ends the teammate in tmux pane `pane` by closing the pane: no message is sent, so it spends no tokens. Only a
/// pane a team lists for a teammate is closed, never an Orchestrator's.
#[tauri::command]
async fn end_teammate(app: AppHandle, pane: String) -> Result<(), String> {
    let claude = home(&app)?.join(".claude");
    tauri::async_runtime::spawn_blocking(move || {
        // A queue worker's item goes to Stopped, so it does not start again until the user says; a worker kept while
        // its checks run just closes, and the item waits on the checks.
        let db = app.state::<Db>();
        if let Some(item) = with_db(&db, db::all_queue_items)?.into_iter().find(|i| matches!(i.state.as_str(), "working" | "checks") && i.worker_pane.as_deref() == Some(pane.as_str())) {
            with_db(&db, |c| db::stop_work(c, item.id))?;
            queue::remove_worker_files(&app, item.id);
            queue::nudge();
            return tmux::kill_pane(&pane);
        }
        // A conversation ends with its pane.
        if let Some(item) = with_db(&db, db::all_queue_items)?.into_iter().find(|i| i.state == "talking" && i.worker_pane.as_deref() == Some(pane.as_str())) {
            with_db(&db, |c| db::delete_queue_item(c, item.id))?;
            queue::remove_worker_files(&app, item.id);
            return tmux::kill_pane(&pane);
        }
        if !sessions::is_teammate_pane(&claude, &pane) {
            return Err("That pane is not a sub-agent's.".into());
        }
        tmux::kill_pane(&pane)
    })
    .await
    .map_err(|e| e.to_string())?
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

/// The project's queue in order (see queue.rs).
#[tauri::command]
async fn list_queue(app: AppHandle, project: String) -> Result<Vec<db::QueueItem>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::list(&app, &project)).await.map_err(|e| e.to_string())?
}

/// The items being worked on now, and the conversations, in every project.
#[tauri::command]
fn list_workers(db: State<Db>) -> Result<Vec<db::QueueItem>, String> {
    Ok(with_db(&db, db::all_queue_items)?.into_iter().filter(|i| matches!(i.state.as_str(), "working" | "checks" | "talking")).collect())
}

/// Starts a conversation in the project, outside the queue, whose first message is `text` with `images` (paths
/// `save_attachment` returned); returns its row, which list_workers lists.
#[tauri::command]
async fn start_conversation(app: AppHandle, project: String, text: String, images: Vec<String>) -> Result<db::QueueItem, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if text.trim().is_empty() && images.is_empty() {
            return Err("Write what you want to talk about, or add an image.".to_string());
        }
        if !images.iter().all(|i| attachments::is_saved(&app, i)) {
            return Err("An image is no longer on the Mac. Remove it and add it again.".into());
        }
        queue::start_conversation(&app, &project, text.trim(), &images)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The project whose queue must empty before this one's starts, and its count of waiting items (see queue::ahead).
#[tauri::command]
async fn queue_ahead(app: AppHandle, project: String) -> Result<Option<(String, usize)>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::ahead(&app, &project)).await.map_err(|e| e.to_string())?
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
/// returned.
#[tauri::command]
async fn add_queue_item(app: AppHandle, project: String, text: String, images: Vec<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if text.trim().is_empty() && images.is_empty() {
            return Err("Write what the work is, or add an image.".to_string());
        }
        if !images.iter().all(|i| attachments::is_saved(&app, i)) {
            return Err("An image of this item is no longer on the Mac. Remove it and add it again.".into());
        }
        let session = uuid::Uuid::new_v4().to_string();
        let item = with_db(&app.state::<Db>(), |c| db::add_queue_item(c, &project, text.trim(), &images, &session))?;
        start_triager(&app, item.id, &session)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Runs the triager again on an item whose triager failed.
#[tauri::command]
async fn retry_queue_item(app: AppHandle, id: i64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let session = uuid::Uuid::new_v4().to_string();
        with_db(&app.state::<Db>(), |c| db::start_triage(c, id, &session, None))?;
        start_triager(&app, id, &session)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Starts the worker again on an item whose worker failed or was ended, without a new brief.
#[tauri::command]
fn retry_work(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::retry_work(c, id))?;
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

/// Returns an item on hold to the queue, in the same place.
#[tauri::command]
fn unhold_queue_item(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::set_queue_state(c, id, "queued"))?;
    queue::nudge();
    Ok(())
}

/// Adds an item at the front of a project's queue for pull request `number` in folder `cwd`: `kind` `merged` cleans
/// up after its merge, `checks` fixes its failed checks (queue.rs `add_finishing`).
#[tauri::command]
async fn add_finishing_item(app: AppHandle, cwd: String, kind: String, number: i64, title: String, branch: String, note: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || queue::add_finishing(&app, &cwd, &kind, number, &title, &branch, &note)).await.map_err(|e| e.to_string())?
}

/// Deletes an item, closing its worker if it has one.
#[tauri::command]
fn delete_queue_item(app: AppHandle, db: State<Db>, id: i64) -> Result<(), String> {
    let pane = with_db(&db, |c| db::queue_item(c, id))?.worker_pane;
    with_db(&db, |c| db::delete_queue_item(c, id))?;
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

/// Moves an item before `before`, or to the bottom when None, and sets when it runs: `now` or `tonight`.
#[tauri::command]
fn move_queue_item(db: State<Db>, id: i64, before: Option<i64>, when: String) -> Result<(), String> {
    if !queue::WHENS.contains(&when.as_str()) {
        return Err(format!("An item cannot run at {when}."));
    }
    with_db(&db, |c| db::move_queue_item(c, id, before, &when))?;
    queue::nudge();
    Ok(())
}

/// Changes an item's `model` (one of tmux::MODELS) or `persona` (a persona's name, or empty for none).
#[tauri::command]
fn set_queue_item(db: State<Db>, id: i64, field: String, value: String) -> Result<(), String> {
    with_db(&db, |c| {
        let known = match field.as_str() {
            "model" => tmux::MODELS.contains(&value.as_str()),
            _ => value.is_empty() || personas::load(c)?.personas.iter().any(|p| p.name == value),
        };
        if !known {
            return Err(format!("There is no {field} named {value}."));
        }
        db::set_queue_choice(c, id, &field, &value)
    })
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
    // An Orchestrator starting a persona as a teammate (see teammate.rs): no window then.
    if args.get(1).is_some_and(|a| a == "teammate") {
        std::process::exit(teammate::run(&args[2..]));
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
            // Best effort, like the skill: the Orchestrator then starts with the personas last written.
            if let (Ok(dir), Ok(s)) = (data_dir(app.handle()), personas::sync(&conn)) {
                let _ = std::fs::write(dir.join(AGENTS_FILE), personas::agents_json(&s.personas));
            }
            // A triager does not outlive the app (see queue.rs).
            let _ = db::fail_all_triage(&conn);
            app.manage::<Db>(Mutex::new(conn));
            // Working trees left from merges while the app was closed; on a thread, as it fetches and asks GitHub.
            // shortcut: its lines go to stderr only, as no notice exists before a window shows; after a merge they join the merge note.
            let folders = all_folders(&app.state::<Db>());
            std::thread::spawn(move || git::sweep(&folders).iter().for_each(|l| eprintln!("{l}")));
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
            watch_accounts(app.handle().clone());
            queue::watch(app.handle().clone());
            watch_usage(app.handle().clone());
            notify::watch(app.handle().clone());
            secrets::start(app.handle().clone());
            // Orchestrators that ran on while the app was closed or updated get the rules it has now.
            update_rules_when_idle(app.handle().clone(), None);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_projects,
            orchestrator_on_screen,
            research_seen,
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
            set_project_account,
            set_project_automatic,
            set_automatic,
            set_project_production,
            send_task,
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
            account_usage,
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
            only_default_merged,
            enable_auto_merge,
            disable_auto_merge,
            clean_up_merged,
            approve_pull_request,
            add_reviewer_and_approve,
            markdown_files,
            read_markdown,
            browse_files,
            add_important_file,
            remove_important_file,
            send_to_pane,
            save_attachment,
            pane_prompting,
            end_teammate,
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
            list_workers,
            start_conversation,
            queue_ahead,
            add_queue_item,
            retry_queue_item,
            retry_work,
            revise_queue_item,
            hold_queue_item,
            unhold_queue_item,
            delete_queue_item,
            add_finishing_item,
            queue_brief,
            queue_image,
            move_queue_item,
            set_queue_item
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_groups_have_no_count_limit() {
        // The panel stores `<project id>/` plus `<project id>/<group>` for each of its 8 groups, and "/".
        let groups = ["", "Orchestrator", "Pull requests", "Sub-agents", "Contexts", "Important files", "Artifacts", "Branches", "Working trees"];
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
    fn unread_counts_places_not_replies() {
        let c = db::open(":memory:").unwrap();
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        db::set_setting(&c, "seen:p:orchestrator", "2026-01-01T00:00:00.000Z").unwrap();
        db::set_setting(&c, "seen:p:research-a", "2026-01-01T00:00:00.000Z").unwrap();
        let s = sessions::Session::with_replies(
            t(&["2026-01-04T00:00:00.000Z", "2026-01-03T00:00:00.000Z", "2026-01-02T00:00:00.000Z"]),
            vec![
                ("research-a", t(&["2026-01-03T00:00:00.000Z", "2026-01-02T00:00:00.000Z"])),
                ("research-b", t(&["2026-01-02T00:00:00.000Z", "2026-01-01T12:00:00.000Z"])),
                ("research-c", vec![]),
            ],
        );
        // Orchestrator 3 unseen, research-a 2, research-b 2 with no seen time, research-c none: three places.
        assert_eq!(unread(&c, "p", &s, None), ["orchestrator", "research-a", "research-b"]);
    }

    #[test]
    fn unread_skips_the_place_on_screen_and_marks_it_seen() {
        let c = db::open(":memory:").unwrap();
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        db::set_setting(&c, "seen:p:orchestrator", "2026-01-01T00:00:00.000Z").unwrap();
        db::set_setting(&c, "seen:p:research-a", "2026-01-01T00:00:00.000Z").unwrap();
        let s = sessions::Session::with_replies(
            t(&["2026-01-02T00:00:00.000Z"]),
            vec![("research-a", t(&["2026-01-02T00:00:00.000Z"]))],
        );
        assert_eq!(unread(&c, "p", &s, Some("orchestrator")), ["research-a"]);
        // Seen while shown, so it stays seen once the user looks away.
        assert!(unread(&c, "p", &s, Some("research-a")).is_empty());
        assert!(unread(&c, "p", &s, None).is_empty());
    }

    #[test]
    fn unread_skips_places_still_working() {
        let c = db::open(":memory:").unwrap();
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        db::set_setting(&c, "seen:p:orchestrator", "2026-01-01T00:00:00.000Z").unwrap();
        db::set_setting(&c, "seen:p:research-a", "2026-01-01T00:00:00.000Z").unwrap();
        let s = sessions::Session::with_replies(
            t(&["2026-01-02T00:00:00.000Z"]),
            vec![("research-a", t(&["2026-01-02T00:00:00.000Z"]))],
        );
        // A turn that ended before a background job woke it again: the reply is not waiting on the user yet.
        assert!(unread(&c, "p", &s.working("orchestrator").working("research-a"), None).is_empty());
    }
}
