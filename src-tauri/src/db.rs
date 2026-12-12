//! All database access. Plain functions over a `rusqlite::Connection`, no Tauri,
//! so a later daemon can use this module directly.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub archived: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Remote Control sessions this project is linked to.
    pub session_ids: Vec<String>,
    /// Folders added to this project, in the order they were added.
    pub folders: Vec<Folder>,
    /// Files added under Important files, in the order they were added.
    pub files: Vec<String>,
    /// Cloud sessions the app started for this project, oldest first; they may have ended since.
    pub cloud_sessions: Vec<Folder>,
    /// The saved Claude account (see accounts.rs) its sessions start under; None for the main login.
    pub account: Option<String>,
    /// On Automatic (see `accounts::pick`): its own switch in the project menu if flipped, else the app-wide one in Settings.
    pub automatic: bool,
    /// Its queue workers and conversations start with the Production rules (tmux::PRODUCTION_RULES).
    pub production: bool,
    /// Its estimated percent of its account's five-hour and weekly limits (see `usage::shares`); set by `list_projects` only.
    pub usage: Option<[f64; 2]>,
    /// Its queue items in every section (working and Next): the rows `queue_items` returns.
    pub queue: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Folder {
    pub path: String,
    /// The tmux session the app last started in this folder; it may have ended since. Only an older
    /// version of the app, which started one lead session per folder, set it for a project's folders.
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
    // One lead session per project, from older versions; project_folders.tmux_session is kept for the ones started per folder before.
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
    // Created the tables of the Slack integration, since removed. Kept as an empty step so later step numbers stay
    // the same for databases that ran it.
    "",
    // Files the user added under Important files, each inside one of the project's folders when added.
    "CREATE TABLE project_files (
        project_id TEXT NOT NULL REFERENCES projects(id),
        path TEXT NOT NULL,
        PRIMARY KEY (project_id, path)
    );",
    // The sidebar order, set by dragging. Filled from the old order (most recently updated first) so nothing moves.
    "ALTER TABLE projects ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
    UPDATE projects SET position = (SELECT COUNT(*) FROM projects p
        WHERE p.updated_at > projects.updated_at OR (p.updated_at = projects.updated_at AND p.rowid > projects.rowid));",
    // The project's queue of work (see queue.rs). The brief's files and approach are a markdown file per item.
    "CREATE TABLE queue_items (
        id INTEGER PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        position INTEGER NOT NULL,
        state TEXT NOT NULL,
        text TEXT NOT NULL,
        images TEXT NOT NULL,
        description TEXT,
        persona TEXT,
        model TEXT,
        model_reason TEXT,
        size TEXT,
        run_when TEXT NOT NULL DEFAULT 'now',
        overlaps TEXT NOT NULL DEFAULT '[]',
        note TEXT,
        triager_session_id TEXT,
        error TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );",
    // The worker a queue item runs in (queue.rs): its tmux pane and session, and its branch and working tree.
    "ALTER TABLE queue_items ADD COLUMN worker_pane TEXT;
    ALTER TABLE queue_items ADD COLUMN worker_session_id TEXT;
    ALTER TABLE queue_items ADD COLUMN branch TEXT;
    ALTER TABLE queue_items ADD COLUMN worktree TEXT;",
    // Worker starts that failed or died without a report since the last brief, and the report of a worker that
    // stopped without finishing, while the triager rewrites the brief from it.
    "ALTER TABLE queue_items ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE queue_items ADD COLUMN worker_report TEXT;",
    // A finished item's pull request while its checks run, and the items Harness adds for merged pull requests and
    // failed checks (queue.rs).
    "ALTER TABLE queue_items ADD COLUMN kind TEXT;
    ALTER TABLE queue_items ADD COLUMN pr_number INTEGER;
    ALTER TABLE queue_items ADD COLUMN pr_url TEXT;
    ALTER TABLE queue_items ADD COLUMN pr_folder TEXT;
    ALTER TABLE queue_items ADD COLUMN checks_head TEXT;
    ALTER TABLE queue_items ADD COLUMN pr_failure TEXT;",
    // Whether the triager judged an item a bug or a feature; NULL for items triaged before this.
    "ALTER TABLE queue_items ADD COLUMN category TEXT;",
    // A judge item's answer, `yes` or `no`, to whether its pull request may merge without the user, and why (queue.rs).
    "ALTER TABLE queue_items ADD COLUMN verdict TEXT;
    ALTER TABLE queue_items ADD COLUMN verdict_reason TEXT;",
    // The conversation that added an item without the user (`harness queue cleanup`, main.rs), by its first line.
    "ALTER TABLE queue_items ADD COLUMN added_by TEXT;",
    // Judge items are no longer made; drop those already in the queue (their brief files stay on disk).
    "DELETE FROM queue_items WHERE kind = 'judge';",
    // The judge's verdict on each open pull request at the head commit it read (queue.rs `judge_prs`); one row per
    // pull request, replaced when its head moves. `judged_at` is in Unix seconds.
    "CREATE TABLE pr_verdicts (
        folder TEXT NOT NULL,
        number INTEGER NOT NULL,
        head TEXT NOT NULL,
        yes INTEGER NOT NULL,
        reason TEXT NOT NULL,
        judged_at INTEGER NOT NULL,
        PRIMARY KEY (folder, number)
    );",
    // An item that waits for the night and empty queues before it starts (queue.rs `to_start`).
    "ALTER TABLE queue_items ADD COLUMN overnight INTEGER NOT NULL DEFAULT 0;",
    // The pull requests a `merged` item cleans up after, as a JSON list of `MergedPr`; NULL for items added before
    // one item could cover several (they cover `pr_number` only).
    "ALTER TABLE queue_items ADD COLUMN merged_prs TEXT;",
    // The queue's pause became one per project (queue.rs `paused`): a global pause carries over to every project.
    "INSERT INTO settings (key, value) SELECT 'queue_paused_projects', json_group_array(id) FROM projects
         WHERE EXISTS (SELECT 1 FROM settings WHERE key = 'queue_paused' AND value = '1') HAVING count(*) > 0;
     DELETE FROM settings WHERE key = 'queue_paused';",
    // Finished, failed and discarded items are archived, not deleted (`archive_queue_item`): `archived_at` is set, `state`
    // stays as it was at the end, `deleted` is 1 for an item the user discarded, and `mode` is the project's quality
    // mode (production or prototype) when it was archived. An archived row's state no longer changes.
    "ALTER TABLE queue_items ADD COLUMN archived_at TEXT;
    ALTER TABLE queue_items ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE queue_items ADD COLUMN mode TEXT;
    CREATE TRIGGER queue_items_archived BEFORE UPDATE OF state ON queue_items
        WHEN OLD.archived_at IS NOT NULL AND NEW.state IS NOT OLD.state BEGIN SELECT RAISE(IGNORE); END;",
    // Each item's touch points, for its times (`times`): `kind` is a state it entered, `created`, `archived`, `report`,
    // `asked`/`answered` (a question to the user), `conflict`/`conflict_cleared`, `checks_run` (detail: a JSON
    // `{head, started, finished, passed}`) or `action` (detail: what the user did). States are written by the triggers.
    "CREATE TABLE queue_events (item_id INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL, detail TEXT);
    CREATE INDEX queue_events_item ON queue_events (item_id, at);
    CREATE TRIGGER queue_events_created AFTER INSERT ON queue_items BEGIN
        INSERT INTO queue_events VALUES (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'created', NULL),
            (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NEW.state, NULL);
    END;
    CREATE TRIGGER queue_events_state AFTER UPDATE OF state ON queue_items WHEN NEW.state IS NOT OLD.state BEGIN
        INSERT INTO queue_events VALUES (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NEW.state, NULL);
    END;
    CREATE TRIGGER queue_events_archived AFTER UPDATE OF archived_at ON queue_items
        WHEN OLD.archived_at IS NULL AND NEW.archived_at IS NOT NULL BEGIN
        INSERT INTO queue_events VALUES (NEW.id, NEW.archived_at, 'archived', NULL);
    END;",
    // Items spawned by others (`set_spawn`): `parent_id` is the item that led to it, `group_id` the first item of the
    // chain (its own id for an item nothing spawned), `spawn_type` `before_pr` or `follow_up` (whether the parent had
    // opened its pull request yet), and `spawn_kind` proposed, cleanup, checks, conflict, change or merged.
    "ALTER TABLE queue_items ADD COLUMN group_id INTEGER;
    ALTER TABLE queue_items ADD COLUMN parent_id INTEGER;
    ALTER TABLE queue_items ADD COLUMN spawn_type TEXT;
    ALTER TABLE queue_items ADD COLUMN spawn_kind TEXT;
    UPDATE queue_items SET group_id = id;
    CREATE TRIGGER queue_items_group AFTER INSERT ON queue_items WHEN NEW.group_id IS NULL BEGIN
        UPDATE queue_items SET group_id = NEW.id WHERE id = NEW.id;
    END;",
    // What each session of an item used (`save_usage`): role triager, worker or conversation; `attempt` counts the
    // item's sessions in that role from 1, and `session` keeps a session's row one however often it is saved.
    "CREATE TABLE queue_usage (item_id INTEGER NOT NULL, role TEXT NOT NULL, attempt INTEGER NOT NULL, session TEXT NOT NULL,
        model TEXT, input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER NOT NULL, cache_write INTEGER NOT NULL,
        agent_secs REAL NOT NULL, UNIQUE (item_id, role, session));
    CREATE TABLE queue_tool_calls (item_id INTEGER NOT NULL, role TEXT NOT NULL, attempt INTEGER NOT NULL, tool TEXT NOT NULL,
        program TEXT NOT NULL, calls INTEGER NOT NULL);
    CREATE INDEX queue_tool_calls_item ON queue_tool_calls (item_id);",
    // The last pull request view fetched (`git::pull_request_diff`'s JSON as text), shown at once when the view opens.
    "CREATE TABLE pr_views (folder TEXT NOT NULL, number INTEGER NOT NULL, data TEXT NOT NULL, fetched_at TEXT NOT NULL,
        PRIMARY KEY (folder, number));",
    // Agents run as `claude -p` (agent.rs), by handle: where reading their outbox resumes, and the permission and
    // question requests already answered, so none shows twice.
    "CREATE TABLE agent_outboxes (handle TEXT PRIMARY KEY, offset INTEGER NOT NULL);
    CREATE TABLE agent_answered (handle TEXT NOT NULL, request_id TEXT NOT NULL, PRIMARY KEY (handle, request_id));",
    // How a worker or conversation runs now (`json` or `terminal`), and its JSON agent's folder name under
    // `agents/`, kept while it runs in a terminal so "Back to JSON" resumes the same agent.
    "ALTER TABLE queue_items ADD COLUMN agent_kind TEXT;
    ALTER TABLE queue_items ADD COLUMN agent_folder TEXT;",
    // The triager's short name for the item, which its branch is made from (queue.rs `free_branch`).
    "ALTER TABLE queue_items ADD COLUMN name TEXT;",
    // An agent, not the user, wrote the item's text: triage keeps its first line as the description (`finish_triage`).
    "ALTER TABLE queue_items ADD COLUMN agent_written INTEGER NOT NULL DEFAULT 0;",
];

const COLUMNS: &str = "id, name, archived, created_at, updated_at";

// ISO 8601 UTC with milliseconds, e.g. 2026-12-05T14:03:07.412Z.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";

