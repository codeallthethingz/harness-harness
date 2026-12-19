//! Slack threads that mention the user and their projects (src-tauri/src/slack/poll.rs). Only the
//! owner reads them: they are never part of a chat, so no guest sees them and no chat's Claude reads them.

use super::*;

/// Where a thread's replies go: into the thread, or to the conversation it is in.
pub const REPLY_THREAD: &str = "thread";
pub const REPLY_CHANNEL: &str = "channel";

/// Where a thread's replies go whatever the triager says, if fixed: a direct or group message's tab shows its whole
/// conversation, so its replies go there, not into a thread under its first message; a mention in a channel's thread
/// is answered in the thread.
pub fn fixed_reply_to(direct: bool, in_thread: bool) -> Option<&'static str> {
    if direct {
        Some(REPLY_CHANNEL)
    } else if in_thread {
        Some(REPLY_THREAD)
    } else {
        None
    }
}

/// A thread as its tab shows it. `triaged`: the Slack Triager has picked its projects and where replies go.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SlackThread {
    pub id: i64,
    pub channel: String,
    pub channel_name: String,
    pub thread_ts: String,
    pub reply_to: String,
    pub in_thread: bool,
    /// A direct or group message, where every message from someone else calls on the user.
    pub direct: bool,
    pub permalink: String,
    pub triaged: bool,
    pub triage_error: Option<String>,
    pub unread: i64,
    pub projects: Vec<String>,
    /// The conversation the user brought Claude into it as, while that conversation runs.
    pub agent_item: Option<i64>,
    /// The newest message Claude has been given; the messages after it are unseen.
    pub seen_ts: Option<String>,
    /// The triager found its projects from the mention alone, so Claude is given only the mention.
    pub mention_only: bool,
    /// How many of its messages call on the user; a new one chimes.
    pub mentions: i64,
}

/// What a new thread starts from.
pub struct NewSlackThread<'a> {
    pub channel: &'a str,
    pub channel_name: &'a str,
    pub thread_ts: &'a str,
    pub in_thread: bool,
    pub direct: bool,
    pub permalink: &'a str,
}

const COLUMNS: &str = "id, channel, channel_name, thread_ts, reply_to, in_thread, direct, permalink, triaged, triage_error, unread,
    (SELECT q.id FROM queue_items q WHERE q.id = slack_threads.agent_item AND q.archived_at IS NULL AND q.state = 'talking'), seen_ts, mention_only,
    (SELECT COUNT(*) FROM slack_messages m WHERE m.thread_id = slack_threads.id AND m.mention = 1)";

fn thread_row(r: &Row) -> rusqlite::Result<SlackThread> {
    Ok(SlackThread {
        id: r.get(0)?,
        channel: r.get(1)?,
        channel_name: r.get(2)?,
        thread_ts: r.get(3)?,
        reply_to: r.get(4)?,
        in_thread: r.get(5)?,
        direct: r.get(6)?,
        permalink: r.get(7)?,
        triaged: r.get(8)?,
        triage_error: r.get(9)?,
        unread: r.get(10)?,
        projects: vec![],
        agent_item: r.get(11)?,
        seen_ts: r.get(12)?,
        mention_only: r.get(13)?,
        mentions: r.get(14)?,
    })
}

fn with_projects(conn: &Connection, mut t: SlackThread) -> Result<SlackThread, String> {
    let mut stmt = conn.prepare("SELECT project FROM slack_thread_projects WHERE thread_id = ?1 ORDER BY rowid").map_err(err)?;
    t.projects = stmt.query_map([t.id], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    Ok(t)
}

fn threads_where(conn: &Connection, filter: &str, args: impl rusqlite::Params) -> Result<Vec<SlackThread>, String> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM slack_threads WHERE {filter} ORDER BY id")).map_err(err)?;
    let rows: Vec<SlackThread> = stmt.query_map(args, thread_row).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    rows.into_iter().map(|t| with_projects(conn, t)).collect()
}

/// The threads not ended, oldest first.
pub fn open_slack_threads(conn: &Connection) -> Result<Vec<SlackThread>, String> {
    threads_where(conn, "ended_at IS NULL", [])
}

/// The threads whose triager has not answered: none yet, or Harness quit while it ran.
pub fn untriaged_slack_threads(conn: &Connection) -> Result<Vec<SlackThread>, String> {
    threads_where(conn, "ended_at IS NULL AND triaged = 0", [])
}

pub fn slack_thread(conn: &Connection, id: i64) -> Result<SlackThread, String> {
    threads_where(conn, "id = ?1", [id])?.pop().ok_or_else(|| "That Slack thread is gone.".into())
}

/// The thread of `channel` that starts at `thread_ts`, ended or not.
pub fn find_slack_thread(conn: &Connection, channel: &str, thread_ts: &str) -> Result<Option<SlackThread>, String> {
    Ok(threads_where(conn, "channel = ?1 AND thread_ts = ?2", params![channel, thread_ts])?.pop())
}

