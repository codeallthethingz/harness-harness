//! All database access. Plain functions over a `rusqlite::Connection`, no Tauri,
//! so a later daemon can use this module directly.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub archived: bool,
    pub created_at: String,
    pub updated_at: String,
    /// The tmux session the app last started the project's Orchestrator in; it may have ended since.
    pub tmux_session: Option<String>,
    /// Remote Control sessions this project is linked to.
    pub session_ids: Vec<String>,
    /// Folders added to this project, in the order they were added.
    pub folders: Vec<Folder>,
    /// Cloud sessions the app started for this project, oldest first; they may have ended since.
    pub cloud_sessions: Vec<Folder>,
    /// The saved Claude account (see accounts.rs) its sessions start under; None for the main login.
    pub account: Option<String>,
    /// On Automatic (see `accounts::pick`): its own switch in the project menu if flipped, else the app-wide one in Settings.
    pub automatic: bool,
    /// Its Orchestrator starts with the Production rules (tmux::PRODUCTION_RULES).
    pub production: bool,
    /// Its Orchestrator is not running and an earlier conversation of it can be resumed; set by the `list_projects` command only.
    pub reconnect: bool,
    /// Its estimated percent of its account's five-hour and weekly limits (see `usage::shares`); set by `list_projects` only.
    pub usage: Option<[f64; 2]>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Folder {
    pub path: String,
    /// The tmux session the app last started in this folder; it may have ended since. Only an older
    /// version of the app, which started one Orchestrator per folder, set it for a project's folders.
    pub tmux_session: Option<String>,
}

pub const MAX_NAME_CHARS: usize = 80;

/// Schema steps in order. Step N (1-based) brings `PRAGMA user_version` to N.
/// Append new steps; never edit a shipped one.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE projects (
        id TEXT PRIMARY KEY NOT NULL,
        name TEXT NOT NULL,
        archived INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );",
    "ALTER TABLE projects ADD COLUMN session_id TEXT;",
    "CREATE TABLE project_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id),
        session_id TEXT NOT NULL,
        PRIMARY KEY (project_id, session_id)
    );
    INSERT INTO project_sessions (project_id, session_id)
        SELECT id, session_id FROM projects WHERE session_id IS NOT NULL;
    ALTER TABLE projects DROP COLUMN session_id;",
    "CREATE TABLE project_folders (
        project_id TEXT NOT NULL REFERENCES projects(id),
        path TEXT NOT NULL,
        tmux_session TEXT,
        PRIMARY KEY (project_id, path)
    );",
    "CREATE TABLE settings (
        key TEXT PRIMARY KEY NOT NULL,
        value TEXT NOT NULL
    );",
    // Separate from project_folders, which holds one tmux session per folder, so a cloud session
    // never replaces the folder's own one.
    "CREATE TABLE project_cloud_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id),
        path TEXT NOT NULL,
        tmux_session TEXT NOT NULL,
        PRIMARY KEY (project_id, tmux_session)
    );",
    // One Orchestrator per project; project_folders.tmux_session is kept for the ones started per folder before.
    "ALTER TABLE projects ADD COLUMN tmux_session TEXT;",
    // Phones that turned on notifications (push.rs). `label` names the phone in the Pair phone dialog.
    "CREATE TABLE push_subscriptions (
        endpoint TEXT PRIMARY KEY NOT NULL,
        p256dh TEXT NOT NULL,
        auth TEXT NOT NULL,
        label TEXT NOT NULL,
        added_at TEXT NOT NULL
    );",
    // A random id the phone's browser keeps, so a phone that subscribes again replaces its own row.
    "ALTER TABLE push_subscriptions ADD COLUMN device TEXT;",
    // Automatic moved from a project's account choice ("@auto") to its own switch; those projects keep it on.
    "INSERT OR REPLACE INTO settings (key, value)
        SELECT 'project_automatic:' || substr(key, 17), '1' FROM settings WHERE key LIKE 'project_account:%' AND value = '@auto';
    UPDATE settings SET value = '' WHERE key LIKE 'project_account:%' AND value = '@auto';",
    // The Slack channels watched for a project; a removed one stays, so it is never added again.
    "CREATE TABLE slack_channels (
        project_id TEXT NOT NULL,
        channel_id TEXT NOT NULL,
        name TEXT NOT NULL,
        reason TEXT NOT NULL,
        removed INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (project_id, channel_id)
    );
    CREATE TABLE slack_dismissed (
        channel_id TEXT NOT NULL,
        thread_ts TEXT NOT NULL,
        latest_reply TEXT NOT NULL,
        PRIMARY KEY (channel_id, thread_ts)
    );",
];