/// Opens (creating if needed) the database at `path` and brings its schema up to date.
/// Pass ":memory:" for an in-memory database.
pub fn open(path: impl AsRef<Path>) -> Result<Connection, String> {
    let mut conn = Connection::open(path).map_err(err)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// Opens the app's existing database from outside the app (`harness queue add`), waiting up to 5 seconds for the
/// app's writes rather than failing with "database is locked".
pub fn open_existing(path: impl AsRef<Path>) -> Result<Connection, String> {
    let mut conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(err)?;
    conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(err)?;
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

/// In the sidebar order the user set by dragging; a new project goes first.
pub fn list_projects(conn: &Connection, include_archived: bool) -> Result<Vec<Project>, String> {
    let sql = format!(
        "SELECT {COLUMNS} FROM projects WHERE archived = 0 OR ?1
         ORDER BY position, rowid DESC"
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
        "INSERT INTO projects (id, name, archived, created_at, updated_at, position)
         VALUES (?1, ?2, 0, {NOW}, {NOW}, (SELECT COALESCE(MIN(position), 0) - 1 FROM projects)) RETURNING {COLUMNS}"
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

/// Saves the sidebar order: each id's position is its index in `ids`. Ids left out keep their positions.
pub fn reorder_projects(conn: &Connection, ids: &[String]) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    for (i, id) in ids.iter().enumerate() {
        tx.execute("UPDATE projects SET position = ?1 WHERE id = ?2", params![i as i64, id]).map_err(err)?;
    }
    tx.commit().map_err(err)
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

/// The settings key of a project's last view and unsent text, one JSON object (see save_project_state).
pub fn state_key(id: &str) -> String {
    format!("project_state:{id}")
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
    for table in ["project_sessions", "project_folders", "project_cloud_sessions", "project_files"] {
        tx.execute(&format!("DELETE FROM {table} WHERE project_id = ?1"), [id]).map_err(err)?;
    }
    // Queue items stay, archived as discarded, so their numbers are never given out again and their records stay whole.
    tx.execute(&format!("UPDATE queue_items SET archived_at = {NOW}, deleted = 1 WHERE project_id = ?1 AND archived_at IS NULL"), [id]).map_err(err)?;
    for key in [instructions_key(id), state_key(id), account_key(id), automatic_key(id), production_key(id)] {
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

/// Adds a file under the project's Important files; returns false if it was already there.
pub fn add_file(conn: &Connection, id: &str, path: &str) -> Result<bool, String> {
    conn.execute("INSERT OR IGNORE INTO project_files (project_id, path) VALUES (?1, ?2)", params![id, path])
        .map(|n| n == 1)
        .map_err(err)
}

/// Takes a file off the project's Important files, never touching it on disk; returns false if it was not there.
pub fn remove_file(conn: &Connection, id: &str, path: &str) -> Result<bool, String> {
    conn.execute("DELETE FROM project_files WHERE project_id = ?1 AND path = ?2", params![id, path])
        .map(|n| n == 1)
        .map_err(err)
}

/// Every file added under any project's Important files: the ones `files::read` may read besides its own list.
pub fn added_files(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT path FROM project_files").map_err(err)?;
    let paths = stmt.query_map([], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    Ok(paths)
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

/// Agent `handle`'s outbox offset and the ids of its requests already answered.
pub fn agent_state(conn: &Connection, handle: &str) -> Result<(u64, std::collections::HashSet<String>), String> {
    let offset: i64 = conn.query_row("SELECT offset FROM agent_outboxes WHERE handle = ?1", [handle], |r| r.get(0)).optional().map_err(err)?.unwrap_or(0);
    let mut stmt = conn.prepare("SELECT request_id FROM agent_answered WHERE handle = ?1").map_err(err)?;
    let answered = stmt.query_map([handle], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    Ok((offset as u64, answered))
}

pub fn set_agent_offset(conn: &Connection, handle: &str, offset: u64) -> Result<(), String> {
    conn.execute(
        "INSERT INTO agent_outboxes (handle, offset) VALUES (?1, ?2) ON CONFLICT (handle) DO UPDATE SET offset = ?2",
        params![handle, offset as i64],
    )
    .map(drop)
    .map_err(err)
}

pub fn agent_answered(conn: &Connection, handle: &str, request_id: &str) -> Result<(), String> {
    conn.execute("INSERT OR IGNORE INTO agent_answered (handle, request_id) VALUES (?1, ?2)", params![handle, request_id]).map(drop).map_err(err)
}

/// Starts agent `handle`'s record afresh at outbox offset `offset`, with nothing answered.
pub fn reset_agent(conn: &Connection, handle: &str, offset: u64) -> Result<(), String> {
    conn.execute("DELETE FROM agent_answered WHERE handle = ?1", [handle]).map_err(err)?;
    set_agent_offset(conn, handle, offset)
}

/// Deletes saved rules written for the Orchestrator older versions started, so `tmux::DEFAULT_RULES` applies.
// Kept: the releases before v0.95.0 are still downloadable, and one can update straight to the newest.
pub fn forget_orchestrator_rules(conn: &Connection) -> Result<(), String> {
    conn.execute("DELETE FROM settings WHERE key = 'rules' AND instr(value, 'You are the Orchestrator') > 0", [])
        .map(drop)
        .map_err(err)
}

/// Whether pull request `number`, read in `folder`, may merge without the user at head commit `head`, and why.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Verdict {
    pub folder: String,
    pub number: i64,
    pub head: String,
    pub yes: bool,
    pub reason: String,
    /// Seconds since the verdict.
    pub age: i64,
}

pub fn verdicts(conn: &Connection) -> Result<Vec<Verdict>, String> {
    let mut stmt = conn
        .prepare("SELECT folder, number, head, yes, reason, CAST(strftime('%s', 'now') AS INTEGER) - judged_at FROM pr_verdicts")
        .map_err(err)?;
    let rows = stmt
        .query_map([], |r| Ok(Verdict { folder: r.get(0)?, number: r.get(1)?, head: r.get(2)?, yes: r.get(3)?, reason: r.get(4)?, age: r.get(5)? }))
        .map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

/// Saves a verdict, replacing the pull request's last one.
pub fn save_verdict(conn: &Connection, folder: &str, number: i64, head: &str, yes: bool, reason: &str) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO pr_verdicts (folder, number, head, yes, reason, judged_at) VALUES (?1, ?2, ?3, ?4, ?5, CAST(strftime('%s', 'now') AS INTEGER))",
        params![folder, number, head, yes, reason],
    )
    .map(drop)
    .map_err(err)
}

pub fn delete_verdict(conn: &Connection, folder: &str, number: i64) -> Result<(), String> {
    conn.execute("DELETE FROM pr_verdicts WHERE folder = ?1 AND number = ?2", params![folder, number]).map(drop).map_err(err)
}

/// Saves a pull request view, replacing the last one saved for it.
pub fn save_pr_view(conn: &Connection, folder: &str, number: i64, data: &str) -> Result<(), String> {
    conn.execute(
        &format!("INSERT OR REPLACE INTO pr_views (folder, number, data, fetched_at) VALUES (?1, ?2, ?3, {NOW})"),
        params![folder, number, data],
    )
    .map(drop)
    .map_err(err)
}

pub fn pr_view(conn: &Connection, folder: &str, number: i64) -> Result<Option<String>, String> {
    conn.query_row("SELECT data FROM pr_views WHERE folder = ?1 AND number = ?2", params![folder, number], |r| r.get(0)).optional().map_err(err)
}

pub fn delete_pr_view(conn: &Connection, folder: &str, number: i64) -> Result<(), String> {
    conn.execute("DELETE FROM pr_views WHERE folder = ?1 AND number = ?2", params![folder, number]).map(drop).map_err(err)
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

/// One piece of work in a project's queue: the user's text and images, and the brief the triager wrote (queue.rs).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueueItem {
    pub id: i64,
    pub project_id: String,
    pub position: i64,
    /// `triaging`, `queued`, `hold` (changes being written), `failed` (the triager failed; `error` says why),
    /// `working` (a worker has it), `checks` (its pull request is open and its worker kept while the checks run),
    /// `work_failed` (its worker failed to start or died twice; `error` says why) or
    /// `stopped` (the user ended its worker), or `proposed` (a conversation proposed it; nothing happens until the user
    /// adds or discards it).
    pub state: String,
    pub text: String,
    pub images: Vec<String>,
    pub description: Option<String>,
    /// A persona's name, or empty for none.
    pub persona: Option<String>,
    pub model: Option<String>,
    pub model_reason: Option<String>,
    /// `paper cut`, `small`, `large` or `x-large`.
    pub size: Option<String>,
    /// The running items whose briefs change the same part of a file as this queued item's, worked out when the list
    /// is read (queue.rs `fill_overlaps`); never stored. The table's `overlaps` column is no longer used.
    pub overlaps: Vec<i64>,
    /// The change the user asked for, while the triager rewrites the brief.
    pub note: Option<String>,
    pub triager_session_id: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// While working: the worker's tmux pane, its Claude Code session, and the branch and working tree it was given.
    pub worker_pane: Option<String>,
    pub worker_session_id: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub attempts: i64,
    /// The report of a worker that stopped without finishing, while the triager rewrites the brief from it.
    pub worker_report: Option<String>,
    /// `merged`, `checks`, `conflict`, `change` or `deklonk` for an item Harness added for a pull request; None for the user's.
    pub kind: Option<String>,
    /// The item's pull request, from its worker's `done` report or the event that added it, and the folder `gh` reads
    /// it in.
    pub pr_number: Option<i64>,
    pub pr_url: Option<String>,
    pub pr_folder: Option<String>,
    /// The head commit whose failed checks were last sent to the worker, so each failure is sent once.
    pub checks_head: Option<String>,
    /// The failed checks a new worker is to fix, when the kept worker's pane had gone.
    pub pr_failure: Option<String>,
    /// `bug`, `feature` or `chore`, from the triager (always `chore` for an item a conversation added); None for items triaged before it said.
    pub category: Option<String>,
    /// The first line of the conversation that added the item without the user; None for every other item.
    pub added_by: Option<String>,
    /// Starts only in the night window and when no other item is waiting or running in any project (queue.rs `to_start`).
    pub overnight: bool,
    /// For a `merged` item, every pull request it cleans up after (queue.rs `add_finishing`); empty for other items
    /// and for `merged` items added before this, which cover `pr_number` only.
    pub merged_prs: Vec<MergedPr>,
    /// When the item left the queue (`archive_queue_item`); None while it is live.
    pub archived_at: Option<String>,
    /// Whether the user discarded it rather than it finishing or failing.
    pub deleted: bool,
    /// The project's quality mode when it was archived: production or prototype.
    pub mode: Option<String>,
    /// The first item of the chain that spawned this one (its own id if nothing did), the item that spawned it,
    /// whether before or after that item's pull request (`before_pr`, `follow_up`), and how (see `set_spawn`).
    pub group_id: Option<i64>,
    pub parent_id: Option<i64>,
    pub spawn_type: Option<String>,
    pub spawn_kind: Option<String>,
    /// `json` while its agent runs as `claude -p` (agent.rs), `terminal` while in tmux; None when nothing runs.
    pub agent_kind: Option<String>,
    /// Its JSON agent's folder name, also while it was handed to a terminal ("Back to JSON" resumes it).
    pub agent_folder: Option<String>,
    /// A name of three or four words from the triager, like "add per-day charts"; its branch is made from it.
    pub name: Option<String>,
    /// An agent wrote the item's text (a conversation, a worker, the orchestrator, or Harness for a pull request), so
    /// triage keeps it as the description.
    pub agent_written: bool,
    /// While triaging, the triager's newest step (`list_queue`); while a worker or conversation runs, its newest tool call's description (`list_all_queue`).
    pub step: Option<String>,
    /// While a worker or conversation runs, whether its agent is mid-turn, and whether its last turn asks the user
    /// something (`list_all_queue`).
    pub agent_working: bool,
    pub agent_asking: bool,
    /// Its unanswered AskUserQuestion, for the agent pane's question card (`list_all_queue`).
    pub agent_asked: Option<crate::sessions::Asked>,
    /// The tokens its context holds, from its last turn (`list_all_queue`).
    pub agent_tokens: Option<u64>,
    /// Seconds left before a newly briefed item may start (queue.rs `WAIT`); set by the `list_queue` command only.
    pub wait: Option<u64>,
    /// The live deklonk item this item's pull request waits for before it may merge (`list_all_queue`).
    pub deklonk: Option<i64>,
}

const QUEUE_COLUMNS: &str = "id, project_id, position, state, text, images, description, persona, model, model_reason, size, overlaps, note, triager_session_id, error, created_at, updated_at, worker_pane, worker_session_id, branch, worktree, attempts, worker_report, kind, pr_number, pr_url, pr_folder, checks_head, pr_failure, category, added_by, overnight, merged_prs, archived_at, deleted, mode, group_id, parent_id, spawn_type, spawn_kind, agent_kind, agent_folder, name, agent_written";

fn to_queue_item(r: &Row) -> rusqlite::Result<QueueItem> {
    let json = |i: usize| -> rusqlite::Result<String> { r.get(i) };
    Ok(QueueItem {
        id: r.get(0)?,
        project_id: r.get(1)?,
        position: r.get(2)?,
        state: r.get(3)?,
        text: r.get(4)?,
        images: serde_json::from_str(&json(5)?).unwrap_or_default(),
        description: r.get(6)?,
        persona: r.get(7)?,
        model: r.get(8)?,
        model_reason: r.get(9)?,
        size: r.get(10)?,
        overlaps: Vec::new(),
        note: r.get(12)?,
        triager_session_id: r.get(13)?,
        error: r.get(14)?,
        created_at: r.get(15)?,
        updated_at: r.get(16)?,
        worker_pane: r.get(17)?,
        worker_session_id: r.get(18)?,
        branch: r.get(19)?,
        worktree: r.get(20)?,
        attempts: r.get(21)?,
        worker_report: r.get(22)?,
        kind: r.get(23)?,
        pr_number: r.get(24)?,
        pr_url: r.get(25)?,
        pr_folder: r.get(26)?,
        checks_head: r.get(27)?,
        pr_failure: r.get(28)?,
        category: r.get(29)?,
        added_by: r.get(30)?,
        overnight: r.get(31)?,
        merged_prs: r.get::<_, Option<String>>(32)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        archived_at: r.get(33)?,
        deleted: r.get(34)?,
        mode: r.get(35)?,
        group_id: r.get(36)?,
        parent_id: r.get(37)?,
        spawn_type: r.get(38)?,
        spawn_kind: r.get(39)?,
        agent_kind: r.get(40)?,
        agent_folder: r.get(41)?,
        name: r.get(42)?,
        agent_written: r.get(43)?,
        step: None,
        agent_working: false,
        agent_asking: false,
        agent_asked: None,
        agent_tokens: None,
        wait: None,
        deklonk: None,
    })
}

/// A project's queue in order, without its conversations (`talking`), which are not queue work.
pub fn queue_items(conn: &Connection, project: &str) -> Result<Vec<QueueItem>, String> {
    let sql = format!("SELECT {QUEUE_COLUMNS} FROM queue_items WHERE project_id = ?1 AND state <> 'talking' AND archived_at IS NULL ORDER BY position");
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let items = stmt.query_map([project], to_queue_item).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    items
}

pub fn queue_item(conn: &Connection, id: i64) -> Result<QueueItem, String> {
    conn.query_row(&format!("SELECT {QUEUE_COLUMNS} FROM queue_items WHERE id = ?1 AND archived_at IS NULL"), [id], to_queue_item)
        .optional()
        .map_err(err)?
        .ok_or_else(|| "This item is no longer in the queue.".to_string())
}

/// Adds an item at the bottom of the project's queue, triaging under `triager_session_id`.
pub fn add_queue_item(conn: &Connection, project: &str, text: &str, images: &[String], triager_session_id: &str, agent_written: bool) -> Result<QueueItem, String> {
    let images = serde_json::to_string(images).map_err(|e| e.to_string())?;
    let sql = format!(
        "INSERT INTO queue_items (project_id, position, state, text, images, triager_session_id, agent_written, created_at, updated_at)
         VALUES (?1, (SELECT COALESCE(MAX(position), 0) + 1 FROM queue_items WHERE project_id = ?1), 'triaging', ?2, ?3, ?4, ?5, {NOW}, {NOW})
         RETURNING {QUEUE_COLUMNS}"
    );
    conn.query_row(&sql, params![project, text, images, triager_session_id, agent_written], to_queue_item).map_err(err)
}

/// Adds an item a conversation proposed, at the bottom of the project's queue: state `proposed`, which nothing starts
/// until the user confirms it (`confirm_queue_item`). Returns its number.
pub fn add_proposed_queue_item(conn: &Connection, project: &str, text: &str) -> Result<i64, String> {
    conn.query_row(
        &format!(
            "INSERT INTO queue_items (project_id, position, state, text, images, agent_written, created_at, updated_at)
             VALUES (?1, (SELECT COALESCE(MAX(position), 0) + 1 FROM queue_items WHERE project_id = ?1), 'proposed', ?2, '[]', 1, {NOW}, {NOW})
             RETURNING id"
        ),
        params![project, text],
        |r| r.get(0),
    )
    .map_err(err)
}

/// The conversation running in tmux pane `pane`, if one does: its project, the model Harness started it on, and its
/// first line.
pub fn talking_conversation(conn: &Connection, pane: &str) -> Result<Option<(String, Option<String>, String)>, String> {
    conn.query_row("SELECT project_id, model, text FROM queue_items WHERE state = 'talking' AND worker_pane = ?1 AND archived_at IS NULL", [pane], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?.lines().next().unwrap_or("").chars().take(120).collect()))
    })
    .optional()
    .map_err(err)
}

/// The conversation or queue worker running in tmux pane `pane`, if one does: its project, the model Harness started
/// it on, and its first line. For `harness queue cleanup` only; `harness queue add` stays with `talking_conversation`.
pub fn cleanup_caller(conn: &Connection, pane: &str) -> Result<Option<(String, Option<String>, String)>, String> {
    conn.query_row("SELECT project_id, model, text FROM queue_items WHERE state IN ('talking', 'working') AND worker_pane = ?1 AND archived_at IS NULL", [pane], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?.lines().next().unwrap_or("").chars().take(120).collect()))
    })
    .optional()
    .map_err(err)
}

/// Adds a cleanup item a conversation or a queue worker queued without the user, at the bottom of the project's queue: a chore, Triaging
/// with no triager yet, which the app's queue loop starts (queue.rs `step`). Returns its number.
pub fn add_cleanup_item(conn: &Connection, project: &str, text: &str, added_by: &str) -> Result<i64, String> {
    conn.query_row(
        &format!(
            "INSERT INTO queue_items (project_id, position, state, text, images, category, added_by, agent_written, created_at, updated_at)
             VALUES (?1, (SELECT COALESCE(MAX(position), 0) + 1 FROM queue_items WHERE project_id = ?1), 'triaging', ?2, '[]', 'chore', ?3, 1, {NOW}, {NOW})
             RETURNING id"
        ),
        params![project, text, added_by],
        |r| r.get(0),
    )
    .map_err(err)
}

/// Items in Triaging with no triager: cleanup items a conversation added while the app could not start one.
pub fn untriaged(conn: &Connection) -> Result<Vec<i64>, String> {
    let mut stmt = conn.prepare("SELECT id FROM queue_items WHERE state = 'triaging' AND triager_session_id IS NULL AND archived_at IS NULL ORDER BY id").map_err(err)?;
    let ids = stmt.query_map([], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    ids
}

/// Moves a proposed item to Triaging under `triager_session_id`; refused for an item in any other state.
pub fn confirm_proposed(conn: &Connection, id: i64, triager_session_id: &str) -> Result<(), String> {
    let n = conn
        .execute(
            &format!("UPDATE queue_items SET state = 'triaging', triager_session_id = ?2, error = NULL, updated_at = {NOW} WHERE id = ?1 AND state = 'proposed'"),
            params![id, triager_session_id],
        )
        .map_err(err)?;
    if n == 0 {
        return Err("This item is no longer waiting to be added.".into());
    }
    Ok(())
}

/// Adds a conversation: a row of kind `conversation`, in state `talking`, outside the queue and its limit.
pub fn add_conversation(conn: &Connection, project: &str, text: &str, images: &[String], persona: &str) -> Result<QueueItem, String> {
    let images = serde_json::to_string(images).map_err(|e| e.to_string())?;
    let sql = format!(
        "INSERT INTO queue_items (project_id, position, state, kind, text, images, persona, created_at, updated_at)
         VALUES (?1, (SELECT COALESCE(MAX(position), 0) + 1 FROM queue_items WHERE project_id = ?1), 'talking', 'conversation', ?2, ?3, ?4, {NOW}, {NOW})
         RETURNING {QUEUE_COLUMNS}"
    );
    conn.query_row(&sql, params![project, text, images, persona], to_queue_item).map_err(err)
}

/// Records the pane and session a conversation runs in; false when the conversation has ended meanwhile.
pub fn set_talking(conn: &Connection, id: i64, pane: &str, session_id: &str, model: &str) -> Result<bool, String> {
    let n = conn
        .execute(
            &format!("UPDATE queue_items SET worker_pane = ?2, worker_session_id = ?3, model = ?4, agent_kind = CASE WHEN ?2 LIKE 'json:%' THEN 'json' ELSE 'terminal' END,
                    agent_folder = CASE WHEN ?2 LIKE 'json:%' THEN substr(?2, 6) END, updated_at = {NOW} WHERE id = ?1 AND state = 'talking'"),
            params![id, pane, session_id, model],
        )
        .map_err(err)?;
    Ok(n > 0)
}

/// Archives an item: it leaves the queue but keeps its row, with the time, `deleted` (the user discarded it), and
/// the project's quality mode. Item numbers are therefore never reused. Does nothing to an item already archived.
pub fn archive_queue_item(conn: &Connection, id: i64, deleted: bool) -> Result<(), String> {
    conn.execute(
        &format!(
            "UPDATE queue_items SET archived_at = {NOW}, deleted = ?2, updated_at = {NOW},
                mode = CASE WHEN (SELECT value FROM settings WHERE key = 'project_production:' || project_id) = '1'
                    THEN 'production' ELSE 'prototype' END
             WHERE id = ?1 AND archived_at IS NULL"
        ),
        params![id, deleted],
    )
    .map(|_| ())
    .map_err(err)
}

/// An archived item with the times worked out from its events.
#[derive(Serialize)]
pub struct Archived {
    #[serde(flatten)]
    pub item: QueueItem,
    pub times: Times,
    /// On a group's first item: how many items the group spawned, by spawn type (`before_pr`, `follow_up`).
    pub spawned: std::collections::BTreeMap<String, i64>,
    pub usage: ItemUsage,
}

/// A project's archived items and conversations, newest first; discarded ones only with `deleted`.
pub fn archived_queue_items(conn: &Connection, project: &str, deleted: bool) -> Result<Vec<Archived>, String> {
    let sql = format!(
        "SELECT {QUEUE_COLUMNS} FROM queue_items WHERE project_id = ?1 AND archived_at IS NOT NULL AND (?2 OR deleted = 0)
         ORDER BY archived_at DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let items: Vec<QueueItem> = stmt.query_map(params![project, deleted], to_queue_item).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    let mut events = conn
        .prepare(
            "SELECT kind, detail, unixepoch(at, 'subsec'),
                CASE WHEN kind = 'checks_run' THEN unixepoch(json_extract(detail, '$.started')) END,
                CASE WHEN kind = 'checks_run' THEN unixepoch(json_extract(detail, '$.finished')) END
             FROM queue_events WHERE item_id = ?1 ORDER BY at, rowid",
        )
        .map_err(err)?;
    let now: f64 = conn.query_row("SELECT unixepoch('now', 'subsec')", [], |r| r.get(0)).map_err(err)?;
    let counts = spawn_counts(conn, project)?;
    items
        .into_iter()
        .map(|item| {
            let list: Vec<Event> = events.query_map([item.id], |r| Ok(Event { kind: r.get(0)?, detail: r.get(1)?, at: r.get(2)?, started: r.get(3)?, finished: r.get(4)? })).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
            let spawned = counts.iter().filter(|(g, ..)| Some(*g) == item.group_id && *g == item.id).map(|(_, t, n)| (t.clone(), *n)).collect();
            Ok(Archived { times: times(&list, now), spawned, usage: item_usage(conn, item.id)?, item })
        })
        .collect()
}

/// Records a touch point on item `id`; see the `queue_events` table.
pub fn add_event(conn: &Connection, id: i64, kind: &str, detail: Option<&str>) -> Result<(), String> {
    conn.execute(&format!("INSERT INTO queue_events VALUES (?1, {NOW}, ?2, ?3)"), params![id, kind, detail]).map(|_| ()).map_err(err)
}

/// The newest of item `id`'s events whose kind is one of `kinds`.
pub fn last_event(conn: &Connection, id: i64, kinds: &[&str]) -> Result<Option<String>, String> {
    let kinds = serde_json::to_string(kinds).map_err(|e| e.to_string())?;
    conn.query_row(
        "SELECT kind FROM queue_events WHERE item_id = ?1 AND kind IN (SELECT value FROM json_each(?2)) ORDER BY at DESC, rowid DESC LIMIT 1",
        params![id, kinds],
        |r| r.get(0),
    )
    .optional()
    .map_err(err)
}

/// Saves what session `session` of item `id`, in `role` (triager, worker or conversation), used so far, over what an
/// earlier save of it recorded.
pub fn save_usage(conn: &Connection, id: i64, role: &str, session: &str, u: &crate::sessions::Usage) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    let attempt: i64 = tx
        .query_row(
            "SELECT COALESCE((SELECT attempt FROM queue_usage WHERE item_id = ?1 AND role = ?2 AND session = ?3),
                (SELECT COUNT(*) + 1 FROM queue_usage WHERE item_id = ?1 AND role = ?2))",
            params![id, role, session],
            |r| r.get(0),
        )
        .map_err(err)?;
    let [input, output, cache_read, cache_write] = u.tokens.map(|t| t as i64);
    tx.execute(
        "INSERT OR REPLACE INTO queue_usage VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![id, role, attempt, session, u.model, input, output, cache_read, cache_write, u.agent_secs],
    )
    .map_err(err)?;
    tx.execute("DELETE FROM queue_tool_calls WHERE item_id = ?1 AND role = ?2 AND attempt = ?3", params![id, role, attempt]).map_err(err)?;
    for ((tool, program), calls) in &u.tools {
        tx.execute("INSERT INTO queue_tool_calls VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![id, role, attempt, tool, program, calls]).map_err(err)?;
    }
    tx.commit().map_err(err)
}

/// An item's usage summed over its sessions; `models` lists each model it ran on once.
#[derive(Serialize, Default)]
pub struct ItemUsage {
    pub models: Vec<String>,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub agent_secs: f64,
    pub sessions: i64,
}

fn item_usage(conn: &Connection, id: i64) -> Result<ItemUsage, String> {
    conn.query_row(
        "SELECT COALESCE(json_group_array(DISTINCT model) FILTER (WHERE model IS NOT NULL), '[]'), TOTAL(input), TOTAL(output),
            TOTAL(cache_read), TOTAL(cache_write), TOTAL(agent_secs), COUNT(*) FROM queue_usage WHERE item_id = ?1",
        [id],
        |r| {
            Ok(ItemUsage {
                models: serde_json::from_str(&r.get::<_, String>(0)?).unwrap_or_default(),
                input: r.get::<_, f64>(1)? as i64,
                output: r.get::<_, f64>(2)? as i64,
                cache_read: r.get::<_, f64>(3)? as i64,
                cache_write: r.get::<_, f64>(4)? as i64,
                agent_secs: r.get(5)?,
                sessions: r.get(6)?,
            })
        },
    )
    .map_err(err)
}

/// One row of the tool-frequency table: a tool (and, for Bash, the program), its calls, and on how many items.
#[derive(Serialize, Debug, PartialEq)]
pub struct ToolCount {
    pub tool: String,
    pub program: String,
    pub calls: i64,
    pub items: i64,
}

/// Tool calls by the project's archived items, most called first; `mode`, `model` (of the session that made them) and
/// the archive dates `from` and `to` (`YYYY-MM-DD`, inclusive) narrow it when given.
pub fn tool_counts(conn: &Connection, project: &str, mode: Option<&str>, model: Option<&str>, from: Option<&str>, to: Option<&str>) -> Result<Vec<ToolCount>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT t.tool, t.program, SUM(t.calls), COUNT(DISTINCT t.item_id)
             FROM queue_tool_calls t
             JOIN queue_items i ON i.id = t.item_id
             LEFT JOIN queue_usage u ON u.item_id = t.item_id AND u.role = t.role AND u.attempt = t.attempt
             WHERE i.project_id = ?1 AND i.archived_at IS NOT NULL AND i.deleted = 0
               AND (?2 IS NULL OR i.mode = ?2) AND (?3 IS NULL OR u.model = ?3)
               AND (?4 IS NULL OR date(i.archived_at) >= ?4) AND (?5 IS NULL OR date(i.archived_at) <= ?5)
             GROUP BY t.tool, t.program ORDER BY SUM(t.calls) DESC, t.tool, t.program",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![project, mode, model, from, to], |r| Ok(ToolCount { tool: r.get(0)?, program: r.get(1)?, calls: r.get(2)?, items: r.get(3)? }))
        .map_err(err)?
        .collect::<Result<_, _>>()
        .map_err(err);
    rows
}

/// What the Metrics pane narrows a project's archive by; each is ignored when None. `from` and `to` are archive dates
/// (`YYYY-MM-DD`, inclusive), `mode` production or prototype, `model` a model one of the item's sessions ran on, and
/// `kind` `items` or `conversations`.
#[derive(Deserialize, Default)]
pub struct MetricFilters {
    pub from: Option<String>,
    pub to: Option<String>,
    pub mode: Option<String>,
    pub model: Option<String>,
    pub kind: Option<String>,
}

/// The archived items the filters keep (`sel`), and of those the ones not discarded (`kept`), which the figures cover.
const METRIC_SEL: &str = "WITH sel AS (SELECT i.id, i.deleted, i.kind FROM queue_items i
        WHERE i.project_id = :project AND i.archived_at IS NOT NULL
          AND (:from IS NULL OR date(i.archived_at) >= :from) AND (:to IS NULL OR date(i.archived_at) <= :to)
          AND (:mode IS NULL OR i.mode = :mode)
          AND (:model IS NULL OR EXISTS (SELECT 1 FROM queue_usage u WHERE u.item_id = i.id AND u.model = :model))
          AND (:kind IS NULL OR (i.kind IS 'conversation') = (:kind = 'conversations'))),
    kept AS (SELECT id FROM sel WHERE deleted = 0) ";

/// Runs `sql` after `METRIC_SEL` with the filters bound, and `:arg` when given.
fn metric_rows<T>(conn: &Connection, project: &str, f: &MetricFilters, sql: &str, arg: Option<&str>, map: impl FnMut(&Row) -> rusqlite::Result<T>) -> Result<Vec<T>, String> {
    let mut stmt = conn.prepare(&format!("{METRIC_SEL}{sql}")).map_err(err)?;
    let mut p: Vec<(&str, &dyn rusqlite::ToSql)> = vec![(":project", &project), (":from", &f.from), (":to", &f.to), (":mode", &f.mode), (":model", &f.model), (":kind", &f.kind)];
    if let Some(a) = &arg {
        p.push((":arg", a));
    }
    let rows = stmt.query_map(p.as_slice(), map).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    rows
}

/// One model's tokens over the figures' items.
#[derive(Serialize, Debug, PartialEq)]
pub struct ModelTokens {
    pub model: String,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

/// A user action on the items, by kind: how many times, and on how many items.
#[derive(Serialize, Debug, PartialEq)]
pub struct TouchCount {
    pub kind: String,
    pub count: i64,
    pub items: i64,
}

/// A project's archive in figures (`project_metrics`). Every figure but `discarded` covers the `items` items and
/// conversations kept by the filters and not discarded; averages are a figure over `items`.
#[derive(Serialize, Default, Debug)]
pub struct Metrics {
    pub items: i64,
    pub finished: i64,
    pub discarded: i64,
    pub conversations: i64,
    /// Seconds summed over the items, by figure (`time_figures`).
    pub times: std::collections::BTreeMap<String, f64>,
    pub touches: Vec<TouchCount>,
    pub tokens: Vec<ModelTokens>,
    pub tools: Vec<ToolCount>,
    /// Items spawned, by spawn type (`before_pr`, `follow_up`).
    pub spawned: std::collections::BTreeMap<String, i64>,
    /// Every model the project's archived sessions ran on, for the model filter.
    pub models: Vec<String>,
    /// The figures by archive day, every day from the first to the last.
    pub daily: Vec<DayFigures>,
}

/// One archive day (`YYYY-MM-DD`, UTC): items finished, and their average seconds through the queue and in GitHub Actions.
#[derive(Serialize, Default, Debug, PartialEq)]
pub struct DayFigures {
    pub day: String,
    pub finished: i64,
    pub queued: f64,
    pub checks: f64,
}

/// The archive day (`YYYY-MM-DD`) of an item, from `archived_at` as `NOW` writes it.
fn archive_day(a: &Archived) -> &str {
    a.item.archived_at.as_deref().map_or("", |t| t.get(..10).unwrap_or(t))
}

/// `kept`'s finished items by archive day, with the days between that have none as zeros.
fn daily_figures(conn: &Connection, kept: &[Archived]) -> Result<Vec<DayFigures>, String> {
    let mut days: std::collections::BTreeMap<String, DayFigures> = std::collections::BTreeMap::new();
    for a in kept.iter().filter(|a| a.item.kind.as_deref() != Some("conversation")) {
        let d = days.entry(archive_day(a).into()).or_default();
        d.finished += 1;
        d.queued += a.times.queued;
        d.checks += a.times.checks;
    }
    let (Some(first), Some(last)) = (days.keys().next().cloned(), days.keys().next_back().cloned()) else { return Ok(vec![]) };
    let mut stmt = conn.prepare("WITH RECURSIVE d(day) AS (SELECT ?1 UNION ALL SELECT date(day, '+1 day') FROM d WHERE day < ?2) SELECT day FROM d").map_err(err)?;
    let all: Vec<String> = stmt.query_map([&first, &last], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    Ok(all
        .into_iter()
        .map(|day| {
            let d = days.remove(&day).unwrap_or_default();
            let avg = |sum: f64| if d.finished > 0 { sum / d.finished as f64 } else { 0.0 };
            DayFigures { queued: avg(d.queued), checks: avg(d.checks), finished: d.finished, day }
        })
        .collect())
}

/// An archived item's times by figure: through the queue, working, total, agent, waiting for the user, questions
/// answered, GitHub Actions, resolving conflicts.
fn time_figures(a: &Archived) -> [(&'static str, f64); 8] {
    let t = &a.times;
    [
        ("queued", t.queued),
        ("working", t.working),
        ("total", t.total),
        ("agent", a.usage.agent_secs),
        ("waiting", t.waiting),
        ("questions", t.questions.iter().sum()),
        ("checks", t.checks),
        ("conflict", t.conflict),
    ]
}

/// The archived items the filters keep and not discarded, with their times.
fn kept_items(conn: &Connection, project: &str, f: &MetricFilters) -> Result<Vec<Archived>, String> {
    let ids: std::collections::HashSet<i64> = metric_rows(conn, project, f, "SELECT id FROM kept", None, |r| r.get(0))?.into_iter().collect();
    Ok(archived_queue_items(conn, project, false)?.into_iter().filter(|a| ids.contains(&a.item.id)).collect())
}

/// The project's archived items in figures, narrowed by `f`. Times come from each item's events (`times`), which SQL
/// cannot add up; the rest is counted in SQL.
pub fn project_metrics(conn: &Connection, project: &str, f: &MetricFilters) -> Result<Metrics, String> {
    let mut m = Metrics::default();
    let kept = kept_items(conn, project, f)?;
    m.items = kept.len() as i64;
    for a in &kept {
        for (k, v) in time_figures(a) {
            *m.times.entry(k.into()).or_default() += v;
        }
    }
    m.daily = daily_figures(conn, &kept)?;
    (m.finished, m.discarded, m.conversations) = metric_rows(
        conn,
        project,
        f,
        "SELECT COALESCE(SUM(deleted = 0 AND kind IS NOT 'conversation'), 0), COALESCE(SUM(deleted = 1), 0),
            COALESCE(SUM(deleted = 0 AND kind IS 'conversation'), 0) FROM sel",
        None,
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?[0];
    m.touches = metric_rows(
        conn,
        project,
        f,
        "SELECT COALESCE(detail, ''), COUNT(*), COUNT(DISTINCT item_id) FROM queue_events JOIN kept ON kept.id = item_id
         WHERE kind = 'action' GROUP BY detail ORDER BY COUNT(*) DESC, detail",
        None,
        |r| Ok(TouchCount { kind: r.get(0)?, count: r.get(1)?, items: r.get(2)? }),
    )?;
    m.tokens = metric_rows(
        conn,
        project,
        f,
        "SELECT COALESCE(model, ''), SUM(input), SUM(output), SUM(cache_read), SUM(cache_write) FROM queue_usage JOIN kept ON kept.id = item_id
         WHERE :model IS NULL OR model = :model GROUP BY model ORDER BY SUM(output) DESC, model",
        None,
        |r| Ok(ModelTokens { model: r.get(0)?, input: r.get(1)?, output: r.get(2)?, cache_read: r.get(3)?, cache_write: r.get(4)? }),
    )?;
    m.tools = metric_rows(
        conn,
        project,
        f,
        "SELECT t.tool, t.program, SUM(t.calls), COUNT(DISTINCT t.item_id) FROM queue_tool_calls t JOIN kept ON kept.id = t.item_id
         LEFT JOIN queue_usage u ON u.item_id = t.item_id AND u.role = t.role AND u.attempt = t.attempt
         WHERE :model IS NULL OR u.model = :model
         GROUP BY t.tool, t.program ORDER BY SUM(t.calls) DESC, t.tool, t.program",
        None,
        |r| Ok(ToolCount { tool: r.get(0)?, program: r.get(1)?, calls: r.get(2)?, items: r.get(3)? }),
    )?;
    m.spawned = metric_rows(
        conn,
        project,
        f,
        "SELECT spawn_type, COUNT(*) FROM queue_items JOIN kept USING (id) WHERE parent_id IS NOT NULL AND spawn_type IS NOT NULL GROUP BY spawn_type",
        None,
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?
    .into_iter()
    .collect();
    let mut stmt = conn
        .prepare("SELECT DISTINCT u.model FROM queue_usage u JOIN queue_items i ON i.id = u.item_id WHERE i.project_id = ?1 AND i.archived_at IS NOT NULL AND u.model IS NOT NULL ORDER BY u.model")
        .map_err(err)?;
    m.models = stmt.query_map([project], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    Ok(m)
}

/// The archived items behind one figure of `project_metrics`, newest first: `finished`, `discarded`, `conversations`,
/// `time:<figure>` (the items it is not zero for), `day:<YYYY-MM-DD>` (the items finished that day), `touch:<kind>`, `model:<model>`, `tool:<tool>:<program>` or
/// `spawned:<spawn type>`.
pub fn metric_items(conn: &Connection, project: &str, f: &MetricFilters, figure: &str) -> Result<Vec<Archived>, String> {
    let (kind, arg) = figure.split_once(':').unwrap_or((figure, ""));
    if kind == "time" {
        return Ok(kept_items(conn, project, f)?.into_iter().filter(|a| time_figures(a).iter().any(|(k, v)| *k == arg && *v > 0.0)).collect());
    }
    if kind == "day" {
        let finished = |a: &Archived| a.item.kind.as_deref() != Some("conversation") && archive_day(a) == arg;
        return Ok(kept_items(conn, project, f)?.into_iter().filter(finished).collect());
    }
    let sql = match kind {
        "finished" => "SELECT id FROM sel WHERE deleted = 0 AND kind IS NOT 'conversation'",
        "discarded" => "SELECT id FROM sel WHERE deleted = 1",
        "conversations" => "SELECT id FROM sel WHERE deleted = 0 AND kind IS 'conversation'",
        "touch" => "SELECT item_id FROM queue_events JOIN kept ON kept.id = item_id WHERE kind = 'action' AND COALESCE(detail, '') = :arg",
        "model" => "SELECT item_id FROM queue_usage JOIN kept ON kept.id = item_id WHERE COALESCE(model, '') = :arg",
        "tool" => {
            "SELECT t.item_id FROM queue_tool_calls t JOIN kept ON kept.id = t.item_id
             LEFT JOIN queue_usage u ON u.item_id = t.item_id AND u.role = t.role AND u.attempt = t.attempt
             WHERE t.tool || ':' || t.program = :arg AND (:model IS NULL OR u.model = :model)"
        }
        "spawned" => "SELECT id FROM queue_items JOIN kept USING (id) WHERE spawn_type = :arg",
        _ => return Err(format!("No such figure: {figure}")),
    };
    let ids: std::collections::HashSet<i64> = metric_rows(conn, project, f, sql, sql.contains(":arg").then_some(arg), |r| r.get(0))?.into_iter().collect();
    Ok(archived_queue_items(conn, project, true)?.into_iter().filter(|a| ids.contains(&a.item.id)).collect())
}

/// The live item or conversation running in tmux pane `pane`, if one does.
pub fn pane_item(conn: &Connection, pane: &str) -> Result<Option<i64>, String> {
    conn.query_row("SELECT id FROM queue_items WHERE worker_pane = ?1 AND archived_at IS NULL", [pane], |r| r.get(0)).optional().map_err(err)
}

/// Records what the user did to the live item in tmux pane `pane`, if one runs there.
pub fn pane_action(conn: &Connection, pane: &str, action: &str) -> Result<(), String> {
    pane_item(conn, pane)?.map_or(Ok(()), |id| add_event(conn, id, "action", Some(action)))
}

/// Marks item `id` as spawned by item `parent` (`kind`: proposed, cleanup, checks, conflict, change or merged): it
/// joins the parent's group, as a follow-up if the parent had opened its pull request, else as before it.
pub fn set_spawn(conn: &Connection, id: i64, parent: i64, kind: &str) -> Result<(), String> {
    conn.execute(
        "UPDATE queue_items SET parent_id = p.id, group_id = p.group_id, spawn_kind = ?3,
            spawn_type = CASE WHEN p.pr_number IS NULL THEN 'before_pr' ELSE 'follow_up' END
         FROM (SELECT id, group_id, pr_number FROM queue_items WHERE id = ?2) AS p WHERE queue_items.id = ?1 AND ?1 <> ?2",
        params![id, parent, kind],
    )
    .map(|_| ())
    .map_err(err)
}

/// How many items each of the project's groups spawned, by spawn type: `(group_id, spawn_type, count)`.
pub fn spawn_counts(conn: &Connection, project: &str) -> Result<Vec<(i64, String, i64)>, String> {
    let mut stmt = conn
        .prepare("SELECT group_id, spawn_type, COUNT(*) FROM queue_items WHERE project_id = ?1 AND parent_id IS NOT NULL GROUP BY group_id, spawn_type")
        .map_err(err)?;
    let rows = stmt.query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    rows
}

/// The first item that opened pull request `number` in `folder`, archived or not.
pub fn item_for_pr(conn: &Connection, folder: &str, number: i64) -> Result<Option<i64>, String> {
    conn.query_row("SELECT MIN(id) FROM queue_items WHERE pr_folder = ?1 AND pr_number = ?2", params![folder, number], |r| r.get(0)).map_err(err)
}

/// The working trees items other than `id` recorded for pull request `number` in `folder` or its branch `branch`,
/// archived ones too, newest first.
pub fn pr_worktrees(conn: &Connection, folder: &str, number: i64, branch: &str, id: i64) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT worktree FROM queue_items WHERE pr_folder = ?1 AND (pr_number = ?2 OR branch = ?3) AND id <> ?4 AND worktree IS NOT NULL ORDER BY id DESC")
        .map_err(err)?;
    let trees = stmt.query_map(params![folder, number, branch, id], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    trees
}

/// The `deklonk` item spawned by item `id` (queue.rs `add_finishing`), only a live one when `live`: while there is a
/// live one, `id`'s pull request waits for it.
pub fn deklonk_of(conn: &Connection, id: i64, live: bool) -> Result<Option<i64>, String> {
    conn.query_row(
        "SELECT MIN(id) FROM queue_items WHERE kind = 'deklonk' AND parent_id = ?1 AND (?2 = 0 OR archived_at IS NULL)",
        params![id, live],
        |r| r.get(0),
    )
    .map_err(err)
}

/// Whether item `id` has recorded the checks run on head commit `head`.
pub fn has_checks_run(conn: &Connection, id: i64, head: &str) -> Result<bool, String> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM queue_events WHERE item_id = ?1 AND kind = 'checks_run' AND json_extract(detail, '$.head') = ?2)",
        params![id, head],
        |r| r.get(0),
    )
    .map_err(err)
}

/// One row of `queue_events`, with its times in Unix seconds; `started` and `finished` for a `checks_run` only.
pub struct Event {
    pub kind: String,
    pub detail: Option<String>,
    pub at: f64,
    pub started: Option<f64>,
    pub finished: Option<f64>,
}

/// An item's times in seconds, and how often the user touched it, worked out from its events (`times`).
#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Times {
    /// Created to archived (or now).
    pub total: f64,
    /// In the queue, waiting for a worker.
    pub queued: f64,
    /// A worker running, summed over its attempts.
    pub working: f64,
    /// Waiting for the user: proposed, on hold, failed or stopped, and each question until it was answered.
    pub waiting: f64,
    /// The pull request in conflict with its base until the conflict cleared.
    pub conflict: f64,
    /// Each question to the user, until answered.
    pub questions: Vec<f64>,
    /// GitHub Actions: each run's first start to last finish, summed; how many runs, and how many failed.
    pub checks: f64,
    pub checks_runs: i64,
    pub checks_failed: i64,
    /// From a failed run's finish to the next run's start: the time spent fixing it.
    pub fixing: f64,
    /// The user's actions on the item, by kind (add, answer, message, restart, stop, merge, discard, ...).
    pub touches: std::collections::BTreeMap<String, i64>,
}

/// Adds `span` seconds spent in `state` to the figure it counts toward.
fn add_span(t: &mut Times, state: Option<&str>, span: f64) {
    match state {
        Some("queued") => t.queued += span,
        Some("working") => t.working += span,
        Some("proposed" | "hold" | "failed" | "work_failed" | "stopped") => t.waiting += span,
        _ => {}
    }
}

/// Works out an item's `Times` from its events in time order; spans still open end at `now`.
pub fn times(events: &[Event], now: f64) -> Times {
    let mut t = Times::default();
    let end = events.iter().find(|e| e.kind == "archived").map_or(now, |e| e.at);
    t.total = end - events.first().map_or(end, |e| e.at);
    let (mut state, mut since) = (None::<&str>, 0.0);
    let (mut asked, mut conflict, mut failed_at) = (None, None, None::<f64>);
    for e in events {
        match e.kind.as_str() {
            "created" | "report" => {}
            "asked" => asked = asked.or(Some(e.at)),
            "answered" => {
                if let Some(a) = asked.take() {
                    t.questions.push(e.at - a);
                }
            }
            "conflict" => conflict = conflict.or(Some(e.at)),
            "conflict_cleared" => t.conflict += conflict.take().map_or(0.0, |c| e.at - c),
            "checks_run" => {
                let (Some(a), Some(b)) = (e.started, e.finished) else { continue };
                t.checks += b - a;
                t.checks_runs += 1;
                t.fixing += failed_at.take().map_or(0.0, |f| (a - f).max(0.0));
                let passed = e.detail.as_deref().and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok()).is_some_and(|d| d["passed"] == true);
                if !passed {
                    t.checks_failed += 1;
                    failed_at = Some(b);
                }
            }
            "action" => *t.touches.entry(e.detail.clone().unwrap_or_default()).or_default() += 1,
            // A state entered, or the item archived: the state it leaves gets its span.
            kind if e.at <= end => {
                add_span(&mut t, state, e.at - since);
                (state, since) = (if kind == "archived" { None } else { Some(kind) }, e.at);
            }
            _ => {}
        }
    }
    add_span(&mut t, state, end - since);
    // A question or conflict still open when the item ended counts up to its end.
    t.questions.extend(asked.map(|a| end - a));
    t.conflict += conflict.map_or(0.0, |c| end - c);
    t.waiting += t.questions.iter().sum::<f64>();
    t
}

/// Sets the state and clears the error; `queued` from `hold` only, so a Cancel never undoes a triager's run.
pub fn set_queue_state(conn: &Connection, id: i64, state: &str) -> Result<(), String> {
    let from = if state == "queued" { "hold" } else { "queued" };
    conn.execute(&format!("UPDATE queue_items SET state = ?2, error = NULL, updated_at = {NOW} WHERE id = ?1 AND state = ?3"), params![id, state, from])
        .map(|_| ())
        .map_err(err)
}

/// Moves a queued or held item to the bottom of `project`'s queue, on hold; refused once a worker has taken it.
pub fn move_queue_item_to_project(conn: &Connection, id: i64, project: &str) -> Result<(), String> {
    let n = conn
        .execute(
            &format!(
                "UPDATE queue_items SET project_id = ?2, position = (SELECT COALESCE(MAX(position), 0) + 1 FROM queue_items WHERE project_id = ?2),
                    state = 'hold', error = NULL, updated_at = {NOW} WHERE id = ?1 AND state IN ('queued', 'hold')"
            ),
            params![id, project],
        )
        .map_err(err)?;
    if n == 0 {
        return Err("This item can no longer be moved.".into());
    }
    Ok(())
}

/// Starts a triager run on the item: Triaging under `triager_session_id`, with the change asked for (None for a first brief,
/// or to keep the note of a run being retried).
pub fn start_triage(conn: &Connection, id: i64, triager_session_id: &str, note: Option<&str>) -> Result<(), String> {
    conn.execute(
        &format!("UPDATE queue_items SET state = 'triaging', triager_session_id = ?2, note = COALESCE(?3, note), error = NULL, updated_at = {NOW} WHERE id = ?1"),
        params![id, triager_session_id, note],
    )
    .map(|_| ())
    .map_err(err)
}

/// The brief a triager wrote, saved unless a later run (Retry or Request changes) has taken the item since.
/// A brief rewritten at the user's request goes to the bottom of the queue; one rewritten from a worker's report
/// keeps its place. Either way the worker's attempts start again from 0.
pub struct Brief<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub persona: &'a str,
    pub model: &'a str,
    pub model_reason: &'a str,
    pub size: &'a str,
    pub category: &'a str,
}

pub fn finish_triage(conn: &Connection, id: i64, triager_session_id: &str, b: &Brief) -> Result<bool, String> {
    let sql = format!(
        "UPDATE queue_items SET state = 'queued', name = NULLIF(?9, ''),
            description = CASE WHEN agent_written THEN trim(substr(text, 1, instr(text || char(10), char(10)) - 1), char(32, 9, 13)) ELSE ?3 END, persona = ?4, model = ?5, model_reason = ?6, size = ?7,
            category = CASE WHEN added_by IS NULL THEN NULLIF(?8, '') ELSE 'chore' END, error = NULL, updated_at = {NOW},
            position = CASE WHEN note IS NULL THEN position
                ELSE (SELECT MAX(position) + 1 FROM queue_items q WHERE q.project_id = queue_items.project_id) END,
            note = NULL, worker_report = NULL, attempts = 0
         WHERE id = ?1 AND triager_session_id = ?2 AND state = 'triaging'"
    );
    let n = conn
        .execute(&sql, params![id, triager_session_id, b.description, b.persona, b.model, b.model_reason, b.size, b.category, b.name])
        .map_err(err)?;
    Ok(n > 0)
}

pub fn fail_triage(conn: &Connection, id: i64, triager_session_id: &str, error: &str) -> Result<(), String> {
    conn.execute(
        &format!("UPDATE queue_items SET state = 'failed', error = ?3, updated_at = {NOW} WHERE id = ?1 AND triager_session_id = ?2 AND state = 'triaging'"),
        params![id, triager_session_id, error],
    )
    .map(|_| ())
    .map_err(err)
}

/// The items whose triager failed, oldest first.
pub fn failed_triages(conn: &Connection) -> Result<Vec<i64>, String> {
    let mut stmt = conn.prepare("SELECT id FROM queue_items WHERE state = 'failed' AND archived_at IS NULL ORDER BY id").map_err(err)?;
    let ids = stmt.query_map([], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    ids
}

/// At app start: a triager does not outlive the app, so a row still triaging has lost it.
pub fn fail_all_triage(conn: &Connection) -> Result<(), String> {
    conn.execute(
        &format!("UPDATE queue_items SET state = 'failed', error = 'Harness quit before the brief was written.', updated_at = {NOW} WHERE state = 'triaging' AND archived_at IS NULL"),
        [],
    )
    .map(|_| ())
    .map_err(err)
}

/// The items whose pull requests Harness merges when they are deklonk work (queue.rs `merge_deklonk_prs`): those with a
/// pull request folder, live or archived in the last 7 days, not discarded.
// shortcut: a ticket archived over a week ago no longer has its other pull requests merged; read its report if that matters.
pub fn pr_items(conn: &Connection) -> Result<Vec<QueueItem>, String> {
    let sql = format!(
        "SELECT {QUEUE_COLUMNS} FROM queue_items WHERE pr_folder IS NOT NULL AND deleted = 0
         AND (archived_at IS NULL OR archived_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days'))"
    );
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let items = stmt.query_map([], to_queue_item).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    items
}

/// Every queue item of every project, in queue order; the scheduler (queue.rs) groups them by project.
pub fn all_queue_items(conn: &Connection) -> Result<Vec<QueueItem>, String> {
    let mut stmt = conn.prepare(&format!("SELECT {QUEUE_COLUMNS} FROM queue_items WHERE archived_at IS NULL ORDER BY position")).map_err(err)?;
    let items = stmt.query_map([], to_queue_item).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    items
}

/// Hands a queued item to the worker just started in `pane`; false when the item is no longer queued.
pub fn start_work(conn: &Connection, id: i64, pane: &str, session_id: &str, branch: &str, worktree: &str) -> Result<bool, String> {
    let n = conn
        .execute(
            &format!(
                "UPDATE queue_items SET state = 'working', worker_pane = ?2, worker_session_id = ?3, branch = ?4, worktree = ?5,
                    agent_kind = CASE WHEN ?2 LIKE 'json:%' THEN 'json' ELSE 'terminal' END,
                    agent_folder = CASE WHEN ?2 LIKE 'json:%' THEN substr(?2, 6) END,
                    error = NULL, updated_at = {NOW} WHERE id = ?1 AND state = 'queued'"
            ),
            params![id, pane, session_id, branch, worktree],
        )
        .map_err(err)?;
    Ok(n > 0)
}

/// Records the pane a running worker or conversation moved to, and how it runs now (`json` or `terminal`); its JSON
/// agent's folder stays. False when it no longer runs.
pub fn set_agent_pane(conn: &Connection, id: i64, pane: &str, kind: &str) -> Result<bool, String> {
    let n = conn
        .execute(
            &format!("UPDATE queue_items SET worker_pane = ?2, agent_kind = ?3, updated_at = {NOW} WHERE id = ?1 AND worker_pane IS NOT NULL AND archived_at IS NULL"),
            params![id, pane, kind],
        )
        .map_err(err)?;
    Ok(n > 0)
}

/// How many worker starts that fail or die without a report an item gets before it goes to `work_failed`.
pub const WORK_ATTEMPTS: i64 = 2;

/// The user ended a working item's worker: `stopped`, in the same place. The worker's session id stays, so its page
/// still opens.
pub fn stop_work(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(&format!("UPDATE queue_items SET state = 'stopped', worker_pane = NULL, agent_kind = NULL, agent_folder = NULL, updated_at = {NOW} WHERE id = ?1 AND state = 'working'"), [id])
        .map(|_| ())
        .map_err(err)
}

/// A worker failed: its start (`from` is `queued`) or it died without a report (`from` is `working`). The item
/// stays queued, to start again in the same place, until its last attempt, when it goes to `work_failed` with `error`.
pub fn fail_work(conn: &Connection, id: i64, from: &str, error: &str) -> Result<(), String> {
    conn.execute(
        &format!(
            "UPDATE queue_items SET attempts = attempts + 1, worker_pane = NULL, agent_kind = NULL, agent_folder = NULL, updated_at = {NOW},
                state = CASE WHEN attempts + 1 >= {WORK_ATTEMPTS} THEN 'work_failed' ELSE 'queued' END,
                error = CASE WHEN attempts + 1 >= {WORK_ATTEMPTS} THEN ?3 ELSE NULL END
             WHERE id = ?1 AND state = ?2"
        ),
        params![id, from, error],
    )
    .map(|_| ())
    .map_err(err)
}

/// Retry or Start again on an item whose worker failed or was ended: queued again, in the same place, with its
/// attempts from 0.
pub fn retry_work(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(
        &format!("UPDATE queue_items SET state = 'queued', attempts = 0, error = NULL, updated_at = {NOW} WHERE id = ?1 AND state IN ('work_failed', 'stopped')"),
        [id],
    )
    .map(|_| ())
    .map_err(err)
}

/// A worker reported that it stopped without finishing: the item goes to the triager under `triager_session_id`
/// with the report.
pub fn report_work(conn: &Connection, id: i64, triager_session_id: &str, report: &str) -> Result<(), String> {
    conn.execute(
        &format!(
            "UPDATE queue_items SET state = 'triaging', worker_pane = NULL, agent_kind = NULL, agent_folder = NULL, triager_session_id = ?2, worker_report = ?3, error = NULL,
                updated_at = {NOW} WHERE id = ?1 AND state = 'working'"
        ),
        params![id, triager_session_id, report],
    )
    .map(|_| ())
    .map_err(err)
}

/// A worker reported `done` with pull request `number`, read in `folder`: the item waits on its checks with the worker
/// kept.
/// Keeps a worker's `done` report on the item, for the archive.
pub fn save_report(conn: &Connection, id: i64, report: &str) -> Result<(), String> {
    conn.execute("UPDATE queue_items SET worker_report = ?2 WHERE id = ?1", params![id, report]).map(|_| ()).map_err(err)
}

/// The checks of item `id`'s pull request passed with boxes of its brief still unticked: its worker is closed, and the
/// item stays, waiting on its checks.
pub fn close_checks_worker(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(&format!("UPDATE queue_items SET worker_pane = NULL, agent_kind = NULL, agent_folder = NULL, updated_at = {NOW} WHERE id = ?1 AND state = 'checks'"), [id]).map(|_| ()).map_err(err)
}

/// Item `id`'s branch is now `branch`: the head of the pull request its worker opened.
pub fn set_branch(conn: &Connection, id: i64, branch: &str) -> Result<(), String> {
    conn.execute("UPDATE queue_items SET branch = ?2 WHERE id = ?1", params![id, branch]).map(|_| ()).map_err(err)
}

/// Item `id`'s pull request is in the repository at `folder`.
pub fn set_pr_folder(conn: &Connection, id: i64, folder: &str) -> Result<(), String> {
    conn.execute("UPDATE queue_items SET pr_folder = ?2 WHERE id = ?1", params![id, folder]).map(|_| ()).map_err(err)
}

pub fn await_checks(conn: &Connection, id: i64, number: i64, folder: &str) -> Result<(), String> {
    conn.execute(
        &format!(
            "UPDATE queue_items SET state = 'checks', pr_number = ?2, pr_folder = ?3, pr_failure = NULL, error = NULL,
                updated_at = {NOW} WHERE id = ?1 AND state = 'working'"
        ),
        params![id, number, folder],
    )
    .map(|_| ())
    .map_err(err)
}

/// The sessions of the queue workers Harness started on `branch`, archived items' included: each item's current one and
/// those that ended (`save_usage`).
pub fn branch_sessions(conn: &Connection, branch: &str) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT worker_session_id FROM queue_items WHERE branch = ?1 AND worker_session_id IS NOT NULL
             UNION SELECT u.session FROM queue_usage u JOIN queue_items i ON i.id = u.item_id WHERE i.branch = ?1 AND u.role = 'worker'",
        )
        .map_err(err)?;
    let sessions = stmt.query_map([branch], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err);
    sessions
}

/// Sets the working tree item `id` holds: a slot it took, or None once it gave the slot back.
pub fn set_worktree(conn: &Connection, id: i64, worktree: Option<&str>) -> Result<(), String> {
    conn.execute("UPDATE queue_items SET worktree = ?2 WHERE id = ?1", params![id, worktree]).map(|_| ()).map_err(err)
}

/// Records the pull request's link and the head whose failed checks went to the worker.
pub fn saw_checks(conn: &Connection, id: i64, url: &str, head: &str) -> Result<(), String> {
    conn.execute("UPDATE queue_items SET pr_url = ?2, checks_head = ?3 WHERE id = ?1", params![id, url, head]).map(|_| ()).map_err(err)
}

/// The checks failed and the kept worker's pane is gone: queued again in the same place, for a new worker to fix
/// `failure`.
pub fn requeue_checks(conn: &Connection, id: i64, head: &str, failure: &str) -> Result<(), String> {
    conn.execute(
        &format!(
            "UPDATE queue_items SET state = 'queued', worker_pane = NULL, agent_kind = NULL, agent_folder = NULL, checks_head = ?2, pr_failure = ?3, attempts = 0,
                updated_at = {NOW} WHERE id = ?1 AND state = 'checks'"
        ),
        params![id, head, failure],
    )
    .map(|_| ())
    .map_err(err)
}

/// A pull request a `conflict` item resolves the conflicts of (`note`: its base branch), or one an old `merged` item
/// cleaned up after; Harness no longer adds `merged` items, but old saved ones load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergedPr {
    pub number: i64,
    pub title: String,
    pub branch: String,
    pub note: String,
    /// The branch it merged into when that is another pull request's, not the default branch: the main checkout is not updated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into_branch: Option<String>,
    /// For a `conflict` item's pull request, the working tree its conflicts are resolved in, once its worker starts: the
    /// one the pull request's branch is checked out in (queue.rs `own_trees`); None when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

/// An item Harness adds for a pull request: failed checks, conflicts or a change asked for (queue.rs `add_finishing`).
pub struct NewFinishing<'a> {
    pub project: &'a str,
    pub position: i64,
    pub kind: &'a str,
    pub text: &'a str,
    pub model: &'a str,
    pub branch: Option<&'a str>,
    pub worktree: Option<&'a str>,
    pub number: i64,
    pub folder: &'a str,
    /// Set for an item that goes through triage first, as its triager's session; None queues it as written.
    pub triager: Option<&'a str>,
    /// For a `conflict` item, its pull request.
    pub merged: Option<&'a MergedPr>,
}

