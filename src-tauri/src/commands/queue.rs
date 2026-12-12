use std::path::Path;

use rusqlite::Connection;
use tauri::{AppHandle, Manager, State};

use crate::db;
use crate::{Db, with_db};
use crate::commands::settings::identifier;
use crate::commands::prs::pr_action;
use crate::{agent, attachments, git, personas, queue, tmux, tools};

/// The project's queue in order (see queue.rs).
#[tauri::command]
pub(crate) async fn list_queue(app: AppHandle, project: String) -> Result<Vec<db::QueueItem>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::list(&app, &project)).await.map_err(|e| e.to_string())?
}

/// The project's archived items and conversations, newest first; discarded ones too with `deleted`.
#[tauri::command]
pub(crate) fn list_archived_queue(db: State<Db>, project: String, deleted: bool) -> Result<Vec<db::Archived>, String> {
    with_db(&db, |c| db::archived_queue_items(c, &project, deleted))
}

/// The project's archived items in figures, narrowed by `filters` (`db::project_metrics`).
#[tauri::command]
pub(crate) fn project_metrics(db: State<Db>, project: String, filters: db::MetricFilters) -> Result<db::Metrics, String> {
    with_db(&db, |c| db::project_metrics(c, &project, &filters))
}

/// The archived items behind one figure of `project_metrics` (`db::metric_items`).
#[tauri::command]
pub(crate) fn metric_items(db: State<Db>, project: String, filters: db::MetricFilters, figure: String) -> Result<Vec<db::Archived>, String> {
    with_db(&db, |c| db::metric_items(c, &project, &filters, &figure))
}

/// The project's archived items' tool calls by tool, narrowed by mode, model and archive dates (`db::tool_counts`).
#[tauri::command]
pub(crate) fn queue_tool_counts(db: State<Db>, project: String, mode: Option<String>, model: Option<String>, from: Option<String>, to: Option<String>) -> Result<Vec<db::ToolCount>, String> {
    with_db(&db, |c| db::tool_counts(c, &project, mode.as_deref(), model.as_deref(), from.as_deref(), to.as_deref()))
}

/// Every project's queue items and conversations; the page takes its workers from them and marks the unseen ones blue.
#[tauri::command]
pub(crate) async fn list_all_queue(app: AppHandle) -> Result<Vec<db::QueueItem>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::list_all(&app)).await.map_err(|e| e.to_string())?
}