const COLUMNS: &str = "id, name, archived, created_at, updated_at, tmux_session";

// ISO 8601 UTC with milliseconds, e.g. 2026-12-05T14:03:07.412Z.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";

/// Opens (creating if needed) the database at `path` and brings its schema up to date.
/// Pass ":memory:" for an in-memory database.
pub fn open(path: impl AsRef<Path>) -> Result<Connection, String> {
    let mut conn = Connection::open(path).map_err(err)?;
    migrate(&mut conn)?;
    Ok(conn)
}

pub fn migrate(conn: &mut Connection) -> Result<(), String> {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(err)?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let tx = conn.transaction().map_err(err)?;
        tx.execute_batch(sql).map_err(err)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)
            .map_err(err)?;
        tx.commit().map_err(err)?;
    }
    Ok(())
}

/// Trims `name` and checks it is 1 to 80 characters (not bytes).
pub fn validate_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    match name.chars().count() {
        0 => Err("Project name cannot be empty.".into()),
        n if n > MAX_NAME_CHARS => Err(format!(
            "Project name must be {MAX_NAME_CHARS} characters or fewer (it is {n})."
        )),
        _ => Ok(name),
    }
}

/// Most recently updated first.
pub fn list_projects(conn: &Connection, include_archived: bool) -> Result<Vec<Project>, String> {
    let sql = format!(
        "SELECT {COLUMNS} FROM projects WHERE archived = 0 OR ?1
         ORDER BY updated_at DESC, rowid DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let rows = stmt
        .query_map([include_archived], to_project)
        .map_err(err)?;
    let projects: Vec<Project> = rows.collect::<Result<_, _>>().map_err(err)?;
    projects.into_iter().map(|p| with_sessions(conn, p)).collect()
}

pub fn create_project(conn: &Connection, name: &str) -> Result<Project, String> {
    let name = validate_name(name)?;
    let sql = format!(
        "INSERT INTO projects (id, name, archived, created_at, updated_at)
         VALUES (?1, ?2, 0, {NOW}, {NOW}) RETURNING {COLUMNS}"
    );
    conn.query_row(
        &sql,
        params![uuid::Uuid::new_v4().to_string(), name],
        to_project,
    )
    .map_err(err)
}

pub fn rename_project(conn: &Connection, id: &str, name: &str) -> Result<Project, String> {
    let name = validate_name(name)?;
    update(conn, id, "name = ?2", params![id, name])
}

pub fn archive_project(conn: &Connection, id: &str) -> Result<Project, String> {
    update(conn, id, "archived = 1", params![id])
}

pub fn unarchive_project(conn: &Connection, id: &str) -> Result<Project, String> {
    update(conn, id, "archived = 0", params![id])
}

/// The settings key of a project's instructions.
pub fn instructions_key(id: &str) -> String {
    format!("project_instructions:{id}")
}

/// The settings key of a project's Claude account; absent or empty for the main login.
pub fn account_key(id: &str) -> String {
    format!("project_account:{id}")
}

/// The app-wide Automatic switch: "false" when off, on when never saved.
pub const AUTOMATIC: &str = "automatic";

/// The settings key of a project's own Automatic switch: "1" on, "0" off, absent to follow `AUTOMATIC`.
pub fn automatic_key(id: &str) -> String {
    format!("project_automatic:{id}")
}

/// The settings key of a project's production quality switch: "1" when on.
pub fn production_key(id: &str) -> String {
    format!("project_production:{id}")
}

/// Removes the project's rows and its instructions in one transaction; nothing on disk changes.
pub fn delete_project(conn: &Connection, id: &str) -> Result<(), String> {
    // Unchecked because the shared connection is only ever borrowed immutably.
    let tx = conn.unchecked_transaction().map_err(err)?;
    for table in ["project_sessions", "project_folders", "project_cloud_sessions", "slack_channels"] {
        tx.execute(&format!("DELETE FROM {table} WHERE project_id = ?1"), [id]).map_err(err)?;
    }
    for key in [instructions_key(id), account_key(id), automatic_key(id), production_key(id), slack_discovered_key(id)] {
        tx.execute("DELETE FROM settings WHERE key = ?1", [key]).map_err(err)?;
    }
    if tx.execute("DELETE FROM projects WHERE id = ?1", [id]).map_err(err)? == 0 {
        return Err(format!("No project with id {id}."));
    }
    tx.commit().map_err(err)
}

/// Links or unlinks one session. Leaves `updated_at` alone so the sidebar order does not change.
pub fn set_project_session(
    conn: &Connection,
    id: &str,
    session_id: &str,
    connected: bool,
) -> Result<Project, String> {
    let project = conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM projects WHERE id = ?1"),
            [id],
            to_project,
        )
        .optional()
        .map_err(err)?
        .ok_or_else(|| format!("No project with id {id}."))?;
    let sql = if connected {
        "INSERT OR IGNORE INTO project_sessions (project_id, session_id) VALUES (?1, ?2)"
    } else {
        "DELETE FROM project_sessions WHERE project_id = ?1 AND session_id = ?2"
    };
    conn.execute(sql, params![id, session_id]).map_err(err)?;
    with_sessions(conn, project)
}