/// Inserts the item at `position`, moving the items there and below down one; returns its id.
pub fn add_finishing_item(conn: &Connection, n: &NewFinishing) -> Result<i64, String> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    // Found before the insert, which would match itself; a pull request no item opened starts its own group.
    let parent = item_for_pr(&tx, n.folder, n.number)?;
    tx.execute("UPDATE queue_items SET position = position + 1 WHERE project_id = ?1 AND position >= ?2", params![n.project, n.position]).map_err(err)?;
    let id = tx
        .query_row(
            &format!(
                "INSERT INTO queue_items (project_id, position, state, text, images, description, persona, model, size, overlaps,
                    branch, worktree, kind, pr_number, pr_folder, triager_session_id, merged_prs, agent_written, created_at, updated_at)
                 VALUES (?1, ?2, CASE WHEN ?10 IS NULL THEN 'queued' ELSE 'triaging' END, ?3, '[]', ?3, 'coder', ?4, 'small', '[]',
                    ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, {NOW}, {NOW}) RETURNING id"
            ),
            params![
                n.project,
                n.position,
                n.text,
                n.model,
                n.branch,
                n.worktree,
                n.kind,
                n.number,
                n.folder,
                n.triager,
                n.merged.map(|m| serde_json::to_string(&[m]).unwrap_or_default())
            ],
            |r| r.get(0),
        )
        .map_err(err)?;
    if let Some(parent) = parent {
        set_spawn(&tx, id, parent, n.kind)?;
    }
    tx.commit().map_err(err)?;
    Ok(id)
}