/// Starts a conversation in the project, outside the queue, whose first message is `text` with `images` (paths
/// `save_attachment` returned), as the chat persona (`persona` may be None); returns its row, which list_all_queue lists.
#[tauri::command]
pub(crate) async fn start_conversation(app: AppHandle, project: String, text: String, images: Vec<String>, model: Option<String>, persona: Option<String>) -> Result<db::QueueItem, String> {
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
pub(crate) async fn queue_ahead(app: AppHandle, project: String) -> Result<Option<(String, usize)>, String> {
    tauri::async_runtime::spawn_blocking(move || queue::ahead(&app, &project)).await.map_err(|e| e.to_string())?
}

/// Whether project `project`'s queue is paused: no new worker starts in it until it is resumed.
#[tauri::command]
pub(crate) fn queue_paused(db: State<Db>, project: String) -> Result<bool, String> {
    Ok(with_db(&db, queue::paused)?.contains(&project))
}

/// Pauses or resumes project `project`'s queue; workers already running carry on either way.
#[tauri::command]
pub(crate) fn set_queue_paused(db: State<Db>, project: String, on: bool) -> Result<(), String> {
    with_db(&db, |c| queue::set_paused(c, &project, on))?;
    queue::nudge();
    Ok(())
}

/// How many queue items may be worked on at a time, and the "Agents at once" setting that bounds it.
#[tauri::command]
pub(crate) fn queue_working_limit(db: State<Db>) -> Result<(usize, usize), String> {
    with_db(&db, |c| {
        let max = queue::agents_at_once(c)?;
        Ok((queue::working_limit(c, max)?, max))
    })
}

/// Caps how many queue items are worked on at a time; lowering it stops new starts, running workers carry on.
#[tauri::command]
pub(crate) fn set_queue_working_limit(db: State<Db>, n: usize) -> Result<(), String> {
    with_db(&db, |c| queue::set_working_limit(c, n, queue::agents_at_once(c)?))?;
    queue::nudge();
    Ok(())
}

/// Starts a triager on an item already marked Triaging under `session`; a triager that cannot start marks it failed.
pub(crate) fn start_triager(app: &AppHandle, id: i64, session: &str) -> Result<(), String> {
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
pub(crate) async fn add_queue_item(app: AppHandle, project: String, text: String, images: Vec<String>, agent_written: Option<bool>) -> Result<(), String> {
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
pub(crate) async fn confirm_queue_item(app: AppHandle, id: i64) -> Result<(), String> {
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
pub(crate) fn queue_add(args: &[String]) -> Result<i64, String> {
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
pub(crate) fn queue_cleanup(args: &[String]) -> Result<i64, String> {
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
pub(crate) fn item_tick(args: &[String]) -> Result<(), String> {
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
pub(crate) fn worktree_cli(args: &[String]) -> Result<String, String> {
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
pub(crate) async fn retry_queue_item(app: AppHandle, id: i64) -> Result<(), String> {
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
pub(crate) fn retry_work(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::retry_work(c, id))?;
    with_db(&db, |c| db::add_event(c, id, "action", Some("restart")))?;
    queue::nudge();
    Ok(())
}

/// Gives the triager the user's note and the current brief; the new brief puts the item at the bottom of the queue.
#[tauri::command]
pub(crate) async fn revise_queue_item(app: AppHandle, id: i64, note: String) -> Result<(), String> {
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
pub(crate) fn hold_queue_item(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::set_queue_state(c, id, "hold"))
}

/// Moves a queued or held item to the bottom of another project's queue, on hold.
#[tauri::command]
pub(crate) fn move_queue_item_to_project(db: State<Db>, id: i64, project: String) -> Result<(), String> {
    with_db(&db, |c| db::move_queue_item_to_project(c, id, &project))?;
    // The old project's queue may now be free to start its next item.
    queue::nudge();
    Ok(())
}

/// Returns an item on hold to the queue, in the same place.
#[tauri::command]
pub(crate) fn unhold_queue_item(db: State<Db>, id: i64) -> Result<(), String> {
    with_db(&db, |c| db::set_queue_state(c, id, "queued"))?;
    queue::nudge();
    Ok(())
}

/// "Do it now": starts a queued or held item's worker at once, past its project's pause, the agent limit and the
/// project order (queue::force_start).
#[tauri::command]
pub(crate) async fn start_queue_item_now(app: AppHandle, id: i64) -> Result<(), String> {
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
pub(crate) fn set_queue_item_overnight(db: State<Db>, id: i64, on: bool) -> Result<(), String> {
    with_db(&db, |c| db::set_queue_overnight(c, id, on))?;
    queue::nudge();
    Ok(())
}

/// Adds an item at the front of a project's queue for pull request `number` in folder `cwd`: `kind` `checks` fixes its
/// failed checks, `conflict` resolves its conflicts, `change` makes the change `note` asks for (queue.rs `add_finishing`).
/// Returns `added`, `started` or `skipped`.
#[tauri::command]
pub(crate) async fn add_finishing_item(app: AppHandle, cwd: String, kind: String, number: i64, title: String, branch: String, note: String) -> Result<String, String> {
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
pub(crate) fn delete_queue_item(app: AppHandle, db: State<Db>, id: i64) -> Result<(), String> {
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
pub(crate) fn queue_brief(app: AppHandle, id: i64) -> String {
    queue::brief(&app, id)
}

/// One of an item's images, as a `data:` URL.
#[tauri::command]
pub(crate) fn queue_image(app: AppHandle, path: String) -> Result<String, String> {
    if !attachments::is_saved(&app, &path) {
        return Err("This image is no longer on the Mac.".into());
    }
    git::data_url(&std::fs::read(&path).map_err(|e| e.to_string())?)
}

/// Moves an item before `before`, or to the bottom when None.
#[tauri::command]
pub(crate) fn move_queue_item(db: State<Db>, id: i64, before: Option<i64>) -> Result<(), String> {
    with_db(&db, |c| db::move_queue_item(c, id, before))?;
    queue::nudge();
    Ok(())
}

/// Keeps a queue item from starting while the user has it selected (`on`), or lets it go (see queue::hold).
#[tauri::command]
pub(crate) fn select_queue_item(id: i64, on: bool) {
    queue::hold(id, on);
}

/// Ends a queue item's hold and its wait after its brief, so it starts as soon as a place is free (queue::start_now).
#[tauri::command]
pub(crate) fn start_queue_item(app: AppHandle, id: i64) -> Result<(), String> {
    queue::start_now(&app, id)
}

/// Changes an item's `model` (one of tmux::MODELS), `size` (one of queue::SIZES) or `persona` (a persona's name, or empty for none).
#[tauri::command]
pub(crate) fn set_queue_item(db: State<Db>, id: i64, field: String, value: String) -> Result<(), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fable_caller_adds_cleanup_items() {
        assert!(cleanup_allowed(Some("fable")).is_ok());
        for model in [Some("opus"), Some("sonnet"), Some("haiku"), None] {
            assert!(cleanup_allowed(model).unwrap_err().contains("harness queue add"));
        }
    }
}