/// Adds a folder to a project; returns false if it was already there. Leaves `updated_at` alone.
pub fn add_folder(conn: &Connection, id: &str, path: &str) -> Result<bool, String> {
    conn.execute(
        "INSERT OR IGNORE INTO project_folders (project_id, path) VALUES (?1, ?2)",
        params![id, path],
    )
    .map(|n| n == 1)
    .map_err(err)
}

/// Takes a folder off a project, never touching it on disk; returns false if it was not there.
pub fn remove_folder(conn: &Connection, id: &str, path: &str) -> Result<bool, String> {
    conn.execute(
        "DELETE FROM project_folders WHERE project_id = ?1 AND path = ?2",
        params![id, path],
    )
    .map(|n| n == 1)
    .map_err(err)
}

/// Remembers the project's Orchestrator. Leaves `updated_at` alone.
pub fn set_project_tmux(conn: &Connection, id: &str, tmux_session: Option<&str>) -> Result<(), String> {
    conn.execute(
        "UPDATE projects SET tmux_session = ?2 WHERE id = ?1",
        params![id, tmux_session],
    )
    .map(drop)
    .map_err(err)
}

// shortcut: a row stays after its tmux session ends (the sidebar skips it); prune if the table grows.
pub fn add_cloud_session(conn: &Connection, id: &str, path: &str, tmux_session: &str) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO project_cloud_sessions (project_id, path, tmux_session) VALUES (?1, ?2, ?3)",
        params![id, path, tmux_session],
    )
    .map(drop)
    .map_err(err)
}

pub fn remove_cloud_session(conn: &Connection, id: &str, tmux_session: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM project_cloud_sessions WHERE project_id = ?1 AND tmux_session = ?2",
        params![id, tmux_session],
    )
    .map(drop)
    .map_err(err)
}

/// A stored setting, or None if it was never saved.
pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
        .optional()
        .map_err(err)
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
        params![key, value],
    )
    .map(drop)
    .map_err(err)
}