/// Sets the text, brief text and pull requests of a `conflict` item that has not started; false when it has (or is gone),
/// so a worker that started in between keeps the item it was given.
pub fn update_merged_item(conn: &Connection, id: i64, text: &str, prs: &[MergedPr]) -> Result<bool, String> {
    let prs = serde_json::to_string(prs).map_err(|e| e.to_string())?;
    let n = conn
        .execute(
            &format!("UPDATE queue_items SET text = ?2, description = ?2, merged_prs = ?3, updated_at = {NOW} WHERE id = ?1 AND state = 'queued' AND worker_pane IS NULL"),
            params![id, text, prs],
        )
        .map_err(err)?;
    Ok(n > 0)
}

/// Moves an item before `before` (an item of the same project), or to the bottom when None.
pub fn move_queue_item(conn: &Connection, id: i64, before: Option<i64>) -> Result<(), String> {
    let item = queue_item(conn, id)?;
    let mut ids: Vec<i64> = queue_items(conn, &item.project_id)?.into_iter().map(|i| i.id).filter(|&i| i != id).collect();
    let at = before.and_then(|b| ids.iter().position(|&i| i == b)).unwrap_or(ids.len());
    ids.insert(at, id);
    let tx = conn.unchecked_transaction().map_err(err)?;
    for (n, i) in ids.iter().enumerate() {
        tx.execute("UPDATE queue_items SET position = ?2 WHERE id = ?1", params![i, n as i64 + 1]).map_err(err)?;
    }
    tx.execute(&format!("UPDATE queue_items SET updated_at = {NOW} WHERE id = ?1"), params![id]).map_err(err)?;
    tx.commit().map_err(err)
}