/// The thread the user brought Claude in as conversation `item`, ended or not.
pub fn slack_thread_of_agent(conn: &Connection, item: i64) -> Result<Option<SlackThread>, String> {
    Ok(threads_where(conn, "slack_threads.agent_item = ?1", [item])?.pop())
}

/// The open thread of `channel` whose replies go to the channel, which follows every new message there.
pub fn channel_slack_thread(conn: &Connection, channel: &str) -> Result<Option<SlackThread>, String> {
    Ok(threads_where(conn, "channel = ?1 AND ended_at IS NULL AND reply_to = ?2", params![channel, REPLY_CHANNEL])?.pop())
}

/// The tab of direct or group message `channel`, which holds the whole conversation: the oldest open one, else the
/// oldest ended one.
pub fn direct_slack_thread(conn: &Connection, channel: &str) -> Result<Option<SlackThread>, String> {
    let open = threads_where(conn, "channel = ?1 AND direct = 1 AND ended_at IS NULL", [channel])?;
    Ok(open.into_iter().next().or(threads_where(conn, "channel = ?1 AND direct = 1", [channel])?.into_iter().next()))
}

/// Adds a thread, its replies going where `fixed_reply_to` says, else into the thread until the triager says
/// otherwise; returns its id.
pub fn add_slack_thread(conn: &Connection, t: &NewSlackThread) -> Result<i64, String> {
    conn.execute(
        &format!(
            "INSERT INTO slack_threads (channel, channel_name, thread_ts, reply_to, in_thread, direct, permalink, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, {NOW})"
        ),
        params![t.channel, t.channel_name, t.thread_ts, fixed_reply_to(t.direct, t.in_thread).unwrap_or(REPLY_THREAD), t.in_thread, t.direct, t.permalink],
    )
    .map_err(err)?;
    Ok(conn.last_insert_rowid())
}

/// Opens an ended thread again.
pub fn reopen_slack_thread(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("UPDATE slack_threads SET ended_at = NULL WHERE id = ?1", [id]).map(|_| ()).map_err(err)
}

pub fn end_slack_thread(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(&format!("UPDATE slack_threads SET ended_at = {NOW}, unread = 0 WHERE id = ?1"), [id]).map(|_| ()).map_err(err)
}

pub fn read_slack_thread(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("UPDATE slack_threads SET unread = 0 WHERE id = ?1", [id]).map(|_| ()).map_err(err)
}

/// Saves the triager's answer: the thread's projects, in order, where replies go, and whether it found them from the
/// mention alone.
pub fn set_slack_triage(conn: &Connection, id: i64, projects: &[String], reply_to: &str, mention_only: bool) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    replace_projects(&tx, id, projects)?;
    tx.execute("UPDATE slack_threads SET triaged = 1, triage_error = NULL, reply_to = ?2, mention_only = ?3 WHERE id = ?1", params![id, reply_to, mention_only]).map_err(err)?;
    tx.commit().map_err(err)
}

/// The user's pick of the thread's projects, in order, in place of the triager's.
pub fn set_slack_projects(conn: &Connection, id: i64, projects: &[String]) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    replace_projects(&tx, id, projects)?;
    tx.commit().map_err(err)
}

fn replace_projects(conn: &Connection, id: i64, projects: &[String]) -> Result<(), String> {
    conn.execute("DELETE FROM slack_thread_projects WHERE thread_id = ?1", [id]).map_err(err)?;
    for p in projects {
        conn.execute("INSERT OR IGNORE INTO slack_thread_projects (thread_id, project) VALUES (?1, ?2)", params![id, p]).map_err(err)?;
    }
    Ok(())
}

/// Notes that the triager failed; the thread keeps no projects and replies go where they went.
pub fn set_slack_triage_error(conn: &Connection, id: i64, error: &str) -> Result<(), String> {
    conn.execute("UPDATE slack_threads SET triaged = 1, triage_error = ?2 WHERE id = ?1", params![id, error]).map(|_| ()).map_err(err)
}

/// Records the conversation the user brought Claude in as, which has been given every message up to `seen_ts`.
pub fn set_slack_agent(conn: &Connection, id: i64, item: i64, seen_ts: Option<&str>) -> Result<(), String> {
    conn.execute("UPDATE slack_threads SET agent_item = ?2, seen_ts = ?3 WHERE id = ?1", params![id, item, seen_ts]).map(|_| ()).map_err(err)
}

/// Moves the unseen line under the message at `ts`, which Claude has now been given.
pub fn set_slack_seen(conn: &Connection, id: i64, ts: &str) -> Result<(), String> {
    conn.execute("UPDATE slack_threads SET seen_ts = ?2 WHERE id = ?1", params![id, ts]).map(|_| ()).map_err(err)
}