/// A phone that turned on notifications, as the Pair phone dialog lists it: no endpoint or keys.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PushPhone {
    pub id: i64,
    pub label: String,
    pub added_at: String,
}

/// Adds a subscription, or replaces the one with the same endpoint, and any other the same `device` made.
pub fn add_push_subscription(conn: &Connection, endpoint: &str, p256dh: &str, auth: &str, label: &str, device: Option<&str>) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    if let Some(d) = device {
        tx.execute("DELETE FROM push_subscriptions WHERE device = ?1", [d]).map_err(err)?;
    }
    tx.execute(
        &format!("INSERT OR REPLACE INTO push_subscriptions (endpoint, p256dh, auth, label, added_at, device) VALUES (?1, ?2, ?3, ?4, {NOW}, ?5)"),
        params![endpoint, p256dh, auth, label, device],
    )
    .map_err(err)?;
    tx.commit().map_err(err)
}

pub fn has_push_subscription(conn: &Connection, endpoint: &str) -> Result<bool, String> {
    conn.query_row("SELECT 1 FROM push_subscriptions WHERE endpoint = ?1", [endpoint], |_| Ok(()))
        .optional()
        .map(|r| r.is_some())
        .map_err(err)
}

/// Every subscription as (endpoint, p256dh, auth, label), for sending.
pub fn push_subscriptions(conn: &Connection) -> Result<Vec<(String, String, String, String)>, String> {
    let mut stmt = conn.prepare("SELECT endpoint, p256dh, auth, label FROM push_subscriptions").map_err(err)?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

/// Oldest first.
pub fn push_phones(conn: &Connection) -> Result<Vec<PushPhone>, String> {
    let mut stmt = conn.prepare("SELECT rowid, label, added_at FROM push_subscriptions ORDER BY rowid").map_err(err)?;
    let rows = stmt.query_map([], |r| Ok(PushPhone { id: r.get(0)?, label: r.get(1)?, added_at: r.get(2)? })).map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

pub fn remove_push_subscription(conn: &Connection, endpoint: &str) -> Result<(), String> {
    conn.execute("DELETE FROM push_subscriptions WHERE endpoint = ?1", [endpoint]).map(drop).map_err(err)
}

pub fn remove_push_phone(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM push_subscriptions WHERE rowid = ?1", [id]).map(drop).map_err(err)
}

pub fn clear_push_subscriptions(conn: &Connection) -> Result<(), String> {
    conn.execute("DELETE FROM push_subscriptions", []).map(drop).map_err(err)
}

fn update(
    conn: &Connection,
    id: &str,
    set: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Project, String> {
    let sql =
        format!("UPDATE projects SET {set}, updated_at = {NOW} WHERE id = ?1 RETURNING {COLUMNS}");
    let project = conn
        .query_row(&sql, params, to_project)
        .optional()
        .map_err(err)?
        .ok_or_else(|| format!("No project with id {id}."))?;
    with_sessions(conn, project)
}

fn with_sessions(conn: &Connection, mut project: Project) -> Result<Project, String> {
    let mut stmt = conn
        .prepare("SELECT session_id FROM project_sessions WHERE project_id = ?1 ORDER BY rowid")
        .map_err(err)?;
    project.session_ids = stmt
        .query_map([&project.id], |r| r.get(0))
        .map_err(err)?
        .collect::<Result<_, _>>()
        .map_err(err)?;
    let mut stmt = conn
        .prepare("SELECT path, tmux_session FROM project_folders WHERE project_id = ?1 ORDER BY rowid")
        .map_err(err)?;
    project.folders = stmt
        .query_map([&project.id], |r| Ok(Folder { path: r.get(0)?, tmux_session: r.get(1)? }))
        .map_err(err)?
        .collect::<Result<_, _>>()
        .map_err(err)?;
    let mut stmt = conn
        .prepare("SELECT path, tmux_session FROM project_cloud_sessions WHERE project_id = ?1 ORDER BY rowid")
        .map_err(err)?;
    project.cloud_sessions = stmt
        .query_map([&project.id], |r| Ok(Folder { path: r.get(0)?, tmux_session: r.get(1)? }))
        .map_err(err)?
        .collect::<Result<_, _>>()
        .map_err(err)?;
    project.account = get_setting(conn, &account_key(&project.id))?.filter(|a| !a.is_empty());
    project.automatic = match get_setting(conn, &automatic_key(&project.id))?.as_deref() {
        Some(own) => own == "1",
        None => get_setting(conn, AUTOMATIC)?.as_deref() != Some("false"),
    };
    project.production = get_setting(conn, &production_key(&project.id))?.as_deref() == Some("1");
    Ok(project)
}

fn to_project(row: &Row) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        archived: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        tmux_session: row.get(5)?,
        session_ids: Vec::new(),
        folders: Vec::new(),
        cloud_sessions: Vec::new(),
        account: None,
        automatic: false,
        production: false,
        reconnect: false,
        usage: None,
    })
}