/// Sets the item's `model`, `persona` or `size`; its place stays.
pub fn set_queue_choice(conn: &Connection, id: i64, field: &str, value: &str) -> Result<(), String> {
    let column = match field {
        "model" => "model",
        "persona" => "persona",
        "size" => "size",
        _ => return Err(format!("An item has no {field} to change.")),
    };
    conn.execute(&format!("UPDATE queue_items SET {column} = ?2, updated_at = {NOW} WHERE id = ?1"), params![id, value])
        .map(|_| ())
        .map_err(err)
}

pub fn set_queue_overnight(conn: &Connection, id: i64, on: bool) -> Result<(), String> {
    conn.execute(&format!("UPDATE queue_items SET overnight = ?2, updated_at = {NOW} WHERE id = ?1"), params![id, on]).map(|_| ()).map_err(err)
}

/// Every image a queue item holds, which attachments::clean must keep.
pub fn queue_images(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT images FROM queue_items").map_err(err)?;
    let rows: Vec<String> = stmt.query_map([], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    Ok(rows.iter().flat_map(|j| serde_json::from_str::<Vec<String>>(j).unwrap_or_default()).collect())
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
    let mut stmt = conn.prepare("SELECT path FROM project_files WHERE project_id = ?1 ORDER BY rowid").map_err(err)?;
    project.files = stmt
        .query_map([&project.id], |r| r.get(0))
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
    project.queue = conn
        .query_row("SELECT COUNT(*) FROM queue_items WHERE project_id = ?1 AND state <> 'talking' AND archived_at IS NULL", [&project.id], |r| r.get::<_, i64>(0))
        .map_err(err)? as usize;
    Ok(project)
}

fn to_project(row: &Row) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        archived: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        session_ids: Vec::new(),
        folders: Vec::new(),
        files: Vec::new(),
        cloud_sessions: Vec::new(),
        account: None,
        automatic: false,
        production: false,
        usage: None,
        queue: 0,
    })
}

