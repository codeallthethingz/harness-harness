use std::path::{Path, PathBuf};

use rusqlite::Connection;
use tauri::{AppHandle, Manager, State};

use crate::db::{self, instructions_key, state_key};
use crate::{Db, with_db, home};
use crate::commands::projects::folders_location;
use crate::{accounts, notify, personas, push, queue, remote, sessions, tmux, update, usage, workspace};

/// The personas as JSON for Claude Code's `--agents`, in the app's data folder; written at app start and on each
/// Settings save, and read by each queue worker's and conversation's start.
pub(crate) const AGENTS_FILE: &str = "agents.json";

/// The app's identifier, naming its data folder; a debug build's differs, so `cargo tauri dev` never opens the
/// installed app's database and queue.
pub(crate) fn identifier() -> &'static str {
    if cfg!(debug_assertions) { "dev.harness.desktop.dev" } else { "dev.harness.desktop" }
}

pub(crate) fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map(|d| d.with_file_name(identifier())).map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
pub(crate) struct Settings {
    pub(crate) rules: String,
    /// One of `tmux::MODELS`, or empty for Claude Code's default.
    pub(crate) model: String,
    relevant_prs_only: bool,
    folders_location: String,
    notify_mac: bool,
    auto_update: bool,
    /// How many queue workers run at the same time (queue.rs).
    agents_at_once: usize,
    /// The `--permission-mode` workers and conversations start with (one of PERMISSION_MODES), or empty for none.
    pub(crate) permission_mode: String,
    /// How new workers and conversations run: `terminal` (in tmux) or `json` (`claude -p`, agent.rs).
    pub(crate) agent_mode: String,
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

pub(crate) fn read_settings(c: &Connection) -> Result<Settings, String> {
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
pub(crate) fn get_settings(db: State<Db>) -> Result<Settings, String> {
    with_db(&db, read_settings)
}

#[tauri::command]
pub(crate) fn save_settings(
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
pub(crate) struct ProjectSettings {
    /// Empty when the project has none.
    instructions: String,
}

#[tauri::command]
pub(crate) fn get_project_settings(db: State<Db>, id: String) -> Result<ProjectSettings, String> {
    let instructions = with_db(&db, |c| db::get_setting(c, &instructions_key(&id)))?.unwrap_or_default();
    Ok(ProjectSettings { instructions })
}

/// The saved JSON object of a project's state, `{}` when none.
fn read_project_state(c: &Connection, id: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    Ok(db::get_setting(c, &state_key(id))?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

/// A project's last view and unsent text, read by each device when it opens the project.
#[tauri::command]
pub(crate) fn get_project_state(db: State<Db>, id: String) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    with_db(&db, |c| read_project_state(c, &id))
}

/// Merges `state` into the saved object: each key given replaces the saved one, and null removes it,
/// so a device saving its view does not overwrite text typed on another.
#[tauri::command]
pub(crate) fn save_project_state(db: State<Db>, id: String, state: serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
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
pub(crate) fn remote_access(app: AppHandle) -> Result<remote::Status, String> {
    remote::refresh(&app)
}

/// Saved and applied at once, not with the rest of Settings. The first switch on makes the pairing token.
#[tauri::command]
pub(crate) fn set_remote_access(app: AppHandle, db: State<Db>, on: bool) -> Result<remote::Status, String> {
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
pub(crate) fn new_remote_token(app: AppHandle, db: State<Db>) -> Result<remote::Status, String> {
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
pub(crate) fn push_status(db: State<Db>, endpoint: Option<String>) -> Result<push::Status, String> {
    with_db(&db, |c| push::status(c, endpoint.as_deref()))
}

#[tauri::command]
pub(crate) fn push_subscribe(db: State<Db>, endpoint: String, p256dh: String, auth: String, label: String, device: Option<String>) -> Result<(), String> {
    with_db(&db, |c| push::subscribe(c, &endpoint, &p256dh, &auth, &label, device.as_deref()))
}

#[tauri::command]
pub(crate) fn push_unsubscribe(db: State<Db>, endpoint: String) -> Result<(), String> {
    with_db(&db, |c| db::remove_push_subscription(c, &endpoint))
}

/// The phones getting notifications, for the Pair phone dialog. Mac window only: not in remote::REMOTE.
#[tauri::command]
pub(crate) fn push_phones(db: State<Db>) -> Result<Vec<db::PushPhone>, String> {
    with_db(&db, db::push_phones)
}

/// The Mac window had a mouse move, click or key press, so phones skip notifications for a minute (push::send).
/// Mac window only: not in remote::REMOTE, so a phone cannot silence itself.
#[tauri::command]
pub(crate) fn mac_in_use() {
    push::in_use();
}

/// Mac window only: not in remote::REMOTE.
#[tauri::command]
pub(crate) fn remove_push_phone(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::remove_push_phone(c, id))
}

/// The running version. The page no longer calls it: `update_status` carries the version too, on the phone as well.
#[tauri::command]
pub(crate) fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
pub(crate) fn update_status(app: AppHandle) -> update::Report {
    update::report(&app)
}

/// A problem the sidebar's status orb shows. It goes to the phone too: never a token, address or host name.
#[derive(serde::Serialize)]
pub(crate) struct Warning {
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
pub(crate) fn health(app: AppHandle) -> Result<Vec<Warning>, String> {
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
pub(crate) struct AccountUsage {
    account: String,
    windows: [Option<(f64, u64)>; 2],
    /// The account Automatic starts new sessions on now.
    active: bool,
}

/// Every account in Automatic's order, paused ones too, the main login first, with its last reported usage.
#[tauri::command]
pub(crate) fn account_usage(app: AppHandle, db: State<Db>) -> Result<Vec<AccountUsage>, String> {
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
pub(crate) async fn release_history() -> Result<Vec<update::Notes>, String> {
    tauri::async_runtime::spawn_blocking(update::history).await.map_err(|e| e.to_string())?
}

/// Downloads and installs the version the upgrade button names, then restarts; off the main thread while it downloads.
#[tauri::command]
pub(crate) async fn restart_to_update(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || update::install(&app)).await.map_err(|e| e.to_string())?
}

/// Quits and opens Harness again, from the About dialog; tmux sessions and the agents in them keep running, as on an update.
#[tauri::command]
pub(crate) fn restart_app(app: AppHandle) -> Result<(), String> {
    update::restart(&app)
}

/// Empty instructions are saved as "", which means none.
#[tauri::command]
pub(crate) fn save_project_settings(db: State<Db>, id: String, instructions: String) -> Result<(), String> {
    // The id names a settings key, so only a real id may be saved.
    uuid::Uuid::parse_str(&id).map_err(|_| format!("No project with id {id}."))?;
    with_db(&db, |c| db::set_setting(c, &instructions_key(&id), instructions.trim()))
}

/// Names of the saved Claude accounts, oldest first; never their tokens.
#[tauri::command]
pub(crate) fn list_claude_accounts(db: State<Db>) -> Result<Vec<String>, String> {
    with_db(&db, accounts::names)
}

/// Names of the saved Claude accounts that Automatic skips.
#[tauri::command]
pub(crate) fn list_paused_claude_accounts(db: State<Db>) -> Result<Vec<String>, String> {
    with_db(&db, accounts::paused)
}

/// Pauses or resumes a saved account for Automatic. Sessions already running stay on it; new ones skip it.
/// Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
pub(crate) fn set_claude_account_paused(db: State<Db>, name: String, paused: bool) -> Result<(), String> {
    with_db(&db, |c| accounts::set_paused(c, &name, paused))
}

/// Saves the token in the Keychain. Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
pub(crate) fn add_claude_account(db: State<Db>, name: String, token: String) -> Result<(), String> {
    with_db(&db, |c| accounts::add(c, &name, &token))
}

/// Desktop window only: not in remote.rs's `REMOTE`.
#[tauri::command]
pub(crate) fn remove_claude_account(db: State<Db>, name: String) -> Result<(), String> {
    with_db(&db, |c| accounts::remove(c, &name))
}

/// Puts the project on Automatic (`account` is `accounts::AUTO`), or turns Automatic off for it and puts it on the main
/// login (`account` empty) or a saved account, saving both in one step (see `apply_account`).
#[tauri::command]
pub(crate) fn set_project_account(app: AppHandle, db: State<Db>, id: String, account: String) -> Result<(), String> {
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
pub(crate) fn set_project_automatic(app: AppHandle, db: State<Db>, id: String, on: bool) -> Result<(), String> {
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let mut project = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    project.automatic = on;
    apply_account(&app, &project, |c| db::set_setting(c, &db::automatic_key(&id), if on { "1" } else { "0" }))
}

/// The app-wide Automatic switch, for every project without its own.
#[tauri::command]
pub(crate) fn set_automatic(db: State<Db>, on: bool) -> Result<(), String> {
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
pub(crate) fn usage_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("usage"))
}

/// Every minute, each project's share of its account's usage limits, for `list_projects`; see `usage::shares`.
pub(crate) fn watch_usage(app: AppHandle) {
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
pub(crate) fn get_collapsed_groups(db: State<Db>) -> Result<Option<Vec<String>>, String> {
    let saved = with_db(&db, |c| db::get_setting(c, "collapsed_groups"))?;
    saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()
}

/// Stored as a JSON array of strings under `collapsed_groups`.
#[tauri::command]
pub(crate) fn save_collapsed_groups(db: State<Db>, groups: Vec<String>) -> Result<(), String> {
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
pub(crate) fn get_seen(db: State<Db>) -> Result<Option<std::collections::BTreeMap<String, u8>>, String> {
    let saved = with_db(&db, |c| db::get_setting(c, "seen"))?;
    saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()
}

/// Merges the changed entries into the map stored under `seen`, under the database lock, so two devices saving at
/// once each keep the other's entries.
#[tauri::command]
pub(crate) fn save_seen(db: State<Db>, changed: std::collections::BTreeMap<String, u8>) -> Result<(), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