/// The settings key holding when a project's Slack channels were last looked for, in Unix seconds.
pub fn slack_discovered_key(id: &str) -> String {
    format!("slack_discovered:{id}")
}

/// Makes every project's Slack channels be looked for again on the next pass.
pub fn clear_slack_discovered(conn: &Connection) -> Result<(), String> {
    conn.execute("DELETE FROM settings WHERE key LIKE 'slack_discovered:%'", []).map(drop).map_err(err)
}

#[derive(Serialize)]
pub struct SlackChannel {
    pub id: String,
    pub name: String,
    pub reason: String,
    pub removed: bool,
}

/// A project's Slack channels, removed ones included.
pub fn slack_channels(conn: &Connection, project: &str) -> Result<Vec<SlackChannel>, String> {
    let mut stmt = conn
        .prepare("SELECT channel_id, name, reason, removed FROM slack_channels WHERE project_id = ?1 ORDER BY name")
        .map_err(err)?;
    let rows = stmt
        .query_map([project], |r| Ok(SlackChannel { id: r.get(0)?, name: r.get(1)?, reason: r.get(2)?, removed: r.get(3)? }))
        .map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

/// Adds a channel to a project's; one already there, removed or not, is left as it is.
pub fn add_slack_channel(conn: &Connection, project: &str, channel: &str, name: &str, reason: &str) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO slack_channels (project_id, channel_id, name, reason) VALUES (?1, ?2, ?3, ?4)",
        params![project, channel, name, reason],
    )
    .map(drop)
    .map_err(err)
}

pub fn remove_slack_channel(conn: &Connection, project: &str, channel: &str) -> Result<(), String> {
    conn.execute("UPDATE slack_channels SET removed = 1 WHERE project_id = ?1 AND channel_id = ?2", params![project, channel])
        .map(drop)
        .map_err(err)
}

/// The channels any project watches and has not removed.
pub fn monitored_slack_channels(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT DISTINCT channel_id FROM slack_channels WHERE removed = 0").map_err(err)?;
    let rows = stmt.query_map([], |r| r.get(0)).map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

/// Dismissed threads: (channel, thread ts) → the newest reply seen when dismissed.
pub fn slack_dismissed(conn: &Connection) -> Result<HashMap<(String, String), String>, String> {
    let mut stmt = conn.prepare("SELECT channel_id, thread_ts, latest_reply FROM slack_dismissed").map_err(err)?;
    let rows = stmt.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?))).map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

pub fn dismiss_slack_thread(conn: &Connection, channel: &str, ts: &str, latest: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO slack_dismissed (channel_id, thread_ts, latest_reply) VALUES (?1, ?2, ?3)
         ON CONFLICT (channel_id, thread_ts) DO UPDATE SET latest_reply = ?3",
        params![channel, ts, latest],
    )
    .map(drop)
    .map_err(err)
}

fn err(e: rusqlite::Error) -> String {
    format!("Database error: {e}")
}