fn err(e: rusqlite::Error) -> String {
    format!("Database error: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_rules_for_an_orchestrator_are_deleted_and_others_kept() {
        let conn = open(":memory:").unwrap();
        set_setting(&conn, "rules", "# Rules\nYou are the Orchestrator: the session the user talks to.").unwrap();
        forget_orchestrator_rules(&conn).unwrap();
        assert_eq!(get_setting(&conn, "rules").unwrap(), None);
        set_setting(&conn, "rules", "# Rules\nNever push to main.").unwrap();
        forget_orchestrator_rules(&conn).unwrap();
        assert_eq!(get_setting(&conn, "rules").unwrap().as_deref(), Some("# Rules\nNever push to main."));
    }

    #[test]
    fn a_new_head_replaces_the_verdict() {
        let conn = open(":memory:").unwrap();
        save_verdict(&conn, "/r", 7, "aaa", true, "Small.").unwrap();
        save_verdict(&conn, "/r", 7, "bbb", false, "Schema.").unwrap();
        save_verdict(&conn, "/r", 8, "ccc", true, "Small.").unwrap();
        let mut v = verdicts(&conn).unwrap();
        v.sort_by_key(|v| v.number);
        let got: Vec<_> = v.iter().map(|v| (v.number, v.head.as_str(), v.yes, v.reason.as_str(), v.age < 5)).collect();
        assert_eq!(got, [(7, "bbb", false, "Schema.", true), (8, "ccc", true, "Small.", true)]);
        delete_verdict(&conn, "/r", 7).unwrap();
        assert_eq!(verdicts(&conn).unwrap().len(), 1);
    }

    #[test]
    fn a_saved_pr_view_is_replaced_by_the_next_and_deleted() {
        let conn = open(":memory:").unwrap();
        assert_eq!(pr_view(&conn, "/r", 7).unwrap(), None);
        save_pr_view(&conn, "/r", 7, "{\"a\":1}").unwrap();
        save_pr_view(&conn, "/r", 7, "{\"a\":2}").unwrap();
        save_pr_view(&conn, "/s", 7, "{\"a\":3}").unwrap();
        assert_eq!(pr_view(&conn, "/r", 7).unwrap().as_deref(), Some("{\"a\":2}"));
        delete_pr_view(&conn, "/r", 7).unwrap();
        assert_eq!(pr_view(&conn, "/r", 7).unwrap(), None);
        assert!(pr_view(&conn, "/s", 7).unwrap().is_some());
    }

    #[test]
    fn a_moved_item_goes_on_hold_at_the_bottom_and_a_working_one_stays() {
        let conn = open(":memory:").unwrap();
        let a = create_project(&conn, "a").unwrap();
        let b = create_project(&conn, "b").unwrap();
        let id = add_proposed_queue_item(&conn, &a.id, "Move me").unwrap();
        add_proposed_queue_item(&conn, &b.id, "One").unwrap();
        add_proposed_queue_item(&conn, &b.id, "Two").unwrap();
        conn.execute("UPDATE queue_items SET state = 'queued' WHERE id = ?1", [id]).unwrap();
        move_queue_item_to_project(&conn, id, &b.id).unwrap();
        let item = queue_item(&conn, id).unwrap();
        assert_eq!((item.project_id.as_str(), item.state.as_str()), (b.id.as_str(), "hold"));
        let max: i64 = conn.query_row("SELECT MAX(position) FROM queue_items WHERE project_id = ?1", [&b.id], |r| r.get(0)).unwrap();
        assert_eq!(conn.query_row("SELECT position FROM queue_items WHERE id = ?1", [id], |r| r.get::<_, i64>(0)).unwrap(), max);
        conn.execute("UPDATE queue_items SET state = 'working' WHERE id = ?1", [id]).unwrap();
        assert_eq!(move_queue_item_to_project(&conn, id, &a.id), Err("This item can no longer be moved.".into()));
        assert_eq!(queue_item(&conn, id).unwrap().project_id, b.id);
    }

    #[test]
    fn a_proposed_item_is_added_only_from_proposed() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let id = add_proposed_queue_item(&conn, &p.id, "Do a thing").unwrap();
        let item = queue_item(&conn, id).unwrap();
        assert_eq!((item.state.as_str(), item.triager_session_id), ("proposed", None));
        confirm_proposed(&conn, id, "s1").unwrap();
        let item = queue_item(&conn, id).unwrap();
        assert_eq!((item.state.as_str(), item.triager_session_id.as_deref()), ("triaging", Some("s1")));
        // Already triaging: refused, and the triager's session is kept.
        assert!(confirm_proposed(&conn, id, "s2").is_err());
        assert_eq!(queue_item(&conn, id).unwrap().triager_session_id.as_deref(), Some("s1"));
    }

    #[test]
    fn only_a_conversation_pane_names_a_project() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let talk = add_conversation(&conn, &p.id, "hi", &[], "").unwrap();
        set_talking(&conn, talk.id, "%7", "sess", "fable").unwrap();
        assert_eq!(talking_conversation(&conn, "%7").unwrap(), Some((p.id.clone(), Some("fable".into()), "hi".into())));
        assert_eq!(talking_conversation(&conn, "%8").unwrap(), None);
        assert_eq!(cleanup_caller(&conn, "%7").unwrap(), Some((p.id, Some("fable".into()), "hi".into())));
    }

    #[test]
    fn a_json_conversation_keeps_its_agent_folder_through_a_terminal_and_back() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let talk = add_conversation(&conn, &p.id, "hi", &[], "").unwrap();
        set_talking(&conn, talk.id, "json:queue-talk-1-fable", "sess", "fable").unwrap();
        let kind = |c: &Connection| queue_item(c, talk.id).map(|i| (i.worker_pane, i.agent_kind, i.agent_folder)).unwrap();
        let some = |s: &str| Some(s.to_string());
        assert_eq!(kind(&conn), (some("json:queue-talk-1-fable"), some("json"), some("queue-talk-1-fable")));
        assert_eq!(talking_conversation(&conn, "json:queue-talk-1-fable").unwrap().map(|t| t.2), some("hi"));
        assert!(set_agent_pane(&conn, talk.id, "%4", "terminal").unwrap());
        assert_eq!(kind(&conn), (some("%4"), some("terminal"), some("queue-talk-1-fable")));
        assert!(set_agent_pane(&conn, talk.id, "json:queue-talk-1-fable", "json").unwrap());
        assert_eq!(kind(&conn), (some("json:queue-talk-1-fable"), some("json"), some("queue-talk-1-fable")));
    }

    #[test]
    fn a_tmux_worker_is_a_terminal_agent_and_stopping_clears_it() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let id = add_proposed_queue_item(&conn, &p.id, "Fix it").unwrap();
        conn.execute("UPDATE queue_items SET state = 'queued' WHERE id = ?1", [id]).unwrap();
        assert!(start_work(&conn, id, "%3", "sess", "b", "/w").unwrap());
        let item = queue_item(&conn, id).unwrap();
        assert_eq!((item.agent_kind.as_deref(), item.agent_folder), (Some("terminal"), None));
        stop_work(&conn, id).unwrap();
        let item = queue_item(&conn, id).unwrap();
        assert_eq!((item.worker_pane, item.agent_kind), (None, None));
        // Nothing runs: no pane to move.
        assert!(!set_agent_pane(&conn, id, "%5", "terminal").unwrap());
    }

    #[test]
    fn a_working_pane_is_a_cleanup_caller_and_not_a_conversation() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let id = add_proposed_queue_item(&conn, &p.id, "Survey\nthe code").unwrap();
        let set = |state: &str| conn.execute("UPDATE queue_items SET state = ?1, worker_pane = '%9', model = 'fable' WHERE id = ?2", params![state, id]).unwrap();
        set("working");
        assert_eq!(cleanup_caller(&conn, "%9").unwrap(), Some((p.id, Some("fable".into()), "Survey".into())));
        assert_eq!(talking_conversation(&conn, "%9").unwrap(), None);
        for state in ["triaging", "done"] {
            set(state);
            assert_eq!(cleanup_caller(&conn, "%9").unwrap(), None, "{state}");
        }
    }

    #[test]
    fn a_cleanup_item_waits_for_a_triager_and_stays_a_chore() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let mine = add_proposed_queue_item(&conn, &p.id, "Mine").unwrap();
        confirm_proposed(&conn, mine, "s0").unwrap();
        let id = add_cleanup_item(&conn, &p.id, "Remove dead code", "Talk about the queue").unwrap();
        let item = queue_item(&conn, id).unwrap();
        assert_eq!((item.state.as_str(), item.category.as_deref(), item.added_by.as_deref()), ("triaging", Some("chore"), Some("Talk about the queue")));
        assert_eq!(untriaged(&conn).unwrap(), vec![id]);
        start_triage(&conn, id, "s1", None).unwrap();
        assert!(untriaged(&conn).unwrap().is_empty());
        // The triager cannot make it anything but a chore; the user's items keep the triager's category.
        let brief = Brief { name: "n", description: "d", persona: "", model: "opus", model_reason: "", size: "small", category: "feature" };
        assert!(finish_triage(&conn, id, "s1", &brief).unwrap());
        assert!(finish_triage(&conn, mine, "s0", &brief).unwrap());
        assert_eq!(queue_item(&conn, id).unwrap().category.as_deref(), Some("chore"));
        assert_eq!(queue_item(&conn, mine).unwrap().category.as_deref(), Some("feature"));
        // An agent wrote both; each keeps its text's first line as the description, not the triager's.
        assert_eq!(queue_item(&conn, id).unwrap().description.as_deref(), Some("Remove dead code"));
        assert_eq!(queue_item(&conn, mine).unwrap().description.as_deref(), Some("Mine"));
        let two = add_cleanup_item(&conn, &p.id, "Survey the code \r\nin depth", "t").unwrap();
        start_triage(&conn, two, "s2", None).unwrap();
        assert!(finish_triage(&conn, two, "s2", &brief).unwrap());
        assert_eq!(queue_item(&conn, two).unwrap().description.as_deref(), Some("Survey the code"));
        // The user's item takes the triager's description.
        let user = add_queue_item(&conn, &p.id, "Users wording", &[], "s3", false).unwrap();
        assert!(!user.agent_written);
        assert!(finish_triage(&conn, user.id, "s3", &brief).unwrap());
        assert_eq!(queue_item(&conn, user.id).unwrap().description.as_deref(), Some("d"));
    }

    #[test]
    fn an_archived_item_leaves_the_queue_keeps_its_row_and_its_state() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        set_setting(&conn, &production_key(&p.id), "1").unwrap();
        let a = add_queue_item(&conn, &p.id, "a", &[], "s", false).unwrap().id;
        let b = add_queue_item(&conn, &p.id, "b", &[], "s", false).unwrap().id;
        archive_queue_item(&conn, a, false).unwrap();
        archive_queue_item(&conn, b, true).unwrap();
        assert!(queue_items(&conn, &p.id).unwrap().is_empty() && all_queue_items(&conn).unwrap().is_empty());
        assert!(queue_item(&conn, a).is_err());
        let kept = archived_queue_items(&conn, &p.id, false).unwrap();
        assert_eq!(kept.iter().map(|a| (a.item.id, a.item.deleted, a.item.mode.as_deref())).collect::<Vec<_>>(), [(a, false, Some("production"))]);
        assert_eq!(archived_queue_items(&conn, &p.id, true).unwrap().len(), 2);
        // An archived row's state stays as it ended, and a new item never takes its number.
        fail_all_triage(&conn).unwrap();
        conn.execute("UPDATE queue_items SET state = 'queued' WHERE id = ?1", [a]).unwrap();
        assert_eq!(conn.query_row("SELECT state FROM queue_items WHERE id = ?1", [a], |r| r.get::<_, String>(0)).unwrap(), "triaging");
        assert!(add_queue_item(&conn, &p.id, "c", &[], "s", false).unwrap().id > b);
    }


    #[test]
    fn times_add_up_spans_between_events() {
        let e = |kind: &str, at: f64| Event { kind: kind.into(), detail: None, at, started: None, finished: None };
        let run = |at: f64, started: f64, finished: f64, passed: bool| Event {
            kind: "checks_run".into(),
            detail: Some(format!(r#"{{"head":"h","passed":{passed}}}"#)),
            at,
            started: Some(started),
            finished: Some(finished),
        };
        let action = |what: &str, at: f64| Event { kind: "action".into(), detail: Some(what.into()), ..e("", at) };
        let events = [
            e("created", 0.0),
            e("triaging", 0.0),
            e("queued", 10.0),
            e("working", 30.0),
            e("asked", 40.0),
            action("answer", 45.0),
            e("answered", 45.0),
            e("queued", 50.0), // the worker died; a second attempt
            e("working", 60.0),
            e("checks", 100.0),
            e("conflict", 110.0),
            run(120.0, 100.0, 115.0, false),
            e("conflict_cleared", 125.0),
            run(160.0, 130.0, 150.0, true),
            e("archived", 160.0),
            action("merge", 170.0),
        ];
        let t = times(&events, 1000.0);
        assert_eq!((t.total, t.queued, t.working, t.waiting, t.conflict), (160.0, 30.0, 60.0, 5.0, 15.0));
        assert_eq!((t.questions, t.checks, t.checks_runs, t.checks_failed, t.fixing), (vec![5.0], 35.0, 2, 1, 15.0));
        assert_eq!(t.touches.into_iter().collect::<Vec<_>>(), [("answer".to_string(), 1), ("merge".to_string(), 1)]);
        // Still live: spans run to now, and an open question counts as waiting.
        let t = times(&[e("created", 0.0), e("working", 0.0), e("asked", 5.0)], 20.0);
        assert_eq!((t.total, t.working, t.waiting), (20.0, 20.0, 15.0));
    }

    #[test]
    fn state_changes_and_archiving_are_recorded_as_events() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let id = add_queue_item(&conn, &p.id, "a", &[], "s", false).unwrap().id;
        fail_all_triage(&conn).unwrap();
        archive_queue_item(&conn, id, true).unwrap();
        let kinds: Vec<String> = conn.prepare("SELECT kind FROM queue_events WHERE item_id = ?1 ORDER BY rowid").unwrap().query_map([id], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(kinds, ["created", "triaging", "failed", "archived"]);
        assert_eq!(archived_queue_items(&conn, &p.id, true).unwrap()[0].times.touches.len(), 0);
    }

    #[test]
    fn usage_saved_twice_for_a_session_keeps_one_row_and_counts_tools_by_filter() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let id = add_queue_item(&conn, &p.id, "a", &[], "s", false).unwrap().id;
        let mut u = crate::sessions::Usage { model: Some("m".into()), tokens: [1, 2, 3, 4], agent_secs: 5.0, tools: [(("Bash".into(), "git".into()), 2)].into() };
        save_usage(&conn, id, "worker", "s1", &u).unwrap();
        u.tools.insert(("Read".into(), String::new()), 1);
        save_usage(&conn, id, "worker", "s1", &u).unwrap();
        save_usage(&conn, id, "worker", "s2", &u).unwrap();
        archive_queue_item(&conn, id, false).unwrap();
        let a = &archived_queue_items(&conn, &p.id, false).unwrap()[0].usage;
        assert_eq!((a.input, a.cache_write, a.agent_secs, a.sessions, a.models.clone()), (2, 8, 10.0, 2, vec!["m".to_string()]));
        let git = ToolCount { tool: "Bash".into(), program: "git".into(), calls: 4, items: 1 };
        assert_eq!(tool_counts(&conn, &p.id, Some("prototype"), Some("m"), None, None).unwrap()[0], git);
        assert_eq!(tool_counts(&conn, &p.id, None, Some("other"), None, None).unwrap(), []);
        assert_eq!(tool_counts(&conn, &p.id, None, None, None, Some("2000-01-01")).unwrap(), []);
    }

    #[test]
    fn metrics_add_up_two_archived_items_and_narrow_by_filter() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let a = add_queue_item(&conn, &p.id, "a", &[], "s", false).unwrap().id;
        let b = add_queue_item(&conn, &p.id, "b", &[], "s", false).unwrap().id;
        let gone = add_queue_item(&conn, &p.id, "c", &[], "s", false).unwrap().id;
        set_spawn(&conn, b, a, "proposed").unwrap();
        let usage = |model: &str, agent_secs: f64| crate::sessions::Usage {
            model: Some(model.into()),
            tokens: [1, 2, 3, 4],
            agent_secs,
            tools: [(("Bash".into(), "git".into()), 2)].into(),
        };
        save_usage(&conn, a, "worker", "s1", &usage("m1", 10.0)).unwrap();
        save_usage(&conn, b, "worker", "s2", &usage("m2", 30.0)).unwrap();
        add_event(&conn, a, "action", Some("answer")).unwrap();
        for (id, deleted) in [(a, false), (b, false), (gone, true)] {
            archive_queue_item(&conn, id, deleted).unwrap();
        }
        let all = project_metrics(&conn, &p.id, &MetricFilters::default()).unwrap();
        assert_eq!((all.items, all.finished, all.discarded, all.conversations), (2, 2, 1, 0));
        assert_eq!(all.times["agent"] / all.items as f64, 20.0);
        assert_eq!(all.tools, [ToolCount { tool: "Bash".into(), program: "git".into(), calls: 4, items: 2 }]);
        assert_eq!(all.tokens.iter().map(|t| (t.model.as_str(), t.output)).collect::<Vec<_>>(), [("m1", 2), ("m2", 2)]);
        assert_eq!((all.touches[0].count, all.spawned["before_pr"], all.models.len()), (1, 1, 2));
        let m2 = MetricFilters { model: Some("m2".into()), ..Default::default() };
        let one = project_metrics(&conn, &p.id, &m2).unwrap();
        assert_eq!((one.items, one.discarded, one.times["agent"], one.tools[0].calls), (1, 0, 30.0, 2));
        let ids = |figure: &str| metric_items(&conn, &p.id, &MetricFilters::default(), figure).unwrap().iter().map(|a| a.item.id).collect::<Vec<_>>();
        assert_eq!((ids("discarded"), ids("touch:answer"), ids("spawned:before_pr")), (vec![gone], vec![a], vec![b]));
        assert_eq!(ids("tool:Bash:git").len(), 2);
        assert_eq!(ids("time:agent").len(), 2);
    }

    #[test]
    fn daily_figures_count_finished_items_by_archive_day_with_gaps_as_zeros() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let ids: Vec<i64> = (0..3).map(|i| add_queue_item(&conn, &p.id, &i.to_string(), &[], "s", false).unwrap().id).collect();
        for &id in &ids {
            archive_queue_item(&conn, id, false).unwrap();
        }
        for (id, day) in ids.iter().zip(["2026-01-01T10:00:00.000Z", "2026-01-01T23:00:00.000Z", "2026-01-03T01:00:00.000Z"]) {
            conn.execute("UPDATE queue_items SET archived_at = ?2 WHERE id = ?1", params![id, day]).unwrap();
        }
        conn.execute(
            "INSERT INTO queue_events VALUES (?1, '2026-01-01T10:00:00.000Z', 'checks_run', '{\"head\":\"h\",\"passed\":true,\"started\":\"2026-01-01T09:00:00Z\",\"finished\":\"2026-01-01T09:01:00Z\"}')",
            [ids[0]],
        )
        .unwrap();
        let daily = project_metrics(&conn, &p.id, &MetricFilters::default()).unwrap().daily;
        let days: Vec<(String, i64)> = daily.iter().map(|d| (d.day.clone(), d.finished)).collect();
        assert_eq!(days, [("2026-01-01".into(), 2), ("2026-01-02".into(), 0), ("2026-01-03".into(), 1)]);
        // 60 s of checks across the two items finished on the first day.
        assert_eq!(daily.iter().map(|d| d.checks).collect::<Vec<_>>(), [30.0, 0.0, 0.0]);
        assert_eq!(metric_items(&conn, &p.id, &MetricFilters::default(), "day:2026-01-01").unwrap().len(), 2);
        let to = MetricFilters { to: Some("2026-01-02".into()), ..Default::default() };
        assert_eq!(project_metrics(&conn, &p.id, &to).unwrap().daily.len(), 1);
    }

    #[test]
    fn spawned_items_join_their_parents_group() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let root = add_queue_item(&conn, &p.id, "a", &[], "s", false).unwrap().id;
        let early = add_queue_item(&conn, &p.id, "b", &[], "s", false).unwrap().id;
        set_spawn(&conn, early, root, "proposed").unwrap();
        conn.execute("UPDATE queue_items SET pr_number = 7, pr_folder = '/f' WHERE id = ?1", [root]).unwrap();
        let n = |number| NewFinishing { project: &p.id, position: 0, kind: "checks", text: "t", model: "m", branch: None, worktree: None, number, folder: "/f", triager: None, merged: None };
        let late = add_finishing_item(&conn, &n(7)).unwrap();
        let orphan = add_finishing_item(&conn, &n(8)).unwrap();
        let get = |id| conn.query_row("SELECT group_id, parent_id, spawn_type, spawn_kind FROM queue_items WHERE id = ?1", [id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))).unwrap();
        assert_eq!(get(root), (root, None, None, None));
        assert_eq!(get(early), (root, Some(root), Some("before_pr".into()), Some("proposed".into())));
        assert_eq!(get(late), (root, Some(root), Some("follow_up".into()), Some("checks".into())));
        assert_eq!(get(orphan), (orphan, None, None, None));
        assert_eq!(spawn_counts(&conn, &p.id).unwrap(), [(root, "before_pr".into(), 1), (root, "follow_up".into(), 1)]);
    }

    #[test]
    fn deklonk_of_finds_the_tickets_deklonk_item_even_after_it_has_its_own_pull_request() {
        let conn = open(":memory:").unwrap();
        let p = create_project(&conn, "p").unwrap();
        let ticket = add_queue_item(&conn, &p.id, "a", &[], "s", false).unwrap().id;
        conn.execute("UPDATE queue_items SET pr_number = 7, pr_folder = '/f' WHERE id = ?1", [ticket]).unwrap();
        assert_eq!(deklonk_of(&conn, ticket, false).unwrap(), None);
        let n = NewFinishing { project: &p.id, position: 0, kind: "deklonk", text: "t", model: "m", branch: Some("b"), worktree: None, number: 7, folder: "/f", triager: None, merged: None };
        let d = add_finishing_item(&conn, &n).unwrap();
        conn.execute("UPDATE queue_items SET pr_number = 8 WHERE id = ?1", [d]).unwrap();
        assert_eq!((deklonk_of(&conn, ticket, true).unwrap(), deklonk_of(&conn, d, true).unwrap()), (Some(d), None));
        archive_queue_item(&conn, d, false).unwrap();
        assert_eq!((deklonk_of(&conn, ticket, true).unwrap(), deklonk_of(&conn, ticket, false).unwrap()), (None, Some(d)));
    }

}
