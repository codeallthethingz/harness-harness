//! A project's queue of work. Each item is the user's text and images plus a brief, which a triager writes: a short
//! `claude -p` run in the project's main folder that reads a little of the code and returns the brief as structured
//! output. Its opening (system prompt, tools, schema) is the same on every run so the prompt cache holds; all that
//! varies goes in the message, on stdin.
//!
//! Queued items then start as workers (`watch`): one `claude` per item in a tmux session of its own, up to the
//! "Agents at once" setting, taking projects in the order of the left-hand list (`to_start`). A worker reports by
//! writing a file whose first line is `done`, `failed` or `brief wrong`; Harness reads it, closes the worker, and
//! either removes the item (its pull request is open) or sends it back to the triager with the report.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::db::{self, QueueItem};
use crate::commands::settings::data_dir;
use crate::{accounts, home, personas, prompts, sessions, tmux, with_db, workspace, Db};

pub const SIZES: &[&str] = &["paper cut", "small", "large", "x-large"];
pub const CATEGORIES: &[&str] = &["bug", "feature", "chore"];
/// How much of the triager's newest step a row shows.
const STEP_CHARS: usize = 60;

const RULES: &str = prompts::text(include_str!("../../prompts/triager.md"));

/// The address a queue item's number is linked to, followed by its id; App.tsx `openTerminalLink` opens the item on a
/// click. It stays http(s) because the terminal drops links in other schemes.
const QUEUE_LINK: &str = "https://harness.invalid/queue/";

/// The rule every queue worker and conversation gets: queue item numbers are links that open the item in Harness.
fn queue_link_rules() -> String {
    prompts::fill(prompts::text(include_str!("../../prompts/queue-links.md")), &[("queue", QUEUE_LINK)])
}

/// Every worker's instructions after the project's own; the same on every start, so the prompt cache holds.
const WORKER_RULES: &str = prompts::text(include_str!("../../prompts/worker.md"));

/// Where an item Harness adds for a pull request's failed checks or conflicts goes in its project's queue (in position
/// order, each item's position and whether it is such an item): below the run of them at the top, above everything
/// else.
fn front_position(items: &[(i64, bool)]) -> i64 {
    items.iter().find(|(_, front)| !front).or(items.last()).map_or(1, |&(p, front)| if front { p + 1 } else { p })
}

/// The briefs Harness writes itself, for follow-up work on a pull request (`add_finishing`).
const DETACHED: &str = prompts::text(include_str!("../../prompts/briefs/detached.md"));
const CHECKS: &str = prompts::text(include_str!("../../prompts/briefs/checks.md"));
const CONFLICT: &str = prompts::text(include_str!("../../prompts/briefs/conflict.md"));
const CONFLICTS: &str = prompts::text(include_str!("../../prompts/briefs/conflicts.md"));
const CHANGE: &str = prompts::text(include_str!("../../prompts/briefs/change.md"));
const CHANGE_SAME_PR: &str = prompts::text(include_str!("../../prompts/briefs/change-same-pr.md"));
const DEKLONK: &str = prompts::text(include_str!("../../prompts/briefs/deklonk.md"));

/// What a worker on an open pull request's branch is told of the working tree Harness took for it: detached, because git
/// checks a branch out in only one tree and another tree (the user's, running the app) may have it.
fn detached(branch: &str) -> String {
    prompts::fill(DETACHED, &[("branch", branch)])
}

/// What the item's worker does to fix the failed checks `failing` on pull request `number`.
fn checks_brief(number: i64, title: &str, branch: &str, failing: &str) -> String {
    prompts::fill(CHECKS, &[("number", &number.to_string()), ("title", title), ("branch", branch), ("failing", failing), ("detached", &detached(branch))])
}

/// What a `conflict` item's worker does to resolve the conflicts of the pull requests `prs` with their base branches
/// (each one's `note`, when known), one after another, each in its own working tree (`worktree`) or, with none, in the
/// worker's, which has the first such one's branch checked out detached. One pull request with no tree of its own gets
/// a one-line brief: the worker's message names its branch and tree.
fn conflict_brief(prs: &[db::MergedPr]) -> String {
    if let [pr] = prs {
        if pr.worktree.is_none() {
            return prompts::fill(CONFLICT, &[("number", &pr.number.to_string())]);
        }
    }
    let list: String = prs
        .iter()
        .map(|pr| {
            let tree = pr.worktree.as_ref().map_or("your working tree".to_string(), |w| format!("its own working tree `{w}`"));
            let base = if pr.note.is_empty() { String::new() } else { format!(", base branch `{}`", pr.note) };
            format!("- #{} ({}): branch `{}`{base}, in {tree}\n", pr.number, pr.title, pr.branch)
        })
        .collect();
    let number = prs.first().map_or(String::new(), |pr| pr.number.to_string());
    let shared = prs.iter().find(|pr| pr.worktree.is_none()).map_or(String::new(), |pr| detached(&pr.branch));
    prompts::fill(CONFLICTS, &[("list", &list), ("number", &number), ("detached", &shared)])
}

/// What the item's worker does to make the change `instruction` on pull request `number`: it goes on the same pull request.
fn change_brief(number: i64, title: &str, branch: &str, instruction: &str) -> String {
    let number = number.to_string();
    let how = prompts::fill(CHANGE_SAME_PR, &[("number", &number), ("branch", branch)]);
    prompts::fill(CHANGE, &[("number", &number), ("title", title), ("instruction", instruction), ("detached", &detached(branch)), ("how", &how)])
}

/// What the item's worker does to run `/deklonk` on the files pull request `number` changed, in a pull request into its
/// branch `branch` (Production: `check_pr` adds it when the pull request opens).
fn deklonk_brief(number: i64, title: &str, branch: &str) -> String {
    prompts::fill(DEKLONK, &[("number", &number.to_string()), ("title", title), ("branch", branch), ("detached", &detached(branch))])
}

/// The texts of the unticked boxes (`- [ ] …` lines) of a ticket's brief.
fn unchecked_boxes(brief: &str) -> Vec<&str> {
    boxes(brief).filter(|b| !b.1).map(|b| b.2).collect()
}

/// Adds an item at the front of the queue of the project with folder `folder`, for pull request `number` there (a
/// `change` goes through triage there first, which holds back the items below it: see `to_start`):
/// `kind` is `checks` (fix its failed checks, `note` naming them), `conflict` (resolve its conflicts), `change` (make the
/// change `note` asks for), `deklonk` (run `/deklonk` on it, in a pull request into its branch; one per pull request
/// ever, archived or not). `merged` is refused: Harness cleans up after a merge itself. Nothing is added when the folder is no
/// project's, when an item for the same pull request and event exists, or, for checks, when any item has the pull
/// request or its branch (a worker kept for it gets a checks failure from `check_pr`). Every `change` is added. A
/// conflict item that exists already and has no worker is started at once instead, whatever the project's pause.
/// A conflict also finds the rest: every other open pull request of the user's that conflicts joins the same item.
/// Returns `added`, `started` or `skipped`, for pull request `number`.
pub fn add_finishing(app: &AppHandle, folder: &str, kind: &str, number: i64, title: &str, branch: &str, note: &str) -> Result<&'static str, String> {
    // Read before the first add, which wakes the queue, so the rest join before its worker can start. A few seconds old
    // will do: the conflicts a merge finds come in one after another, right after `update_open` read them.
    let rest = if kind == "conflict" { crate::git::conflicting_open(Path::new(folder), Duration::from_secs(10)) } else { Vec::new() };
    let s = |pr: &Value, k: &str| pr[k].as_str().unwrap_or_default().to_string();
    // The Resolve conflicts button sends no base branch; the list has it.
    let base = rest.iter().find(|pr| pr["number"].as_i64() == Some(number)).map(|pr| s(pr, "baseRefName")).filter(|b| note.is_empty() && !b.is_empty());
    let done = add_one(app, folder, kind, number, title, branch, base.as_deref().unwrap_or(note), true)?;
    for pr in &rest {
        match pr["number"].as_i64() {
            Some(n) if n != number => {
                add_one(app, folder, kind, n, &s(pr, "title"), &s(pr, "headRefName"), &s(pr, "baseRefName"), false)?;
            }
            _ => {}
        }
    }
    Ok(done)
}

/// `add_finishing` for the one pull request `number`; a conflict item that has it already is started only when `start`.
#[allow(clippy::too_many_arguments)]
fn add_one(app: &AppHandle, folder: &str, kind: &str, number: i64, title: &str, branch: &str, note: &str, start: bool) -> Result<&'static str, String> {
    let db = app.state::<Db>();
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    let Some(project) = projects.iter().find(|p| p.folders.iter().any(|f| f.path == folder)) else { return Ok("skipped") };
    // The working tree is a slot taken when the worker starts (`start_worker`).
    let pr = db::MergedPr { number, title: title.to_string(), branch: branch.to_string(), note: note.to_string(), into_branch: None, worktree: None };
    let (text, md, model) = match kind {
        "conflict" => (
            prs_text(std::slice::from_ref(&pr)),
            conflict_brief(std::slice::from_ref(&pr)),
            // Opus, not sonnet: a conflict is resolved by reading what both sides meant.
            "opus",
        ),
        // Opus, not sonnet: the cause of a failed check is not known yet.
        "checks" => (format!("Fix the failed checks of pull request #{number}: {title}"), checks_brief(number, title, branch, note), "opus"),
        "change" => {
            (format!("Pull request #{number}: {note}"), change_brief(number, title, branch, note), "opus")
        }
        "deklonk" => (format!("Run /deklonk on pull request #{number}: {title}"), deklonk_brief(number, title, branch), "opus"),
        _ => return Err(format!("No item is added for {kind}.")),
    };
    // A change is follow-up work in the user's words, and a deklonk item needs a model picked for the code it cleans, so a
    // triager briefs them, starting from Harness's brief; checks and conflict items follow fixed steps and are queued as written.
    let triager = matches!(kind, "change" | "deklonk").then(|| uuid::Uuid::new_v4().to_string());
    let added = with_db(&db, |c| {
        let items = db::queue_items(c, &project.id)?;
        let taken = taken_by(&items, kind, folder, number, branch);
        if let Some(i) = taken.filter(|i| start && kind == "conflict" && i.state == "queued" && i.worker_pane.is_none()) {
            return Ok(Err(i.id));
        }
        // Its item reports with its own pull request's number, so it no longer covers this one: found by its parent.
        let deklonked = || -> Result<bool, String> {
            Ok(match db::item_for_pr(c, folder, number)? {
                Some(ticket) => db::deklonk_of(c, ticket, false)?.is_some(),
                None => false,
            })
        };
        if taken.is_some() || kind == "deklonk" && deklonked()? {
            return Ok(Ok(None));
        }
        if let Some(waiting) = waiting(&items, kind, folder) {
            let prs = [waiting.merged_prs.as_slice(), std::slice::from_ref(&pr)].concat();
            // False when its worker started in between: then the pull request gets an item of its own below.
            if db::update_merged_item(c, waiting.id, &prs_text(&prs), &prs)? {
                return Ok(Ok(Some((waiting.id, conflict_brief(&prs)))));
            }
        }
        let at = front_position(&items.iter().map(|i| (i.position, i.kind.is_some())).collect::<Vec<_>>());
        let item = db::NewFinishing {
            project: &project.id,
            position: at,
            kind,
            text: &text,
            model,
            branch: Some(branch),
            worktree: None,
            number,
            folder,
            triager: triager.as_deref(),
            merged: (kind == "conflict").then_some(&pr),
        };
        db::add_finishing_item(c, &item).map(|id| Ok(Some((id, md.clone()))))
    })?;
    // Outside `with_db`: `force_start` takes its own locks.
    let added = match added {
        Err(id) => return force_start(app, id).map(|_| "started"),
        Ok(added) => added,
    };
    let Some((id, md)) = added else { return Ok("skipped") };
    let dir = brief_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not save the brief: {e}"))?;
    std::fs::write(brief_path(app, id)?, md).map_err(|e| format!("Could not save the brief: {e}"))?;
    match &triager {
        Some(session) => crate::commands::queue::start_triager(app, id, session)?,
        None => nudge(),
    }
    Ok("added")
}

/// The item that keeps `add_finishing` from adding a `kind` item for pull request `number` in `folder`: one of the same
/// kind for it, or, for checks, any item with the pull request or its branch `branch`. None for a `change`.
fn taken_by<'a>(items: &'a [QueueItem], kind: &str, folder: &str, number: i64, branch: &str) -> Option<&'a QueueItem> {
    if kind == "change" {
        return None;
    }
    let same_pr = |i: &&QueueItem| covers(i, folder, number);
    items.iter().filter(same_pr).find(|i| i.kind.as_deref() == Some(kind) || kind == "checks")
        .or_else(|| items.iter().find(|i| kind == "checks" && i.branch.as_deref() == Some(branch)))
}

/// One `conflict` item per repository while it waits: a conflicting pull request joins the queued one in `folder`
/// whose worker has not started.
fn waiting<'a>(items: &'a [QueueItem], kind: &str, folder: &str) -> Option<&'a QueueItem> {
    items.iter().find(|i| {
        kind == "conflict"
            && i.kind.as_deref() == Some(kind)
            && i.pr_folder.as_deref() == Some(folder)
            && i.state == "queued"
            && i.worker_pane.is_none()
            && !i.merged_prs.is_empty()
    })
}

/// The text of a `conflict` item resolving the conflicts of `prs`.
fn prs_text(prs: &[db::MergedPr]) -> String {
    match prs {
        [pr] => format!("Resolve the conflicts of pull request #{}: {}", pr.number, pr.title),
        _ => format!(
            "Resolve the conflicts of pull requests {}: {}",
            prs.iter().map(|p| format!("#{}", p.number)).collect::<Vec<_>>().join(", "),
            prs.iter().map(|p| p.title.as_str()).collect::<Vec<_>>().join("; ")
        ),
    }
}

/// Whether item `i` is about pull request `number` in `folder`: its own, or one of those a combined clean-up covers.
fn covers(i: &QueueItem, folder: &str, number: i64) -> bool {
    i.pr_folder.as_deref() == Some(folder) && (i.pr_number == Some(number) || i.merged_prs.iter().any(|p| p.number == number))
}

/// The project's main folder, where its triagers start: its first folder, else its own folder under the home folder.
fn main_folder(app: &AppHandle, project: &db::Project) -> Result<String, String> {
    match project.folders.first() {
        Some(f) => Ok(f.path.clone()),
        None => Ok(workspace::ensure(&home(app)?, &project.id)?.to_string_lossy().into_owned()),
    }
}

fn brief_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("queue-briefs"))
}

fn brief_path(app: &AppHandle, id: i64) -> Result<PathBuf, String> {
    Ok(brief_dir(app)?.join(format!("{id}.md")))
}

/// The brief's long text: its files and approach, in markdown. Empty before the triager has written one.
pub fn brief(app: &AppHandle, id: i64) -> String {
    brief_path(app, id).and_then(|p| std::fs::read_to_string(p).map_err(|e| e.to_string())).unwrap_or_default()
}

pub fn remove_brief(app: &AppHandle, id: i64) {
    if let Ok(p) = brief_path(app, id) {
        let _ = std::fs::remove_file(p);
    }
}

/// The files listed under a brief's `## Files`.
fn brief_files(brief: &str) -> Vec<&str> {
    brief
        .split("## ")
        .find_map(|s| s.strip_prefix("Files\n"))
        .map(|s| s.lines().filter_map(|l| l.strip_prefix("- ")).collect())
        .unwrap_or_default()
}

/// The files listed in item `id`'s brief.
fn files(app: &AppHandle, id: i64) -> Vec<String> {
    brief_files(&brief(app, id)).into_iter().map(String::from).collect()
}

/// Whether two briefs' file lines (`path (part, part)`) change the same part of a file: both name one path, and
/// either line names no parts or the two share one. A brief with no files overlaps nothing.
/// shortcut: parts are matched as text, so one function named two ways does not block; use a model call if that bites.
fn same_part(a: &[String], b: &[String]) -> bool {
    let split = |l: &str| -> (String, Vec<String>) {
        let l = l.trim().trim_matches('`');
        match l.split_once(" (") {
            Some((path, rest)) => (
                path.trim().trim_matches('`').to_string(),
                rest.trim_end_matches(')').split(',').map(|p| p.trim().trim_matches('`').to_string()).filter(|p| !p.is_empty()).collect(),
            ),
            None => (l.to_string(), Vec::new()),
        }
    };
    a.iter().map(|l| split(l)).any(|(pa, xa)| {
        b.iter().map(|l| split(l)).any(|(pb, xb)| pa == pb && (xa.is_empty() || xb.is_empty() || xa.iter().any(|x| xb.contains(x))))
    })
}

/// Sets each queued item's `overlaps` to the running items whose briefs change the same part of a file, as
/// `to_start` decides it now; nothing about blocking is stored.
fn fill_overlaps(app: &AppHandle, items: &mut [QueueItem]) {
    let working: Vec<(i64, Vec<String>)> = items.iter().filter(|i| i.state == "working").map(|i| (i.id, files(app, i.id))).collect();
    if working.is_empty() {
        return;
    }
    for item in items.iter_mut().filter(|i| i.state == "queued") {
        let mine = files(app, item.id);
        item.overlaps = working.iter().filter(|(_, f)| same_part(&mine, f)).map(|(id, _)| *id).collect();
    }
}

/// The project's queue, each triaging item with its triager's newest step.
pub fn list(app: &AppHandle, project: &str) -> Result<Vec<QueueItem>, String> {
    let db = app.state::<Db>();
    let mut items = with_db(&db, |c| db::queue_items(c, project))?;
    fill_overlaps(app, &mut items);
    let (waits, now) = (WAITS.lock().unwrap_or_else(|e| e.into_inner()), Instant::now());
    for item in items.iter_mut().filter(|i| i.state == "queued") {
        item.wait = waits.get(&item.id).filter(|&&t| t > now).map(|&t| (t - now).as_millis().div_ceil(1000) as u64);
    }
    drop(waits);
    if items.iter().any(|i| i.state == "triaging") {
        let project = with_db(&db, |c| db::list_projects(c, true))?.into_iter().find(|p| p.id == project);
        let dir = match project {
            Some(p) => sessions::records_dir(&home(app)?.join(".claude"), &main_folder(app, &p)?),
            None => return Ok(items),
        };
        for item in items.iter_mut().filter(|i| i.state == "triaging") {
            if let Some(s) = &item.triager_session_id {
                item.step = sessions::last_tool(&dir.join(format!("{s}.jsonl")), STEP_CHARS);
            }
        }
    }
    Ok(items)
}

/// Every project's queue items, each running worker's and conversation's `step` set to the description of its newest
/// tool call (`sessions::last_intent`), not the command, which
/// the page shows under its name as what it is doing now.
pub fn list_all(app: &AppHandle) -> Result<Vec<QueueItem>, String> {
    let db = app.state::<Db>();
    let mut items = with_db(&db, db::all_queue_items)?;
    fill_overlaps(app, &mut items);
    let deklonks: Vec<(i64, i64)> = items.iter().filter(|i| i.kind.as_deref() == Some("deklonk")).filter_map(|i| Some((i.parent_id?, i.id))).collect();
    for item in &mut items {
        item.deklonk = deklonks.iter().find(|(parent, _)| *parent == item.id).map(|(_, id)| *id);
    }
    if !items.iter().any(|i| matches!(i.state.as_str(), "working" | "checks" | "talking")) {
        return Ok(items);
    }
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let claude = home(app)?.join(".claude");
    for item in items.iter_mut().filter(|i| matches!(i.state.as_str(), "working" | "checks" | "talking")) {
        // Workers and conversations run in the project's main folder (`start_worker`), so their transcript is there.
        let (Some(s), Some(p)) = (&item.worker_session_id, projects.iter().find(|p| p.id == item.project_id)) else { continue };
        let dir = sessions::records_dir(&claude, &main_folder(app, p)?);
        let path = dir.join(format!("{s}.jsonl"));
        item.step = sessions::last_intent(&path, STEP_CHARS);
        (item.agent_working, item.agent_asking, item.agent_asked, item.agent_tokens) = sessions::turn(&dir, s);
        // A permission prompt is never in the transcript: read it from the pane, as notify.rs `check_sessions` does.
        if !item.agent_asking {
            if let Some(pane) = &item.worker_pane {
                item.agent_asking = if crate::agent::is_json(pane) {
                    with_db(&db, |c| crate::agent::pending(c, pane)).is_ok_and(|r| !r.is_empty())
                } else {
                    crate::tmux::prompting(pane).unwrap_or(false)
                };
            }
        }
    }
    Ok(items)
}

/// Starts a triager for the item, which must already be Triaging under `triager_session_id`, on its own thread.
pub fn start(app: &AppHandle, id: i64, triager_session_id: &str) -> Result<(), String> {
    let db = app.state::<Db>();
    let item = with_db(&db, |c| db::queue_item(c, id))?;
    let project = with_db(&db, |c| db::list_projects(c, true))?
        .into_iter()
        .find(|p| p.id == item.project_id)
        .ok_or("This item's project no longer exists.")?;
    let personas = with_db(&db, personas::load)?.personas;
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &crate::commands::settings::usage_dir(app)?))?;
    let token = accounts::token_for(&account)?;
    let folder = main_folder(app, &project)?;
    let attachments = data_dir(app)?.join("attachments");

    let mut rules = format!("{RULES}\n\nPersonas (name, own model, what it is for):\n");
    for p in &personas {
        let model = if p.model.is_empty() { "the session's" } else { p.model.as_str() };
        rules.push_str(&format!("- {} ({model}): {}\n", p.name, p.description.replace('\n', " ")));
    }
    let names: Vec<&str> = personas.iter().map(|p| p.name.as_str()).chain([""]).collect();
    let schema = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "description": { "type": "string" },
            "files": { "type": "array", "items": { "type": "string" } },
            "approach": { "type": "string" },
            "persona": { "enum": names },
            "model": { "enum": tmux::MODELS },
            "model_reason": { "type": "string" },
            "size": { "enum": SIZES },
            "category": { "enum": CATEGORIES },
        },
        "required": ["name", "description", "files", "approach", "persona", "model", "model_reason", "size", "category"],
        "additionalProperties": false,
    });

    let message = message(app, &item);
    let transcript = sessions::records_dir(&home(app)?.join(".claude"), &folder).join(format!("{triager_session_id}.jsonl"));
    let schema = schema.to_string();
    let session = triager_session_id.to_string();
    // Starts the triager on Opus, or on tmux::MODELS[m] after a retry; --fallback-model covers a busy model, and the models below it in order.
    let spawn = move |m: usize| {
        let mut cmd = Command::new("claude");
        cmd.current_dir(&folder)
            .args(["-p", "--session-id", &session, "--model", tmux::MODELS[m]])
            .args(["--output-format", "json", "--json-schema", &schema])
            .args(["--tools", "Read,Grep,Glob", "--permission-mode", "dontAsk"])
            .args(["--strict-mcp-config", "--disable-slash-commands", "--exclude-dynamic-system-prompt-sections"])
            .args(["--append-system-prompt", &rules])
            .arg("--add-dir")
            .arg(&attachments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if m + 1 < tmux::MODELS.len() {
            cmd.args(["--fallback-model", &tmux::MODELS[m + 1..].join(",")]);
        }
        if let Some(t) = &token {
            cmd.env("CLAUDE_CODE_OAUTH_TOKEN", t);
        }
        cmd.spawn().map_err(|e| format!("Could not start Claude Code: {e}"))
    };
    let first = tmux::MODELS.iter().position(|m| *m == "opus").unwrap_or(0);
    let mut child = spawn(first)?;
    let app = app.clone();
    let triager_session_id = triager_session_id.to_string();
    // shortcut: a triager runs to its end even if its item is deleted meanwhile; its result is then dropped.
    std::thread::spawn(move || {
        let mut m = first;
        let result = loop {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(message.as_bytes());
            }
            let out = child.wait_with_output();
            let result = out.map_err(|e| e.to_string()).and_then(|o| finish(&app, id, &triager_session_id, &o.stdout, &o.stderr));
            match result {
                Err(e) if m + 1 < tmux::MODELS.len() && model_unavailable(&e) => {
                    m += 1;
                    // The failed run's transcript holds the session id, which Claude Code refuses to reuse while it exists.
                    let _ = std::fs::remove_file(&transcript);
                    match spawn(m) {
                        Ok(c) => child = c,
                        Err(e) => break Err(e),
                    }
                }
                r => break r,
            }
        };
        save_usage(&app, id, "triager", &transcript);
        if let Err(e) = result {
            let _ = with_db(&app.state::<Db>(), |c| db::fail_triage(c, id, &triager_session_id, &e));
        }
        nudge();
    });
    Ok(())
}

/// At app start: runs the triager again on each item whose triager failed, once and one at a time, so a
/// triage that always fails stays failed with its Retry button.
pub fn retry_failed(app: &AppHandle) {
    let db = app.state::<Db>();
    let Ok(ids) = with_db(&db, db::failed_triages) else { return };
    for id in ids {
        // The user may have deleted or retried it since the list was read.
        if !with_db(&db, |c| db::queue_item(c, id)).is_ok_and(|i| i.state == "failed") {
            continue;
        }
        let session = uuid::Uuid::new_v4().to_string();
        if with_db(&db, |c| db::start_triage(c, id, &session, None)).is_err() || crate::commands::queue::start_triager(app, id, &session).is_err() {
            continue;
        }
        // The next starts once this triager has written its brief or failed, or the item was deleted or taken by a Retry.
        while with_db(&db, |c| db::queue_item(c, id)).is_ok_and(|i| i.state == "triaging" && i.triager_session_id.as_deref() == Some(session.as_str())) {
            std::thread::sleep(Duration::from_secs(2));
        }
    }
}

/// Whether a triager failed because its model cannot be used on this account (no access, or out of usage credits),
/// so the next model down should try.
fn model_unavailable(error: &str) -> bool {
    let e = error.to_lowercase();
    ["out of usage credits", "switch to another model", "unrecognized_model", "not available", "do not have access", "don't have access", "may not have access"]
        .iter()
        .any(|p| e.contains(p))
}

/// What a triager's message adds after the item: a worker's report on the current brief, the user's note on it, or
/// that Harness wrote it for follow-up work on an open pull request.
const TRIAGE_REPORT: &str = prompts::text(include_str!("../../prompts/messages/triage-report.md"));
const TRIAGE_NOTE: &str = prompts::text(include_str!("../../prompts/messages/triage-note.md"));
const TRIAGE_FOLLOW_UP: &str = prompts::text(include_str!("../../prompts/messages/triage-follow-up.md"));
const TRIAGE_AGENT_WRITTEN: &str = prompts::text(include_str!("../../prompts/messages/triage-agent-written.md"));

/// What varies from run to run, after the fixed opening: the item, its images, and on a revision the note and the
/// current brief. The rest of the queue is left out, so no brief copies what blocks it; `to_start` works that out.
fn message(app: &AppHandle, item: &QueueItem) -> String {
    let mut m = format!("The item to triage:\n\n{}\n", item.text.trim());
    if !item.images.is_empty() {
        m.push_str("\nImages that come with it; Read each one:\n");
        item.images.iter().for_each(|i| m.push_str(&format!("- {i}\n")));
    }
    let current = || {
        format!(
            "The current brief:\n\nDescription: {}\nPersona: {}\nModel: {} ({})\nSize: {}\nCategory: {}\n\n{}\n",
            item.description.as_deref().unwrap_or_default(),
            item.persona.as_deref().filter(|p| !p.is_empty()).unwrap_or("none"),
            item.model.as_deref().unwrap_or_default(),
            item.model_reason.as_deref().unwrap_or_default(),
            item.size.as_deref().unwrap_or_default(),
            item.category.as_deref().unwrap_or_default(),
            brief(app, item.id).trim(),
        )
    };
    if let Some(report) = &item.worker_report {
        m.push('\n');
        m.push_str(&prompts::fill(TRIAGE_REPORT, &[("report", report.trim()), ("current", &current())]));
    } else if let Some(note) = &item.note {
        m.push('\n');
        m.push_str(&prompts::fill(TRIAGE_NOTE, &[("note", note.trim()), ("current", &current())]));
    } else if item.kind.is_some() {
        m.push('\n');
        m.push_str(&prompts::fill(TRIAGE_FOLLOW_UP, &[("current", &current())]));
    }
    if item.agent_written {
        m.push('\n');
        m.push_str(TRIAGE_AGENT_WRITTEN);
    }
    m
}

/// Saves the brief from the triager's output, or returns why there is none.
fn finish(app: &AppHandle, id: i64, triager_session_id: &str, stdout: &[u8], stderr: &[u8]) -> Result<(), String> {
    let out: Value = serde_json::from_slice(stdout).map_err(|_| {
        let err = String::from_utf8_lossy(stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it gave no answer");
        format!("The triager stopped: {last}")
    })?;
    let b = &out["structured_output"];
    if out["is_error"] == true || !b.is_object() {
        let why = out["result"].as_str().filter(|r| !r.is_empty()).unwrap_or("it returned no brief");
        return Err(format!("The triager failed: {why}"));
    }
    let text = |k: &str| b[k].as_str().unwrap_or_default().trim().to_string();
    let files: Vec<String> = b["files"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).map(|f| format!("- {f}\n")).collect();
    let md = format!("## Files\n{}\n## Approach\n{}\n", files.concat(), text("approach"));
    let dir = brief_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not save the brief: {e}"))?;
    // Under a new name and renamed only once the row takes it, so a dropped run never replaces a kept brief.
    let tmp = dir.join(format!("{id}-{triager_session_id}.md"));
    std::fs::write(&tmp, md).map_err(|e| format!("Could not save the brief: {e}"))?;
    let brief = db::Brief {
        name: &text("name"),
        description: &text("description"),
        persona: &text("persona"),
        model: &text("model"),
        model_reason: &text("model_reason"),
        size: &text("size"),
        category: &text("category"),
    };
    let db = app.state::<Db>();
    let kept = with_db(&db, |c| {
        let kept = db::finish_triage(c, id, triager_session_id, &brief)?;
        // Inside the lock, so the list never shows the new brief's row with the old file.
        if kept {
            std::fs::rename(&tmp, brief_path(app, id)?).map_err(|e| format!("Could not save the brief: {e}"))?;
        }
        Ok(kept)
    });
    if !matches!(kept, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
    } else {
        WAITS.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Instant::now() + WAIT);
        std::thread::spawn(|| {
            std::thread::sleep(WAIT);
            nudge();
        });
    }
    kept.map(|_| ())
}

/// How long a newly briefed item stays out of workers' reach, so the user sees it and can decide on it first.
pub const WAIT: Duration = Duration::from_secs(30);
/// When each newly briefed item may start. In memory: after a restart, every item has been on screen long enough.
static WAITS: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(Default::default);
/// The items the user has selected in the queue, which no worker takes until let go. In memory, so a quit or a
/// closed window never leaves an item held for good.
static HELD: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Default::default);

/// Whether a worker may take item `id` now: it is not held and its wait (`WAIT`) has ended.
fn ready(id: i64, held: &HashSet<i64>, waits: &HashMap<i64, Instant>, now: Instant) -> bool {
    !held.contains(&id) && waits.get(&id).map_or(true, |&t| t <= now)
}

/// Holds item `id` out of workers' reach while the user has it selected, or lets it go; the rest of its wait still runs.
pub fn hold(id: i64, on: bool) {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if on {
        held.insert(id);
    } else {
        held.remove(&id);
    }
    drop(held);
    nudge();
}

/// The user dragged item `id` to Working: it ends its hold and wait, goes to the top of its project's queue to run
/// now, and starts as soon as a place is free.
pub fn start_now(app: &AppHandle, id: i64) -> Result<(), String> {
    let db = app.state::<Db>();
    with_db(&db, |c| {
        let item = db::queue_item(c, id)?;
        let first = db::queue_items(c, &item.project_id)?.first().map(|i| i.id).filter(|&f| f != id);
        db::set_queue_overnight(c, id, false)?;
        db::move_queue_item(c, id, first)
    })?;
    WAITS.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    hold(id, false);
    Ok(())
}

/// "Do it now": starts a worker for item `id` at once, whatever its project's pause, the "Agents at once" limit and the
/// project's place in the list, none of which `start_worker` looks at (they live in `to_start`).
pub fn force_start(app: &AppHandle, id: i64) -> Result<(), String> {
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, false))?;
    start_worker(app, &projects, id).inspect_err(|_| remove_worker_files(app, id))
}

/// Held for the whole of a worker's start, so `step` and `force_start` never start two workers for one item.
static STARTING: Mutex<()> = Mutex::new(());

/// The "Agents at once" setting: how many workers run at the same time, across all projects.
pub const AGENTS_AT_ONCE: &str = "agents_at_once";

/// The setting's value; until the user sets it, one worker per 4 GB of installed memory, at least one.
pub fn agents_at_once(c: &rusqlite::Connection) -> Result<usize, String> {
    if let Some(n) = db::get_setting(c, AGENTS_AT_ONCE)?.and_then(|v| v.parse().ok()).filter(|&n: &usize| n > 0) {
        return Ok(n);
    }
    let out = Command::new("sysctl").args(["-n", "hw.memsize"]).output().map_err(|e| e.to_string())?;
    let bytes: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0);
    Ok(((bytes >> 30) / 4).max(1) as usize)
}

/// The setting that holds the ids of the projects whose queue is paused, as a JSON list: no new worker starts in them,
/// running ones carry on, and they do not hold lower projects back.
const QUEUE_PAUSED: &str = "queue_paused_projects";

pub fn paused(c: &rusqlite::Connection) -> Result<Vec<String>, String> {
    let saved = db::get_setting(c, QUEUE_PAUSED)?;
    Ok(saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()?.unwrap_or_default())
}

/// Pauses or resumes project `project`'s queue.
pub fn set_paused(c: &rusqlite::Connection, project: &str, on: bool) -> Result<(), String> {
    let mut list: Vec<String> = paused(c)?.into_iter().filter(|p| p != project).collect();
    if on {
        list.push(project.to_string());
    }
    db::set_setting(c, QUEUE_PAUSED, &serde_json::to_string(&list).map_err(|e| e.to_string())?)
}

/// The setting that caps how many queue items are worked on at a time, under "Agents at once"; unset means no cap.
const WORKING_LIMIT: &str = "queue_working_limit";

/// How many queue items may be worked on at a time: the saved cap, never more than "Agents at once" (`max`).
pub fn working_limit(c: &rusqlite::Connection, max: usize) -> Result<usize, String> {
    Ok(db::get_setting(c, WORKING_LIMIT)?.and_then(|v| v.parse().ok()).map_or(max, |n: usize| n.min(max)))
}

/// Saves the cap, clamped to `max`; 0 starts nothing.
pub fn set_working_limit(c: &rusqlite::Connection, n: usize, max: usize) -> Result<(), String> {
    db::set_setting(c, WORKING_LIMIT, &n.min(max).to_string())
}

/// Items that hold lower projects back until they leave the queue: any state but a conversation or an item it proposed
/// that the user has not added yet. Overnight items do not, so that a running one does not stop the next one at night.
fn holds(i: &QueueItem) -> bool {
    // A `merged` clean-up saved before Harness cleaned up after merges itself never starts, so it holds nothing.
    !matches!(i.state.as_str(), "talking" | "proposed") && !i.overnight && i.kind.as_deref() != Some("merged")
}

/// The local hours, from `NIGHT_START` up to `NIGHT_END`, in which an overnight item may start.
const NIGHT_START: i32 = 3;
const NIGHT_END: i32 = 7;

/// Whether the local time is inside the night window.
fn night() -> bool {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() && (NIGHT_START..NIGHT_END).contains(&tm.tm_hour)
}

/// Which queued items start now, given every item (each project's in queue order), the projects in the order of the
/// left-hand list, and the limit on workers. Only the first project with an item that `holds` and the project directly
/// below it in `projects` (whether or not it has items) start any, until every such item of the first has left its
/// queue: spare places do not pass to a project lower than those two. The first project's items take free places
/// before the second's. Within each, the items are walked in the user's order and every free place is used: a queued item starts when it is `ready` (not held, nor newly briefed) and
/// changes no part of a file that a running item or one started in this pass does; one that cannot is passed over. A
/// draft (`triaging`) or paused (`hold`) item stops every item below it; others do not. An overnight item takes no place
/// in the order until it runs: when `night` is true and no project has an item that holds, the first overnight queued
/// item (project order, then queue order) starts instead. Also returns that first project and its count of items that hold.
/// shortcut: workers kept while their checks run (`checks`) take no place, so more panes than the limit may be open;
/// count them if memory runs short. `files` gives the file lines of an item's brief (`same_part`).
pub fn to_start(
    projects: &[String],
    items: &[QueueItem],
    limit: usize,
    night: bool,
    ready: &dyn Fn(i64) -> bool,
    files: &dyn Fn(i64) -> Vec<String>,
) -> (Vec<i64>, Option<(String, usize)>) {
    let busy: Vec<&QueueItem> = items.iter().filter(|i| i.state == "working").collect();
    let can_start = |i: &QueueItem, picked: &[&QueueItem]| {
        i.state == "queued" && busy.len() + picked.len() < limit && ready(i.id) && !busy.iter().chain(picked).any(|b| same_part(&files(i.id), &files(b.id)))
            // A clean-up item saved before Harness cleaned up after merges itself never starts.
            && i.kind.as_deref() != Some("merged")
    };
    let Some(first) = projects.iter().find(|p| items.iter().any(|i| &i.project_id == *p && holds(i))) else {
        if !night {
            return (Vec::new(), None);
        }
        let next = projects.iter().find_map(|p| items.iter().find(|i| &i.project_id == p && i.overnight && i.state == "queued"));
        return (next.filter(|i| can_start(i, &[])).map(|i| i.id).into_iter().collect(), None);
    };
    let count = items.iter().filter(|i| &i.project_id == first && holds(i)).count();
    let at = projects.iter().position(|p| p == first).unwrap_or(0);
    let mut picked: Vec<&QueueItem> = Vec::new();
    for project in projects.iter().skip(at).take(2) {
        // A conversation, an item it proposed that the user has not added yet, and an overnight item not yet running
        // take no place in the order.
        for i in items.iter().filter(|i| &i.project_id == project && !matches!(i.state.as_str(), "talking" | "proposed") && !(i.overnight && i.state != "working")) {
            if matches!(i.state.as_str(), "triaging" | "hold") {
                break;
            }
            if can_start(i, &picked) {
                picked.push(i);
            }
        }
    }
    (picked.iter().map(|i| i.id).collect(), Some((first.clone(), count)))
}

/// For project `project`'s column: the project ahead of it whose queue must empty first, with its count of items left
/// in that queue, when nothing of this project runs and it has items waiting to start.
pub fn ahead(app: &AppHandle, project: &str) -> Result<Option<(String, usize)>, String> {
    let db = app.state::<Db>();
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    let items = with_db(&db, db::all_queue_items)?;
    let stopped = with_db(&db, paused)?;
    if stopped.iter().any(|p| p == project) {
        return Ok(None);
    }
    let ids: Vec<String> = projects.iter().map(|p| p.id.clone()).filter(|p| !stopped.contains(p)).collect();
    let mine = |i: &&QueueItem| i.project_id == project;
    if items.iter().filter(mine).any(|i| i.state == "working") || !items.iter().filter(mine).any(|i| i.state == "queued") {
        return Ok(None);
    }
    // The project directly below the first one with items is not waiting for it: the two share the workers.
    let second = |id: &String| ids.iter().position(|p| p == id).and_then(|at| ids.get(at + 1)).is_some_and(|p| p == project);
    Ok(match to_start(&ids, &items, usize::MAX, false, &|_| true, &|_| Vec::new()).1 {
        Some((id, n)) if id != project && !second(&id) => projects.into_iter().find(|p| p.id == id).map(|p| (p.name, n)),
        _ => None,
    })
}

/// Wakes `watch` at once rather than at its next tick.
static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Asks `watch` to look at the queues now: an item was queued, a worker ended, the setting changed.
pub fn nudge() {
    *WAKE.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    WAKE.1.notify_one();
}

/// Looks at every queue when Harness starts, when nudged, and every few seconds, which also catches a reordered
/// project list and a worker's pane closing: reads workers' reports, then starts what `to_start` says.
pub fn watch(app: AppHandle) {
    std::thread::spawn(move || {
        loop {
            if let Err(e) = step(&app) {
                eprintln!("queue: {e}");
            }
            let woken = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut woken = WAKE.1.wait_timeout_while(woken, Duration::from_secs(5), |w| !*w).map(|(w, _)| w).unwrap_or_else(|e| e.into_inner().0);
            *woken = false;
        }
    });
}

fn step(app: &AppHandle) -> Result<(), String> {
    // First, so no check below takes an agent that died (a Mac sleep, a crash, a quit) for a worker that stopped.
    restart_agents(app);
    // Without tmux's list, every worker would look gone.
    let Some(mut live) = sessions::live_panes() else { return Ok(()) };
    live.extend(crate::agent::live());
    let db = app.state::<Db>();
    // Cleanup items a conversation added from outside the app (main.rs `queue_cleanup`) wait here for a triager.
    for id in with_db(&db, db::untriaged)? {
        let session = uuid::Uuid::new_v4().to_string();
        with_db(&db, |c| db::start_triage(c, id, &session, None))?;
        crate::commands::queue::start_triager(app, id, &session)?;
    }
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    let claude = home(app)?.join(".claude");
    for item in with_db(&db, db::all_queue_items)? {
        if let Err(e) = note_question(app, &claude, &projects, &item) {
            eprintln!("queue: item {}: {e}", item.id);
        }
        // Mid-switch between a terminal and JSON, its pane is neither.
        if switching(item.id) {
            continue;
        }
        match item.state.as_str() {
            "working" => check_worker(app, &projects, &item, &live)?,
            // A conversation whose pane closed has ended.
            "talking" if !item.worker_pane.as_ref().is_some_and(|p| live.contains(p)) && !STARTING_TALKS.lock().unwrap_or_else(|e| e.into_inner()).contains(&item.id) => {
                remove_worker_files(app, item.id);
                record_usage(app, &item);
                with_db(&db, |c| db::archive_queue_item(c, item.id, false))?;
            }
            "checks" => {
                if let Err(e) = check_pr(app, &projects, &item, &live) {
                    eprintln!("queue: item {}: {e}", item.id);
                }
            }
            _ => {}
        }
    }
    if let Err(e) = merge_deklonk_prs(app) {
        eprintln!("queue: {e}");
    }
    // Paused projects neither start items nor hold lower ones back; their running workers still count toward the limit.
    let stopped = with_db(&db, paused)?;
    let ids: Vec<String> = projects.iter().map(|p| p.id.clone()).filter(|p| !stopped.contains(p)).collect();
    let items = with_db(&db, db::all_queue_items)?;
    let limit = with_db(&db, |c| working_limit(c, agents_at_once(c)?))?;
    let now = Instant::now();
    let waits = {
        let mut w = WAITS.lock().unwrap_or_else(|e| e.into_inner());
        w.retain(|_, t| *t > now);
        w.clone()
    };
    let held = HELD.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for id in to_start(&ids, &items, limit, night(), &|id| ready(id, &held, &waits, now), &|id| files(app, id)).0 {
        if let Err(e) = start_worker(app, &projects, id) {
            remove_worker_files(app, id);
            with_db(&db, |c| db::fail_work(c, id, "queued", &format!("The worker could not start: {e}")))?;
        }
    }
    Ok(())
}

/// Records when a running worker or conversation starts and stops waiting on a question to the user.
fn note_question(app: &AppHandle, claude: &Path, projects: &[db::Project], item: &QueueItem) -> Result<(), String> {
    let (true, Some(s), Some(p)) = (matches!(item.state.as_str(), "working" | "checks" | "talking"), &item.worker_session_id, projects.iter().find(|p| p.id == item.project_id)) else {
        return Ok(());
    };
    let asking = sessions::turn(&sessions::records_dir(claude, &main_folder(app, p)?), s).1;
    let db = app.state::<Db>();
    let asked = with_db(&db, |c| db::last_event(c, item.id, &["asked", "answered"]))?.as_deref() == Some("asked");
    if asking != asked {
        with_db(&db, |c| db::add_event(c, item.id, if asking { "asked" } else { "answered" }, None))?;
    }
    Ok(())
}

/// Saves what the session whose transcript is `transcript` (`<session>.jsonl`) used for item `id`, as `role`. A failure
/// is only logged: usage is a record of the work, not part of it.
fn save_usage(app: &AppHandle, id: i64, role: &str, transcript: &Path) {
    let (true, Some(dir), Some(session)) = (transcript.exists(), transcript.parent(), transcript.file_stem().and_then(|s| s.to_str())) else { return };
    let u = sessions::usage(dir, session);
    if let Err(e) = with_db(&app.state::<Db>(), |c| db::save_usage(c, id, role, session, &u)) {
        eprintln!("queue: item {id}: usage: {e}");
    }
}

/// Saves what the worker or conversation of `item` has used so far; called as each of its sessions ends.
// shortcut: a conversation that fell back to another model keeps only its last session; save each if that matters.
pub fn record_usage(app: &AppHandle, item: &QueueItem) {
    let Some(session) = &item.worker_session_id else { return };
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, true)).unwrap_or_default();
    let (Some(p), Ok(home)) = (projects.iter().find(|p| p.id == item.project_id), home(app)) else { return };
    let Ok(folder) = main_folder(app, p) else { return };
    let role = if item.kind.as_deref() == Some("conversation") { "conversation" } else { "worker" };
    save_usage(app, item.id, role, &sessions::records_dir(&home.join(".claude"), &folder).join(format!("{session}.jsonl")));
}

fn report_path(app: &AppHandle, id: i64) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("queue-reports").join(format!("{id}.md")))
}

/// Removes the files a worker's start wrote for item `id`: its message, if `claude` never read it, and its rules.
pub fn remove_worker_files(app: &AppHandle, id: i64) {
    if let Ok(data) = data_dir(app) {
        let _ = std::fs::remove_file(data.join("queue-prompts").join(format!("{id}.md")));
        let _ = std::fs::remove_file(data.join(format!("worker-rules-{id}.md")));
        let _ = std::fs::remove_file(data.join(format!("launch-{id}.sh")));
    }
}

/// Saves the command line item `id`'s `claude` was last started or resumed with, for its Raw prompt tab (`raw_prompt`).
fn save_launch(data: &Path, id: i64, command: &str) -> Result<(), String> {
    std::fs::write(data.join(format!("launch-{id}.sh")), format!("{command}\n")).map_err(|e| format!("Could not save the launch command: {e}"))
}

/// The text item `id`'s agent was started with, rebuilt from the files Claude Code reads, in the order it sends them.
// shortcut: rebuilt from the same files, not captured; a byte-exact copy needs the first API request logged through a proxy.
pub fn raw_prompt(app: &AppHandle, id: i64) -> Result<String, String> {
    let db = app.state::<Db>();
    let item = with_db(&db, |c| db::queue_item(c, id))?;
    let projects = with_db(&db, |c| db::list_projects(c, true))?;
    let project = projects.iter().find(|p| p.id == item.project_id).ok_or("This project no longer exists.")?;
    let folder = main_folder(app, project)?;
    let persona = if item.kind.as_deref() == Some("conversation") { Some(CONVERSATION_PERSONA) } else { item.persona.as_deref() };
    Ok(prompt_sections(&home(app)?, &data_dir(app)?, id, persona, &folder, item.worker_session_id.as_deref()))
}

/// `raw_prompt`'s text: each source under a heading that names its file. `folder` is where `claude` runs.
fn prompt_sections(home: &Path, data: &Path, id: i64, persona: Option<&str>, folder: &str, session: Option<&str>) -> String {
    let mut out = String::new();
    let mut add = |name: &str, text: Option<String>| {
        if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
            out += &format!("===== {name} =====\n\n{}\n\n", t.trim_end());
        }
    };
    let read = |p: &Path| std::fs::read_to_string(p).ok();
    let md = |dir: &Path| {
        let mut f: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "md")).collect();
        f.sort();
        f
    };
    let launch = data.join(format!("launch-{id}.sh"));
    add(&format!("Command line: {}", launch.display()), read(&launch));
    let rules = data.join(format!("worker-rules-{id}.md"));
    add(&format!("--append-system-prompt-file: {}", rules.display()), read(&rules));
    if let Some(p) = persona.filter(|p| !p.is_empty()) {
        let agents = data.join(crate::commands::settings::AGENTS_FILE);
        let prompt = read(&agents).and_then(|a| serde_json::from_str::<serde_json::Value>(&a).ok()).and_then(|a| a[p]["prompt"].as_str().map(String::from));
        add(&format!("--agent {p}: {}", agents.display()), prompt);
    }
    let claude = home.join(".claude");
    let user = claude.join("CLAUDE.md");
    add(&user.to_string_lossy(), read(&user));
    for f in md(&claude.join("rules")) {
        add(&f.to_string_lossy(), read(&f));
    }
    // Claude Code reads the CLAUDE.md files of the folder it runs in and of each folder above it, the top one first.
    let mut dirs: Vec<&Path> = Path::new(folder).ancestors().collect();
    dirs.reverse();
    for d in &dirs {
        for f in [d.join("CLAUDE.md"), d.join(".claude/CLAUDE.md"), d.join("CLAUDE.local.md")] {
            add(&f.to_string_lossy(), read(&f));
        }
    }
    for f in md(&Path::new(folder).join(".claude/rules")) {
        add(&f.to_string_lossy(), read(&f));
    }
    let records = sessions::records_dir(&claude, folder);
    let memory = records.join("memory/MEMORY.md");
    add(&memory.to_string_lossy(), read(&memory));
    if let Some(s) = session {
        let transcript = records.join(format!("{s}.jsonl"));
        add(&format!("First message: {}", transcript.display()), read(&transcript).and_then(|t| first_message(&t)));
    }
    out
}

/// The text of the first user message in a transcript's JSONL.
fn first_message(jsonl: &str) -> Option<String> {
    jsonl.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).filter(|r| r["type"] == "user").find_map(|r| {
        let c = &r["message"]["content"];
        c.as_str().map(String::from).or_else(|| c.as_array()?.iter().find_map(|b| b["text"].as_str().map(String::from)))
    })
}

/// The pull request numbers a `done` report gives, as `#123`, in order: the first is the item's.
fn report_prs(report: &str) -> Vec<i64> {
    report.split(|c: char| c.is_whitespace()).filter_map(|w| w.trim_end_matches(['.', ',', ':', ')']).strip_prefix('#')?.parse().ok()).collect()
}

/// Whether a pull request's description has the deklonk "Before and after" table (a header with Function, Branches,
/// Coverage and CRAP columns, others allowed) and every function in it, after the change, is at 100% coverage with a
/// CRAP score below 10. A row whose function is marked `(before)` is skipped; a `before → after` cell, or separate
/// before and after columns, give the after value.
fn deklonk_ready(body: &str) -> bool {
    // (function, coverage, crap) columns of the table being read.
    let mut cols: Option<(usize, usize, usize)> = None;
    let mut rows = 0;
    for line in body.lines().map(str::trim) {
        if !line.starts_with('|') {
            cols = None;
            continue;
        }
        let row: Vec<String> = line.trim_matches('|').split('|').map(|c| c.trim().to_lowercase()).collect();
        let Some((function, coverage, crap)) = cols else {
            let col = |name: &str| {
                let named: Vec<usize> = (0..row.len()).filter(|&i| row[i].contains(name)).collect();
                named.iter().find(|&&i| row[i].contains("after")).or_else(|| named.iter().find(|&&i| !row[i].contains("before"))).copied()
            };
            if col("branches").is_some() {
                cols = col("function").zip(col("coverage")).zip(col("crap")).map(|((f, c), r)| (f, c, r));
            }
            continue;
        };
        if row.iter().all(|c| c.chars().all(|ch| matches!(ch, '-' | ':' | ' '))) || row.get(function).is_some_and(|f| f.contains("(before)")) {
            continue;
        }
        let after = |i: usize| -> Option<f64> {
            let cell = row.get(i)?;
            let cell = cell.rsplit("->").next()?.rsplit('→').next()?;
            cell.trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '`' | '%')).parse().ok()
        };
        if after(coverage) != Some(100.0) || !after(crap).is_some_and(|c| c < 10.0) {
            return false;
        }
        rows += 1;
    }
    rows > 0
}

/// The main checkout of the repository that holds the item's working tree: where its pull request is.
fn repo_folder(item: &QueueItem) -> Option<String> {
    item.worktree.as_deref().filter(|w| !w.is_empty()).and_then(|w| crate::git::main_checkout(Path::new(w)))
}

/// The `owner/repo` of the first `github.com/OWNER/REPO/pull/NUMBER` link in `report`.
fn report_repo(report: &str, number: i64) -> Option<String> {
    report.split("github.com/").skip(1).find_map(|s| {
        let mut p = s.split('/');
        let (owner, repo, pull, n) = (p.next()?, p.next()?, p.next()?, p.next()?);
        let n: String = n.chars().take_while(char::is_ascii_digit).collect();
        (pull == "pull" && n.parse() == Ok(number)).then(|| format!("{owner}/{repo}"))
    })
}

/// Where `gh` finds the item's pull request `number`: the project folder whose `origin` is the repository a link in the
/// report names, since a worker can open it in a repository other than its working tree's; else `repo_folder`.
fn pr_folder(projects: &[db::Project], item: &QueueItem, report: &str, number: i64) -> Option<String> {
    let folders = projects.iter().filter(|p| p.id == item.project_id).flat_map(|p| &p.folders);
    report_repo(report, number)
        .and_then(|repo| folders.map(|f| &f.path).find(|f| crate::git::origin_is(Path::new(f), &repo)).cloned())
        .or_else(|| repo_folder(item))
}

/// Acts on a working item's report: `done` with a pull request number keeps the worker while the checks run
/// (`check_pr`), `done` without one removes the item, anything else closes the worker and sends the item back to the
/// triager with the report. With no report, an item whose pane is gone starts again, up to db::WORK_ATTEMPTS times.
fn check_worker(app: &AppHandle, projects: &[db::Project], item: &QueueItem, live: &std::collections::HashSet<String>) -> Result<(), String> {
    let db = app.state::<Db>();
    let pane = item.worker_pane.clone().unwrap_or_default();
    let path = report_path(app, item.id)?;
    let Ok(report) = std::fs::read_to_string(&path) else {
        if !live.contains(&pane) {
            remove_worker_files(app, item.id);
            record_usage(app, item);
            let error = "The worker stopped without writing its report, twice. Its page shows how far it got.";
            with_db(&db, |c| db::fail_work(c, item.id, "working", error))?;
        }
        return Ok(());
    };
    let _ = std::fs::remove_file(&path);
    record_usage(app, item);
    let done = report.lines().next().is_some_and(|l| l.trim() == "done");
    if done {
        with_db(&db, |c| db::save_report(c, item.id, report.trim()))?;
    }
    remove_worker_files(app, item.id);
    let number = report_prs(&report).first().copied();
    let folder = number
        .and_then(|n| pr_folder(projects, item, &report, n))
        .or_else(|| item.pr_folder.clone())
        .or_else(|| projects.iter().find(|p| p.id == item.project_id).and_then(|p| main_folder(app, p).ok()));
    if let (true, Some(number), Some(folder)) = (done, number, folder) {
        with_db(&db, |c| db::await_checks(c, item.id, number, &folder))?;
        return Ok(());
    }
    let _ = tmux::kill_pane(&pane);
    if done {
        with_db(&db, |c| db::archive_queue_item(c, item.id, false))?;
        remove_brief(app, item.id);
        return Ok(());
    }
    let session = uuid::Uuid::new_v4().to_string();
    with_db(&db, |c| db::add_event(c, item.id, "report", None))?;
    with_db(&db, |c| db::report_work(c, item.id, &session, report.trim()))?;
    crate::commands::queue::start_triager(app, item.id, &session)
}

/// How often a kept worker's pull request is read with `gh`.
const CHECKS_EVERY: Duration = Duration::from_secs(30);
static CHECKED: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(Mutex::default);

/// `check_pr` reads a kept worker's pull request. The pure helpers below decide from `gh pr view`'s JSON and the item
/// (`conflict_event`, `changed_head_branch`, `just_opened_ticket`, `is_deklonk_pr`, `pr_outcome`); `check_pr` and the
/// functions after it only fetch and act. Merged, closed, or its checks passed (or there are none) closes the worker and
/// archives the item, except that passed checks close the worker and keep the item while boxes of its brief are
/// unticked, while its deklonk item is live, or, for a deklonk item, until its pull request merges. Harness merges a
/// deklonk item's pull request, and any whose description passes `deklonk_ready`, once its checks pass
/// (`merge_when_ready`; a conflict gets a conflict item instead). Failed checks on a head not yet seen go to the worker
/// as a message, or, if its pane is gone, back to the queue for a new worker. Still running: wait.
///
/// What a worker kept for its pull request is told when the checks fail (`report_failure`).
const CHECKS_FAILED: &str = prompts::text(include_str!("../../prompts/messages/checks-failed.md"));

/// The state of the checks on pull request `pr`, as `gh pr view` or `gh pr list` gives it (`crate::git::checks`).
fn pr_checks(pr: &Value) -> Value {
    crate::git::checks(pr["statusCheckRollup"].as_array().map_or(&[][..], |v| v), &pr["headRefOid"])
}

/// The event to add when whether pull request `pr` conflicts differs from what the `last` conflict event said:
/// `conflict` or `conflict_cleared`.
fn conflict_event(pr: &Value, last: Option<&str>) -> Option<&'static str> {
    let conflict = pr["mergeable"] == "CONFLICTING";
    (conflict != (last == Some("conflict"))).then_some(if conflict { "conflict" } else { "conflict_cleared" })
}

/// Pull request `pr`'s head branch when it is not `item`'s: a worker that opened a pull request of its own from
/// another's branch has it from now on.
fn changed_head_branch<'a>(pr: &'a Value, item: &QueueItem) -> Option<&'a str> {
    pr["headRefName"].as_str().filter(|b| !b.is_empty() && item.branch.as_deref() != Some(b))
}

/// Whether `item` is a user's ticket whose pull request `pr` just opened; in production it gets a deklonk item, before
/// its checks can archive it.
fn just_opened_ticket(item: &QueueItem, pr: &Value) -> bool {
    item.kind.is_none() && item.pr_url.is_none() && pr["state"] == "OPEN"
}

/// Whether `pr` is a deklonk pull request: a deklonk item's, or one whose description passes `deklonk_ready` unless
/// `item` waits for a live deklonk item, which `waits_for_deklonk` reads only when the description passes.
fn is_deklonk_pr(item: &QueueItem, pr: &Value, waits_for_deklonk: impl FnOnce() -> Result<bool, String>) -> Result<bool, String> {
    Ok(item.kind.as_deref() == Some("deklonk") || deklonk_ready(pr["body"].as_str().unwrap_or_default()) && !waits_for_deklonk()?)
}

/// What `check_pr` does with an item once it has read its pull request.
#[derive(Debug, PartialEq)]
enum PrOutcome {
    /// Merged or closed, or its checks passed and nothing keeps the item: close the worker and archive the item.
    Archive,
    /// Open, its checks passed, and the item waits: close the worker and keep the item.
    Keep,
    /// Checks still running, or a failure already told: wait.
    Wait,
    /// Checks failed on a head not yet told: tell the worker, or requeue the item.
    Failed,
}

/// The outcome for `item` of pull request `pr` with checks `checks` (`pr_checks`). `waits` (whether the item stays in
/// the working section) reads the db and the brief, so it is called only when the pull request is open and passed.
fn pr_outcome(pr: &Value, checks: &Value, item: &QueueItem, waits: impl FnOnce() -> Result<bool, String>) -> Result<PrOutcome, String> {
    let open = pr["state"] == "OPEN";
    let passed = matches!(checks["state"].as_str(), Some("passed" | "none"));
    Ok(if open && passed && waits()? {
        PrOutcome::Keep
    } else if !open || passed {
        PrOutcome::Archive
    } else if checks["state"] == "failed" && item.checks_head.as_deref() != Some(pr["headRefOid"].as_str().unwrap_or_default()) {
        PrOutcome::Failed
    } else {
        PrOutcome::Wait
    })
}

/// Reads `item`'s pull request every `CHECKS_EVERY` and acts on it: fetch (`current_pr_folder`, `view_pr`), record
/// (`note_pr_changes`, `add_pr_follow_ups`), decide (`pr_outcome`), act.
fn check_pr(app: &AppHandle, projects: &[db::Project], item: &QueueItem, live: &std::collections::HashSet<String>) -> Result<(), String> {
    if !due_for_check(item.id) {
        return Ok(());
    }
    let (Some(number), Some(folder)) = (item.pr_number, item.pr_folder.as_deref()) else { return Ok(()) };
    let folder = current_pr_folder(app, projects, item, number, folder)?;
    let pr = view_pr(&folder, number)?;
    let checks = pr_checks(&pr);
    note_pr_changes(app, &folder, item, &pr, &checks)?;
    add_pr_follow_ups(app, &folder, item, number, &pr)?;
    let pane = item.worker_pane.as_deref().unwrap_or_default();
    let outcome = pr_outcome(&pr, &checks, item, || item_waits(app, item))?;
    match outcome {
        PrOutcome::Archive => return archive_checked_item(app, item, pane),
        PrOutcome::Keep if !pane.is_empty() => close_kept_worker(app, item, pane)?,
        _ => {}
    }
    // A pull request just opened: save its view now, so it opens at once when clicked.
    if item.pr_url.is_none() {
        crate::commands::prs::prefetch_pr_view(app, &folder, number as u32);
    }
    if outcome == PrOutcome::Failed {
        return report_failure(app, &folder, item, number, live, &pr, &checks);
    }
    let url = pr["url"].as_str().unwrap_or_default();
    if item.pr_url.as_deref() != Some(url) {
        with_db(&app.state::<Db>(), |c| db::saw_checks(c, item.id, url, item.checks_head.as_deref().unwrap_or_default()))?;
    }
    Ok(())
}

/// Whether `CHECKS_EVERY` has passed since item `id`'s pull request was last read; if so, notes that it is read now.
fn due_for_check(id: i64) -> bool {
    let mut checked = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
    if checked.get(&id).is_some_and(|t| t.elapsed() < CHECKS_EVERY) {
        return false;
    }
    checked.insert(id, Instant::now());
    true
}

/// The folder `gh` reads `item`'s pull request `number` in, stored as `folder`. Corrects a folder stored before
/// `check_worker` read it from the working tree or the report's link.
fn current_pr_folder(app: &AppHandle, projects: &[db::Project], item: &QueueItem, number: i64, folder: &str) -> Result<String, String> {
    let report = item.worker_report.as_deref().unwrap_or_default();
    let Some(moved) = pr_folder(projects, item, report, number).filter(|f| f != folder) else { return Ok(folder.to_string()) };
    with_db(&app.state::<Db>(), |c| db::set_pr_folder(c, item.id, &moved))?;
    Ok(moved)
}

/// Pull request `number` in `folder`, with the fields `check_pr` reads, as `gh pr view` gives it.
fn view_pr(folder: &str, number: i64) -> Result<Value, String> {
    let fields = "state,url,title,body,headRefName,headRefOid,statusCheckRollup,mergeable";
    let out = crate::git::run("gh", Path::new(folder), &["pr", "view", &number.to_string(), "--json", fields])?;
    serde_json::from_str(&out).map_err(|e| e.to_string())
}

/// Records what pull request `pr` of `item`, in `folder`, shows: a conflict that started or cleared, the checks run
/// once its checks end (`checks`), the slot given back, and the head branch when a worker opened its own pull request
/// from another's branch.
fn note_pr_changes(app: &AppHandle, folder: &str, item: &QueueItem, pr: &Value, checks: &Value) -> Result<(), String> {
    let db = app.state::<Db>();
    if let Some(event) = conflict_event(pr, with_db(&db, |c| db::last_event(c, item.id, &["conflict", "conflict_cleared"]))?.as_deref()) {
        with_db(&db, |c| db::add_event(c, item.id, event, None))?;
    }
    if matches!(checks["state"].as_str(), Some("passed" | "failed")) {
        if let Err(e) = record_checks_run(app, folder, item.id, pr["headRefOid"].as_str().unwrap_or_default()) {
            eprintln!("queue: item {}: checks: {e}", item.id);
        }
    }
    if let Some(slot) = item.worktree.as_deref().filter(|w| crate::git::is_slot(Path::new(w))) {
        release_slot(app, folder, item, slot, matches!(pr["state"].as_str(), Some("OPEN" | "MERGED")))?;
    }
    if let Some(head_branch) = changed_head_branch(pr, item) {
        with_db(&db, |c| db::set_branch(c, item.id, head_branch))?;
    }
    Ok(())
}

/// Adds what `item`'s pull request `pr` (`number`, in `folder`) calls for: in production, a deklonk item for a ticket
/// whose pull request just opened, before its checks can archive it; and for an open deklonk pull request, its merge
/// once its checks pass (`merge_when_ready`), after which the next poll sees it merged and archives the item.
fn add_pr_follow_ups(app: &AppHandle, folder: &str, item: &QueueItem, number: i64, pr: &Value) -> Result<(), String> {
    let db = app.state::<Db>();
    if just_opened_ticket(item, pr) && with_db(&db, |c| db::get_setting(c, &db::production_key(&item.project_id)))?.as_deref() == Some("1") {
        let s = |k: &str| pr[k].as_str().unwrap_or_default();
        add_finishing(app, folder, "deklonk", number, s("title"), s("headRefName"), "")?;
    }
    if is_deklonk_pr(item, pr, || Ok(with_db(&db, |c| db::deklonk_of(c, item.id, true))?.is_some()))? && pr["state"] == "OPEN" {
        merge_when_ready(app, folder, number, pr)?;
    }
    Ok(())
}

/// Whether `item`, its pull request open with checks passed, stays in the working section: a ticket with unticked
/// boxes, a ticket for its live deklonk item, and a deklonk item until its pull request merges into the ticket's branch.
fn item_waits(app: &AppHandle, item: &QueueItem) -> Result<bool, String> {
    Ok(item.kind.as_deref() == Some("deklonk")
        || with_db(&app.state::<Db>(), |c| db::deklonk_of(c, item.id, true))?.is_some()
        || !unchecked_boxes(&brief(app, item.id)).is_empty())
}

/// Closes `item`'s worker in `pane` (empty for none) and archives the item.
fn archive_checked_item(app: &AppHandle, item: &QueueItem, pane: &str) -> Result<(), String> {
    if !pane.is_empty() {
        let _ = tmux::kill_pane(pane);
    }
    record_usage(app, item);
    with_db(&app.state::<Db>(), |c| db::archive_queue_item(c, item.id, false))?;
    remove_brief(app, item.id);
    CHECKED.lock().unwrap_or_else(|e| e.into_inner()).remove(&item.id);
    Ok(())
}

/// Closes `item`'s worker in `pane` and keeps the item.
fn close_kept_worker(app: &AppHandle, item: &QueueItem, pane: &str) -> Result<(), String> {
    let _ = tmux::kill_pane(pane);
    record_usage(app, item);
    with_db(&app.state::<Db>(), |c| db::close_checks_worker(c, item.id))
}

/// Tells `item`'s worker that the checks (`checks`) of its pull request `pr` (`number`, in `folder`) failed when its
/// pane is in `live`; otherwise puts the item back in the queue for a new worker.
fn report_failure(app: &AppHandle, folder: &str, item: &QueueItem, number: i64, live: &std::collections::HashSet<String>, pr: &Value, checks: &Value) -> Result<(), String> {
    let head = pr["headRefOid"].as_str().unwrap_or_default();
    let failing: Vec<&str> = checks["failing"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).collect();
    let failure = prompts::fill(CHECKS_FAILED, &[("number", &number.to_string()), ("failing", &failing.join(", "))]);
    let pane = item.worker_pane.as_deref().unwrap_or_default();
    let db = app.state::<Db>();
    if live.contains(pane) {
        let tree = retake_slot(app, folder, item)?;
        tmux::send(pane, &[], &format!("{failure}{tree} Do not write the report again."))?;
        with_db(&db, |c| db::saw_checks(c, item.id, pr["url"].as_str().unwrap_or_default(), head))?;
    } else {
        record_usage(app, item);
        with_db(&db, |c| db::requeue_checks(c, item.id, head, &failure))?;
        nudge();
    }
    Ok(())
}

/// Gives a worker that gave its slot back one again in `folder`, with `item`'s branch checked out, before it hears of
/// a failure; returns the sentence that tells it so, or nothing when it still has its working tree.
fn retake_slot(app: &AppHandle, folder: &str, item: &QueueItem) -> Result<String, String> {
    let fresh = with_db(&app.state::<Db>(), |c| db::queue_item(c, item.id))?;
    let (None, Some(branch)) = (fresh.worktree, item.branch.as_deref()) else { return Ok(String::new()) };
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    let slot = take_slot(app, folder, item, branch)?;
    Ok(format!(" Your working tree is now {slot}, with `{branch}` checked out; work only there."))
}

/// Merges open deklonk pull request `number` in `folder`, as `gh` gives it in `pr`, once its checks pass (or it has
/// none); a conflict goes to the front of the queue instead (`add_finishing` adds one item per pull request).
fn merge_when_ready(app: &AppHandle, folder: &str, number: i64, pr: &Value) -> Result<(), String> {
    let s = |k: &str| pr[k].as_str().unwrap_or_default();
    if pr["mergeable"] == "CONFLICTING" {
        add_finishing(app, folder, "conflict", number, s("title"), s("headRefName"), "")?;
    } else if matches!(pr_checks(pr)["state"].as_str(), Some("passed" | "none")) {
        merge_deklonk(app, folder, number, s("headRefOid"));
    }
    Ok(())
}

static POLLED: Mutex<Option<Instant>> = Mutex::new(None);

/// Every CHECKS_EVERY: merges the open pull requests that queue items are concerned with (one whose head or base is an
/// item's branch, or whose number an item's report names) and whose description passes `deklonk_ready`, with one
/// `gh pr list` per folder. Pull requests a kept item tracks are left to its `check_pr`; every other one is ignored.
fn merge_deklonk_prs(app: &AppHandle) -> Result<(), String> {
    {
        let mut polled = POLLED.lock().unwrap_or_else(|e| e.into_inner());
        if polled.is_some_and(|t| t.elapsed() < CHECKS_EVERY) {
            return Ok(());
        }
        *polled = Some(Instant::now());
    }
    let items = with_db(&app.state::<Db>(), db::pr_items)?;
    let folders: std::collections::BTreeSet<&str> = items.iter().filter_map(|i| i.pr_folder.as_deref()).collect();
    for folder in folders {
        let mine: Vec<&QueueItem> = items.iter().filter(|i| i.pr_folder.as_deref() == Some(folder)).collect();
        let fields = "number,title,body,headRefName,baseRefName,headRefOid,statusCheckRollup,mergeable";
        let prs = crate::git::run("gh", Path::new(folder), &["pr", "list", "--state", "open", "--limit", "100", "--json", fields])
            .and_then(|out| serde_json::from_str::<Vec<Value>>(&out).map_err(|e| e.to_string()));
        let prs = match prs {
            Ok(prs) => prs,
            Err(e) => {
                eprintln!("queue: {folder}: could not list pull requests: {e}");
                continue;
            }
        };
        for pr in prs {
            let Some(number) = pr["number"].as_i64() else { continue };
            if concerned(&mine, &pr, number) && deklonk_ready(pr["body"].as_str().unwrap_or_default()) {
                if let Err(e) = merge_when_ready(app, folder, number, &pr) {
                    eprintln!("queue: pull request #{number}: {e}");
                }
            }
        }
    }
    Ok(())
}

/// Whether open pull request `number` (`pr`, from `gh pr list`) is one of `items`' and not tracked by a kept item.
fn concerned(items: &[&QueueItem], pr: &Value, number: i64) -> bool {
    let branch = |i: &QueueItem| i.branch.as_deref().is_some_and(|b| pr["headRefName"] == b || pr["baseRefName"] == b);
    let named = |i: &QueueItem| i.worker_report.as_deref().is_some_and(|r| report_prs(r).contains(&number));
    let kept = items.iter().any(|i| i.archived_at.is_none() && i.state == "checks" && i.pr_number == Some(number));
    !kept && items.iter().any(|i| branch(i) || named(i))
}

/// Merges deklonk pull request `number` in `folder` at `head`, as the Merge button does: its saved view goes, and the open
/// pull requests the merge leaves conflicting each get a conflict item. A failure is logged; the next poll tries again.
fn merge_deklonk(app: &AppHandle, folder: &str, number: i64, head: &str) {
    let merged = match crate::git::merge_pull_request(Path::new(folder), number as u32, head) {
        Ok(r) => r,
        Err(e) => return eprintln!("queue: deklonk pull request #{number}: could not merge: {e}"),
    };
    if let Err(e) = with_db(&app.state::<Db>(), |c| db::delete_pr_view(c, folder, number)) {
        eprintln!("queue: pull request #{number}: could not delete its saved view: {e}");
    }
    if let Some(note) = merged["note"].as_str().filter(|n| !n.is_empty()) {
        eprintln!("queue: deklonk pull request #{number} merged: {note}");
    }
    for c in merged["conflicts"].as_array().into_iter().flatten() {
        let (Some(n), s) = (c["number"].as_i64(), |k: &str| c[k].as_str().unwrap_or_default()) else { continue };
        if let Err(e) = add_finishing(app, folder, "conflict", n, s("title"), s("headRefName"), "") {
            eprintln!("queue: pull request #{n}: could not queue its conflict: {e}");
        }
    }
}

/// Records, once per head commit, the GitHub check runs on `head` of item `id`'s pull request in `folder`.
fn record_checks_run(app: &AppHandle, folder: &str, id: i64, head: &str) -> Result<(), String> {
    let db = app.state::<Db>();
    if head.is_empty() || with_db(&db, |c| db::has_checks_run(c, id, head))? {
        return Ok(());
    }
    // `gh api`, not `gh pr checks`, which exits non-zero when a check failed.
    let api = format!("repos/{{owner}}/{{repo}}/commits/{head}/check-runs?per_page=100");
    let out = crate::git::run("gh", Path::new(folder), &["api", &api, "--jq", ".check_runs"])?;
    let runs: Vec<Value> = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    if let Some(run) = checks_run(head, &runs) {
        with_db(&db, |c| db::add_event(c, id, "checks_run", Some(&run.to_string())))?;
    }
    Ok(())
}

/// A head commit's check runs as one `{head, started, finished, passed}`: the first start, the last finish, and
/// whether every run passed. None while any run is unfinished, or with none.
fn checks_run(head: &str, runs: &[Value]) -> Option<Value> {
    let times = |k: &str| runs.iter().map(|r| r[k].as_str()).collect::<Option<Vec<_>>>();
    let (started, finished) = (times("started_at")?, times("completed_at")?);
    let passed = runs.iter().all(|r| matches!(r["conclusion"].as_str(), Some("success" | "neutral" | "skipped")));
    Some(serde_json::json!({ "head": head, "started": started.iter().min()?, "finished": finished.iter().max()?, "passed": passed }))
}

/// Starts a worker for a queued item: `claude` with the item's persona and model, in the project's main folder, in a
/// tmux session of its own on the project's account. Its fixed instructions go in a file passed as the system prompt;
/// what varies (the working tree, the item and its brief) is its first message.
fn start_worker(app: &AppHandle, projects: &[db::Project], id: i64) -> Result<(), String> {
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    let db = app.state::<Db>();
    let item = with_db(&db, |c| db::queue_item(c, id))?;
    // Another start got here first.
    if item.state != "queued" {
        return Ok(());
    }
    if item.kind.as_deref() == Some("merged") {
        return Err("Harness cleans up after a merged pull request itself; this item has nothing to run.".into());
    }
    let project = projects.iter().find(|p| p.id == item.project_id).ok_or("This item's project no longer exists.")?;
    let folder = main_folder(app, project)?;
    let data = data_dir(app)?;
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &crate::commands::settings::usage_dir(app)?))?;
    let token = accounts::token_for(&account)?;

    // A started item keeps its branch, so a worker that starts again continues the last one's work in whichever slot is
    // free.
    let branch = match item.branch.clone() {
        Some(b) => b,
        None => {
            let name = [item.name.as_deref(), item.description.as_deref()].into_iter().flatten().find(|n| !n.trim().is_empty());
            let mut branch = tmux::slug(name.unwrap_or(&item.text));
            branch.truncate(branch.char_indices().nth(48).map_or(branch.len(), |(i, _)| i));
            free_branch(Path::new(item.pr_folder.as_deref().unwrap_or(&folder)), branch.trim_end_matches('-'))
        }
    };
    let repo = item.pr_folder.as_deref().unwrap_or(&folder);
    // A conflict is resolved in the working tree its pull request was built in; a slot is taken only for those with none.
    let prs = if item.kind.as_deref() == Some("conflict") && !item.merged_prs.is_empty() { own_trees(app, &item, repo)? } else { Vec::new() };
    let shared = prs.iter().find(|pr| pr.worktree.is_none()).map_or(&branch, |pr| &pr.branch);
    // An item started before slots keeps the branch-named working tree it has until it finishes.
    let legacy = item.worktree.clone().filter(|w| !crate::git::is_slot(Path::new(w)) && Path::new(w).join(".git").exists());
    let resumed = legacy.is_some();
    let worktree = match (legacy, prs.first().and_then(|pr| pr.worktree.clone())) {
        (Some(w), _) => w,
        (None, Some(own)) if prs.iter().all(|pr| pr.worktree.is_some()) => own,
        _ => take_slot(app, repo, &item, shared)?,
    };
    let report = report_path(app, id)?;
    std::fs::create_dir_all(report.parent().unwrap_or(&data)).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&report);

    // The rules from Settings, then the project's, then the secrets rules and the worker's own.
    let global = with_db(&db, crate::commands::settings::read_settings)?.rules;
    let rules = [global.trim(), crate::commands::terminals::worker_rules(app, project)?.trim(), tmux::secrets_rules().trim(), queue_link_rules().trim(), WORKER_RULES, worker_tick_rules().trim(), worker_cleanup_rules(item.model.as_deref()).trim()].iter().filter(|r| !r.is_empty()).copied().collect::<Vec<_>>().join("\n\n");
    let rules = tmux::write_rules(&data, &format!("worker-rules-{id}.md"), &format!("{rules}\n"))?.ok_or("The worker has no rules.")?;
    let mut prompt = format!("Main checkout: {folder}\nItem number: {id}\nBranch: {branch}\nWorking tree: {worktree}\nReport file: {}\n", report.display());
    if resumed {
        prompt.push_str("\nAn earlier worker on this item left the working tree; continue its work there.\n");
    }
    // Here, not only in the brief: a triager's rewrite can drop it, and a pull request into the branch is squash-merged,
    // which loses a merge of the base branch and brings its conflicts back.
    if let (Some("checks" | "conflict" | "change"), Some(n)) = (item.kind.as_deref(), item.pr_number) {
        prompt.push_str(&format!("\nThis item works on open pull request #{n}. Commit on top of `origin/{branch}` and push with `git push origin HEAD:{branch}`. Make no other branch and open no new pull request; report `done` with #{n}.\n"));
    }
    if let Some(failure) = &item.pr_failure {
        prompt.push_str(&format!("\nThis item's pull request is open, and its checks failed after the last worker stopped. {failure}\nOnce pushed, report `done` with the number again.\n"));
    }
    prompt.push_str(&format!(
        "\nThe brief:\n\nDescription: {}\nSize: {}\n\n{}\n\nThe item as the user wrote it:\n\n{}\n",
        item.description.as_deref().unwrap_or_default(),
        item.size.as_deref().unwrap_or_default(),
        brief(app, id).trim(),
        item.text.trim()
    ));
    if !item.images.is_empty() {
        prompt.push_str("\nImages that come with it; Read each one:\n");
        item.images.iter().for_each(|i| prompt.push_str(&format!("- {i}\n")));
    }
    let prompts = data.join("queue-prompts");
    std::fs::create_dir_all(&prompts).map_err(|e| e.to_string())?;
    let prompt_file = prompts.join(format!("{id}.md"));
    let json = json_agents(app)?;
    if !json {
        std::fs::write(&prompt_file, &prompt).map_err(|e| e.to_string())?;
    }

    let q = |p: &std::path::Path| tmux::shell_quote(&p.to_string_lossy());
    let session_id = uuid::Uuid::new_v4().to_string();
    let model = item.model.as_deref().filter(|m| tmux::MODELS.contains(m));
    let mut command = claude_command(app, &session_id, &rules, item.persona.as_deref(), model, false)?;
    // The prompt file is removed once read; `--add-dir` takes every word after it, so it comes last.
    if !json {
        command += &format!(" \"$(cat {f} && rm {f})\"", f = q(&prompt_file));
    }
    command += &format!(" --add-dir {}", tmux::shell_quote(&worktree));
    for w in prs.iter().filter_map(|pr| pr.worktree.as_deref()).filter(|w| *w != worktree) {
        command += &format!(" {}", tmux::shell_quote(w));
    }

    save_launch(&data, id, &command)?;
    let pane = start_session(app, json, &format!("queue-item-{id}"), &folder, &account, token.as_deref(), &command, &prompt)?;
    if !with_db(&db, |c| db::start_work(c, id, &pane, &session_id, &branch, &worktree))? {
        // The item left the queue (deleted, put on hold) while its worker started.
        let _ = tmux::kill_pane(&pane);
        remove_worker_files(app, id);
    }
    Ok(())
}

/// The pull requests of `conflict` item `item` in the repository at `folder`, each with the working tree an earlier item
/// built it in (`worktree`) when that tree still has its branch checked out and nothing uncommitted. Saves them on the
/// item, so no other item takes those trees while it lives (`held_by_another`), and its brief, which names them.
fn own_trees(app: &AppHandle, item: &QueueItem, folder: &str) -> Result<Vec<db::MergedPr>, String> {
    let db = app.state::<Db>();
    let mut prs = item.merged_prs.clone();
    for pr in &mut prs {
        let trees = with_db(&db, |c| db::pr_worktrees(c, folder, pr.number, &pr.branch, item.id))?;
        pr.worktree = trees.into_iter().find(|w| crate::git::on_branch(Path::new(w), &pr.branch));
    }
    with_db(&db, |c| db::update_merged_item(c, item.id, &item.text, &prs))?;
    std::fs::write(brief_path(app, item.id)?, conflict_brief(&prs)).map_err(|e| format!("Could not save the brief: {e}"))?;
    Ok(prs)
}

/// `base`, or else `base-2`, `base-3` and so on: the first name that is no branch in the repository at `folder` nor on
/// its GitHub remote, so a new item never picks up another item's branch.
// shortcut: a remote that cannot be reached counts as having no such branch; the push then fails and the worker reports it.
fn free_branch(folder: &Path, base: &str) -> String {
    let git = |args: &[&str]| crate::git::run("git", folder, args);
    let taken = |b: &str| {
        let r = format!("refs/heads/{b}");
        git(&["rev-parse", "--verify", "--quiet", &r]).is_ok() || git(&["ls-remote", "--heads", "origin", &r]).is_ok_and(|o| !o.trim().is_empty())
    };
    std::iter::once(base.to_string()).chain((2..).map(|n| format!("{base}-{n}"))).find(|b| !taken(b)).unwrap_or_default()
}

/// Whether Settings say new workers and conversations run without a terminal (agent.rs).
fn json_agents(app: &AppHandle) -> Result<bool, String> {
    Ok(with_db(&app.state::<Db>(), crate::commands::settings::read_settings)?.agent_mode == "json")
}

/// Starts `command` (`exec claude …`) as session `name`: with `json`, as a `claude -p` agent whose first message is
/// `prompt`, replacing one of that name still running; otherwise in tmux, where `command` carries the prompt itself.
#[allow(clippy::too_many_arguments)]
fn start_session(app: &AppHandle, json: bool, name: &str, folder: &str, account: &str, token: Option<&str>, command: &str, prompt: &str) -> Result<String, String> {
    if !json {
        return tmux::start_worker(name, folder, account, token, command);
    }
    let handle = format!("{}{name}", crate::agent::PREFIX);
    crate::agent::stop(&handle)?;
    // Before the start, so the new process's first lines are read.
    with_db(&app.state::<Db>(), |c| crate::agent::reset(c, &handle))?;
    crate::agent::start(name, folder, account, token, command, Some(prompt))
}

/// Takes a slot of the repository at `folder` for item `item` (`take_slot_for`) and checks `branch` out there: detached
/// at GitHub's tip for a pull request's follow-up, which may find the branch checked out elsewhere. Records the slot on
/// the item before the pool lets go. Call it holding `STARTING`.
fn take_slot(app: &AppHandle, folder: &str, item: &QueueItem, branch: &str) -> Result<String, String> {
    let db = app.state::<Db>();
    let checkout = if matches!(item.kind.as_deref(), Some("checks" | "conflict" | "change" | "deklonk")) {
        crate::git::Checkout::Detached(branch)
    } else {
        crate::git::Checkout::Branch(branch)
    };
    take_slot_for(&home(app)?, folder, item.id, checkout, &|| with_db(&db, db::all_queue_items), &|slot| with_db(&db, |c| db::set_worktree(c, item.id, Some(slot))))
}

/// Takes a slot of the repository at `folder` (git.rs `take_slot`, in `~/harness-harness/worktrees/<folder name>`) for
/// item `id`, a queue worker or a conversation (main.rs `harness worktree`), and returns its path. A slot is in use while
/// another item that is queued, at work, waiting on its checks or talking holds it (`items`, read inside the pool's
/// lock), or a process runs in it. `hold` records the slot on item `id`.
pub fn take_slot_for(
    home: &Path,
    folder: &str,
    id: i64,
    checkout: crate::git::Checkout,
    items: &dyn Fn() -> Result<Vec<QueueItem>, String>,
    hold: &dyn Fn(&str) -> Result<(), String>,
) -> Result<String, String> {
    let processes = crate::git::process_folders();
    let in_use = |p: &Path| if held_by_another(&items()?, id, p) { Ok(true) } else { processes.as_ref().map(|f| crate::git::runs_in(f, p)).map_err(Clone::clone) };
    let root = home.join("harness-harness/worktrees").join(Path::new(folder).file_name().unwrap_or_default());
    crate::git::take_slot(Path::new(folder), &root, &in_use, checkout, &|p| hold(&p.to_string_lossy())).map(|p| p.to_string_lossy().into_owned())
}

/// Renames the free `agent-<n>` slots (the pool's old name) of every repository in `folders` to `wt-<m>` (git.rs
/// `rename_old_slots`); a slot is in use as in `take_slot_for`.
pub fn rename_old_slots(home: &Path, folders: &[String], items: &[QueueItem]) {
    let processes = crate::git::process_folders();
    let in_use = |p: &Path| if held_by_another(items, 0, p) { Ok(true) } else { processes.as_ref().map(|f| crate::git::runs_in(f, p)).map_err(Clone::clone) };
    for folder in folders {
        let root = home.join("harness-harness/worktrees").join(Path::new(folder).file_name().unwrap_or_default());
        crate::git::rename_old_slots(Path::new(folder), &root, &in_use);
    }
}

/// Whether an item other than `id` that is queued, at work, waiting on its checks or talking holds the working tree `path`:
/// its own, or one a `conflict` item resolves a pull request's conflicts in.
fn held_by_another(items: &[QueueItem], id: i64, path: &Path) -> bool {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let held = |w: &str| real(Path::new(w)) == real(path);
    items.iter().any(|i| {
        i.id != id
            && matches!(i.state.as_str(), "queued" | "working" | "checks" | "talking")
            && (i.worktree.as_deref().is_some_and(held) || i.merged_prs.iter().filter_map(|pr| pr.worktree.as_deref()).any(held))
    })
}

/// Gives back the slot `slot` of item `item`, waiting on the checks of its pull request in `folder` (`has_pr`: open or
/// merged), when git.rs `release_slot` allows; the item then holds none. A slot that cannot go yet is tried at the next read.
fn release_slot(app: &AppHandle, folder: &str, item: &QueueItem, slot: &str, has_pr: bool) -> Result<(), String> {
    let db = app.state::<Db>();
    let limit = with_db(&db, agents_at_once)?;
    let processes = crate::git::process_folders();
    let in_use = |p: &Path| processes.as_ref().map(|f| crate::git::runs_in(f, p)).map_err(Clone::clone);
    let branch = item.branch.as_deref().unwrap_or_default();
    if crate::git::release_slot(Path::new(folder), Path::new(slot), branch, limit, has_pr, &in_use).is_ok() {
        with_db(&db, |c| db::set_worktree(c, item.id, None))?;
    }
    Ok(())
}

/// The rule a worker on Fable gets after its own: how to add items to the queue when its item asks for that
/// (`harness queue cleanup`, main.rs `queue_cleanup`). Empty on any other model, which that command refuses.
fn worker_cleanup_rules(model: Option<&str>) -> String {
    if model != Some("fable") {
        return String::new();
    }
    prompts::fill(prompts::text(include_str!("../../prompts/worker-cleanup.md")), &[("harness", &prompts::harness())])
}

/// The rule every worker gets after its own: how to tick a box of its item's checklist (main.rs `item_tick`).
fn worker_tick_rules() -> String {
    prompts::fill(prompts::text(include_str!("../../prompts/worker-tick.md")), &[("harness", &prompts::harness())])
}

/// The box lines (`- [ ] …`, `- [x] …`) of a brief: each one's line index, whether it is ticked, and its text.
fn boxes(brief: &str) -> impl Iterator<Item = (usize, bool, &str)> {
    brief.split_inclusive('\n').enumerate().filter_map(|(i, l)| {
        let l = l.trim_start();
        let (ticked, text) = match l.strip_prefix("- [ ]") {
            Some(t) => (false, t),
            None => (true, l.strip_prefix("- [x]").or_else(|| l.strip_prefix("- [X]"))?),
        };
        Some((i, ticked, text.trim()))
    })
}

/// Ticks the one unchecked box (`- [ ] …` line) of `brief` whose text is `text`, or, when none is, the one that contains
/// it: rewrites that line's `[ ]` to `[x]` and leaves every other character as it was. Err says why when no box or
/// several match.
pub fn tick(brief: &str, text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Give the text of the box to tick.".into());
    }
    let lines: Vec<&str> = brief.split_inclusive('\n').collect();
    let boxes: Vec<(usize, bool, &str)> = boxes(brief).collect();
    let open: Vec<&(usize, bool, &str)> = boxes.iter().filter(|b| !b.1).collect();
    let exact: Vec<_> = open.iter().filter(|b| b.2 == text).collect();
    let found: Vec<_> = if exact.is_empty() { open.iter().filter(|b| b.2.contains(text)).collect() } else { exact };
    match found.as_slice() {
        [b] => {
            let mut out = lines.iter().map(|l| l.to_string()).collect::<Vec<_>>();
            out[b.0] = out[b.0].replacen("- [ ]", "- [x]", 1);
            Ok(out.concat())
        }
        [] if boxes.iter().any(|b| b.1 && b.2.contains(text)) => Err(format!("The box \"{text}\" is ticked already.")),
        [] => Err(format!("No unticked box matches \"{text}\".")),
        _ => Err(format!(
            "{} unticked boxes match \"{text}\"; give more of the text: {}",
            found.len(),
            found.iter().map(|b| format!("\"{}\"", b.2)).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The first message a worker restarted mid-work by `move_off_limits` gets.
const CONTINUE: &str = prompts::text(include_str!("../../prompts/messages/continue.md"));

/// Moves each running worker and conversation of a project on Automatic off an account at its usage limit, to the one
/// `accounts::pick` gives: restarts its Claude in the same pane, resuming the same session. Run every minute (main.rs
/// `watch_usage`). A session stays when every account is at its limit, so it moves once per limit hit.
pub fn move_off_limits(app: &AppHandle) -> Result<(), String> {
    let db = app.state::<Db>();
    let usage = crate::commands::settings::usage_dir(app)?;
    let now = crate::usage::now();
    let limited = |a: &str| crate::usage::limited_until(&usage, a, now).is_some();
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    for item in with_db(&db, db::all_queue_items)? {
        let (Some(pane), Some(session_id)) = (item.worker_pane.as_deref(), item.worker_session_id.as_deref()) else { continue };
        let on_auto = projects.iter().any(|p| p.id == item.project_id && p.automatic);
        // A conversation's first seconds belong to `watch_start`.
        let starting = STARTING_TALKS.lock().unwrap_or_else(|e| e.into_inner()).contains(&item.id) || switching(item.id);
        if !on_auto || starting || !matches!(item.state.as_str(), "working" | "checks" | "talking") {
            continue;
        }
        let current = if crate::agent::is_json(pane) {
            crate::agent::account(pane)
        } else {
            let Some(session) = tmux::pane_session(pane) else { continue };
            tmux::account(&session)
        };
        let current = current.unwrap_or_else(|| accounts::MAIN.into());
        if !limited(&current) {
            continue;
        }
        let next = with_db(&db, |c| accounts::pick(c, Some(accounts::AUTO), &usage))?;
        if limited(&next) {
            continue;
        }
        if let Err(e) = resume(app, &projects, &item, pane, session_id, &next, None) {
            eprintln!("queue: item {}: could not move it to {next}: {e}", item.id);
        }
    }
    Ok(())
}

/// Starts `item`'s session `session_id` again with `--resume` on `account`, in its tmux pane `pane` or as its `json:`
/// agent. A worker cut off mid-work is told to go on; `note`, given only for an agent without a terminal, is said instead.
fn resume(app: &AppHandle, projects: &[db::Project], item: &QueueItem, pane: &str, session_id: &str, account: &str, note: Option<Option<&str>>) -> Result<(), String> {
    let token = accounts::token_for(account)?;
    let mut command = resume_command(app, item, session_id)?;
    // Only a worker cut off mid-work is told to go on; one waiting for its checks or for the user waits on.
    let go_on = item.state == "working" && !report_path(app, item.id)?.exists();
    let json = crate::agent::is_json(pane);
    if go_on && !json {
        command += &format!(" {}", tmux::shell_quote(CONTINUE));
    }
    save_launch(&data_dir(app)?, item.id, &command)?;
    if !json {
        let session = tmux::pane_session(pane).ok_or("Its tmux pane is gone.")?;
        return tmux::restart(&session, pane, account, token.as_deref(), &command);
    }
    let project = projects.iter().find(|p| p.id == item.project_id).ok_or("This item's project no longer exists.")?;
    let first = note.unwrap_or(go_on.then_some(CONTINUE));
    crate::agent::stop(pane)?;
    with_db(&app.state::<Db>(), |c| crate::agent::reset(c, pane))?;
    let name = pane.strip_prefix(crate::agent::PREFIX).unwrap_or(pane);
    crate::agent::start(name, &main_folder(app, project)?, account, token.as_deref(), &command, first).map(drop)
}

/// The `claude --resume` command that goes on with `item`'s session `session_id`, before any first message.
fn resume_command(app: &AppHandle, item: &QueueItem, session_id: &str) -> Result<String, String> {
    let rules = data_dir(app)?.join(format!("worker-rules-{}.md", item.id));
    let model = item.model.as_deref().filter(|m| tmux::MODELS.contains(m));
    let mut command = claude_command(app, session_id, &rules, item.persona.as_deref(), model, item.state == "talking")?.replacen("--session-id", "--resume", 1);
    let own = item.merged_prs.iter().filter_map(|pr| pr.worktree.as_deref());
    let trees: Vec<&str> = item.worktree.as_deref().into_iter().chain(own).filter(|w| !w.is_empty()).collect();
    if !trees.is_empty() {
        command += &format!(" --add-dir {}", trees.iter().map(|w| tmux::shell_quote(w)).collect::<Vec<_>>().join(" "));
    }
    Ok(command)
}

/// When each item's JSON agent was last started again by `restart_agents`.
static RESTARTED: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(Default::default);

/// How long after a restart an agent that dies again is left dead, so the usual checks end it (`check_worker`,
/// `step`'s ended conversation) rather than it restarting every few seconds.
const RESTART_AGAIN: Duration = Duration::from_secs(60);

/// Starts again each worker and conversation whose agent without a terminal has died (a Mac sleep, a crash, a quit),
/// resuming its session on the account it ran on; one cut off mid-turn is told so. Called on every `step`.
fn restart_agents(app: &AppHandle) {
    let db = app.state::<Db>();
    let (Ok(projects), Ok(items)) = (with_db(&db, |c| db::list_projects(c, false)), with_db(&db, db::all_queue_items)) else { return };
    let now = Instant::now();
    for item in items.iter().filter(|i| matches!(i.state.as_str(), "working" | "checks" | "talking")) {
        let (Some(pane), Some(session_id)) = (item.worker_pane.as_deref(), item.worker_session_id.as_deref()) else { continue };
        if !crate::agent::is_json(pane) || crate::agent::alive(pane) || switching(item.id) {
            continue;
        }
        // A conversation's first seconds belong to `watch_start`; a worker that wrote its report is done.
        let starting = STARTING_TALKS.lock().unwrap_or_else(|e| e.into_inner()).contains(&item.id);
        if starting || item.state == "working" && report_path(app, item.id).is_ok_and(|p| p.exists()) {
            continue;
        }
        let mut restarted = RESTARTED.lock().unwrap_or_else(|e| e.into_inner());
        if restarted.get(&item.id).is_some_and(|t| now.duration_since(*t) < RESTART_AGAIN) {
            continue;
        }
        // Read again: the user may have ended it since the list was read.
        if with_db(&db, |c| db::queue_item(c, item.id)).ok().and_then(|i| i.worker_pane).as_deref() != Some(pane) {
            continue;
        }
        restarted.insert(item.id, now);
        let account = crate::agent::account(pane).unwrap_or_else(|| accounts::MAIN.into());
        let note = (!crate::agent::ended(pane)).then_some(CUT_OFF);
        if let Err(e) = resume(app, &projects, item, pane, session_id, &account, Some(note)) {
            eprintln!("queue: item {}: could not start its agent again: {e}", item.id);
        }
    }
}

/// Items switching between a JSON agent and a terminal (`open_in_terminal`, `back_to_json`), and until when: the
/// queue leaves them alone meanwhile, and a second switch waits.
static SWITCHING: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(Default::default);

/// How long after a switch the queue leaves the item alone, while its new pane or process starts.
const SWITCH_SETTLE: Duration = Duration::from_secs(10);

fn switching(id: i64) -> bool {
    SWITCHING.lock().unwrap_or_else(|e| e.into_inner()).get(&id).is_some_and(|t| *t > Instant::now())
}

/// Runs `switch` for item `id` unless a switch of it is running or just ran; see `SWITCHING`.
fn guard_switch(id: i64, switch: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    {
        let mut map = SWITCHING.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if map.get(&id).is_some_and(|t| *t > now) {
            return Err("It is already switching; try again in a few seconds.".into());
        }
        // Until the switch ends: no step, restart or account move touches it.
        map.insert(id, now + Duration::from_secs(3600));
    }
    let result = switch();
    SWITCHING.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Instant::now() + SWITCH_SETTLE);
    nudge();
    result
}

/// Stops item `id`'s JSON agent and resumes its session in a tmux session of the same name, so the user can work
/// in it directly, and returns its pane. Its agent folder stays, for `back_to_json`.
pub fn open_in_terminal(app: &AppHandle, id: i64) -> Result<String, String> {
    let mut opened = String::new();
    guard_switch(id, || {
        let db = app.state::<Db>();
        let item = with_db(&db, |c| db::queue_item(c, id))?;
        let (Some(pane), Some(session_id)) = (item.worker_pane.as_deref(), item.worker_session_id.as_deref()) else { return Err("Nothing runs for this item.".into()) };
        if !crate::agent::is_json(pane) {
            return Err("It already runs in a terminal.".into());
        }
        let projects = with_db(&db, |c| db::list_projects(c, false))?;
        let project = projects.iter().find(|p| p.id == item.project_id).ok_or("This item's project no longer exists.")?;
        let account = crate::agent::account(pane).unwrap_or_else(|| accounts::MAIN.into());
        let command = resume_command(app, &item, session_id)?;
        crate::agent::stop(pane)?;
        if crate::agent::alive(pane) {
            return Err("Its agent did not stop.".into());
        }
        let name = pane.strip_prefix(crate::agent::PREFIX).unwrap_or(pane);
        let token = accounts::token_for(&account)?;
        save_launch(&data_dir(app)?, id, &command)?;
        let terminal = tmux::start_worker(name, &main_folder(app, project)?, &account, token.as_deref(), &command)?;
        with_db(&db, |c| db::set_agent_pane(c, id, &terminal, "terminal"))?;
        opened = terminal;
        Ok(())
    })?;
    Ok(opened)
}

/// Closes item `id`'s terminal from `open_in_terminal` and resumes its session as its JSON agent again.
pub fn back_to_json(app: &AppHandle, id: i64) -> Result<(), String> {
    guard_switch(id, || {
        let db = app.state::<Db>();
        let item = with_db(&db, |c| db::queue_item(c, id))?;
        let (Some(pane), Some(session_id), Some(folder)) = (item.worker_pane.as_deref(), item.worker_session_id.as_deref(), item.agent_folder.as_deref()) else {
            return Err("This item has no agent to go back to.".into());
        };
        if crate::agent::is_json(pane) {
            return Err("It already runs without a terminal.".into());
        }
        let account = tmux::pane_session(pane).and_then(|s| tmux::account(&s)).unwrap_or_else(|| accounts::MAIN.into());
        let _ = tmux::kill_pane(pane);
        let handle = format!("{}{folder}", crate::agent::PREFIX);
        let projects = with_db(&db, |c| db::list_projects(c, false))?;
        resume(app, &projects, &item, &handle, session_id, &account, Some(None))?;
        with_db(&db, |c| db::set_agent_pane(c, id, &handle, "json")).map(drop)
    })
}

/// What an agent started again after its process ended mid-turn is told first.
const CUT_OFF: &str = "Your last turn was cut off: Harness stopped while you were working, and has started you again. Check what you had done before it stopped, then go on.";

/// The `claude` command a worker or a conversation starts with, before its first message: its session, the agents
/// file, the usage settings, the Harness tools for a conversation (`tools`), its rules, its persona (if it still exists;
/// always CONVERSATION_PERSONA for a conversation, so one saved as `researcher` or `actor` resumes as it), its model
/// and the permission mode from Settings.
fn claude_command(app: &AppHandle, session_id: &str, rules: &Path, persona: Option<&str>, model: Option<&str>, tools: bool) -> Result<String, String> {
    let db = app.state::<Db>();
    let data = data_dir(app)?;
    let q = |p: &std::path::Path| tmux::shell_quote(&p.to_string_lossy());
    // Read access to attached images through a rule, not `--add-dir`, which asks to trust the folder in every new session.
    // An absolute path in a rule starts with `//`.
    let mut settings: serde_json::Value = serde_json::from_str(&crate::usage::settings(&data.join("usage"))?).map_err(|e| e.to_string())?;
    settings["permissions"] = serde_json::json!({ "allow": [format!("Read(/{}/**)", data.join("attachments").to_string_lossy())] });
    // The tools' flags come before another option: `--mcp-config` and `--allowedTools` take every word up to the next one.
    let mut command = format!(
        "exec claude --session-id {session_id} --agents \"$(cat {})\" --settings {}{} --append-system-prompt-file {}",
        q(&data.join(crate::commands::settings::AGENTS_FILE)),
        tmux::shell_quote(&settings.to_string()),
        if tools { crate::tools::flags(app)? } else { String::new() },
        q(rules),
    );
    let persona = if tools { Some(CONVERSATION_PERSONA) } else { persona };
    if let Some(p) = persona.filter(|p| !p.is_empty() && with_db(&db, personas::load).is_ok_and(|s| s.personas.iter().any(|x| x.name == *p))) {
        command += &format!(" --agent {}", tmux::shell_quote(p));
    }
    if let Some(m) = model {
        command += &format!(" --model {m}");
    }
    let mode = with_db(&db, crate::commands::settings::read_settings)?.permission_mode;
    if !mode.is_empty() {
        command += &format!(" --permission-mode {}", tmux::shell_quote(&mode));
    }
    Ok(command)
}

/// The rules a conversation gets after the Settings rules, the project's and the secrets rules: how to talk, and how
/// to propose a queue item (`harness queue add`, main.rs `queue_add`), and on Fable how to add a cleanup item without
/// the user (`harness queue cleanup`, main.rs `queue_cleanup`). With `tools`, how to operate Harness for project
/// `project` through the Harness tools (tools.rs).
fn conversation_rules(fable: bool, tools: bool, project: &str) -> String {
    let harness = prompts::harness();
    let mut rules = prompts::fill(prompts::text(include_str!("../../prompts/conversation.md")), &[("harness", &harness)]);
    if tools {
        rules += "\n\n";
        rules += &prompts::fill(prompts::text(include_str!("../../prompts/conversation-harness.md")), &[("project", project)]);
    }
    if fable {
        rules += "\n\n";
        rules += &prompts::fill(prompts::text(include_str!("../../prompts/conversation-cleanup.md")), &[("harness", &harness)]);
    }
    rules
}

/// The persona every conversation runs as.
const CONVERSATION_PERSONA: &str = "chat";

/// Conversations still in their first seconds, which `step` leaves alone while `watch_start` may move them to another model.
static STARTING_TALKS: LazyLock<Mutex<std::collections::HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Starts a conversation in project `project` whose first message is `text` with `images`: a row in state `talking`
/// and a `claude` in its own tmux session, outside the queue and its limit, as CONVERSATION_PERSONA; `persona` may
/// name it, or `researcher` or `actor` (the two it replaced), or be empty or None. Returns the row.
pub fn start_conversation(app: &AppHandle, project: &str, text: &str, images: &[String], model: Option<&str>, persona: Option<&str>) -> Result<QueueItem, String> {
    let persona = match persona.unwrap_or("") {
        "" | CONVERSATION_PERSONA | "researcher" | "actor" => CONVERSATION_PERSONA,
        other => return Err(format!("A conversation cannot run as {other}.")),
    };
    let m = match model {
        None => 0,
        Some(name) => tmux::MODELS.iter().position(|x| *x == name).ok_or_else(|| format!("There is no model called {name}."))?,
    };
    let db = app.state::<Db>();
    let item = with_db(&db, |c| db::add_conversation(c, project, text, images, persona))?;
    with_db(&db, |c| db::add_event(c, item.id, "action", Some("add")))?;
    STARTING_TALKS.lock().unwrap_or_else(|e| e.into_inner()).insert(item.id);
    if let Err(e) = talk(app, item.id, m) {
        STARTING_TALKS.lock().unwrap_or_else(|e| e.into_inner()).remove(&item.id);
        remove_worker_files(app, item.id);
        with_db(&db, |c| db::archive_queue_item(c, item.id, false))?;
        return Err(e);
    }
    with_db(&db, |c| db::queue_item(c, item.id))
}

/// Starts conversation `id`'s `claude` on tmux::MODELS[m], records its pane, then watches its first seconds.
fn talk(app: &AppHandle, id: i64, m: usize) -> Result<(), String> {
    let db = app.state::<Db>();
    let item = with_db(&db, |c| db::queue_item(c, id))?;
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    let project = projects.iter().find(|p| p.id == item.project_id).ok_or("This project no longer exists.")?;
    let folder = main_folder(app, project)?;
    let data = data_dir(app)?;
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &crate::commands::settings::usage_dir(app)?))?;
    let token = accounts::token_for(&account)?;

    let global = with_db(&db, crate::commands::settings::read_settings)?.rules;
    let rules = [global.trim(), crate::commands::terminals::worker_rules(app, project)?.trim(), tmux::secrets_rules().trim(), queue_link_rules().trim(), conversation_rules(tmux::MODELS[m] == "fable", app.try_state::<crate::tools::Tools>().is_some(), &project.id).trim()].iter().filter(|r| !r.is_empty()).copied().collect::<Vec<_>>().join("\n\n");
    let rules = tmux::write_rules(&data, &format!("worker-rules-{id}.md"), &format!("{rules}\n"))?.ok_or("The conversation has no rules.")?;
    let mut prompt = item.text.trim().to_string();
    if !item.images.is_empty() {
        prompt.push_str("\n\nImages that come with it; Read each one:\n");
        item.images.iter().for_each(|i| prompt.push_str(&format!("- {i}\n")));
    }
    let prompts = data.join("queue-prompts");
    std::fs::create_dir_all(&prompts).map_err(|e| e.to_string())?;
    let prompt_file = prompts.join(format!("{id}.md"));
    let json = json_agents(app)?;
    if !json {
        std::fs::write(&prompt_file, &prompt).map_err(|e| e.to_string())?;
    }

    let q = |p: &std::path::Path| tmux::shell_quote(&p.to_string_lossy());
    let session_id = uuid::Uuid::new_v4().to_string();
    let mut command = claude_command(app, &session_id, &rules, item.persona.as_deref(), Some(tmux::MODELS[m]), true)?;
    if m + 1 < tmux::MODELS.len() {
        command += &format!(" --fallback-model {}", tmux::MODELS[m + 1..].join(","));
    }
    if !json {
        command += &format!(" \"$(cat {f} && rm {f})\"", f = q(&prompt_file));
    }

    save_launch(&data, id, &command)?;
    let pane = start_session(app, json, &format!("queue-talk-{id}-{}", tmux::MODELS[m]), &folder, &account, token.as_deref(), &command, &prompt)?;
    let old = item.worker_pane;
    if !with_db(&db, |c| db::set_talking(c, id, &pane, &session_id, tmux::MODELS[m]))? {
        // The user ended the conversation while it started.
        let _ = tmux::kill_pane(&pane);
        remove_worker_files(app, id);
        STARTING_TALKS.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        return Ok(());
    }
    // A conversation started again on the same model without a terminal keeps its handle.
    if let Some(old) = old.filter(|o| *o != pane) {
        let _ = tmux::kill_pane(&old);
    }
    let app = app.clone();
    std::thread::spawn(move || watch_start(&app, id, &pane, m));
    Ok(())
}

/// How long a conversation's start is watched for a model it cannot use.
const TALK_START: Duration = Duration::from_secs(30);

/// Watches a conversation's first seconds: if its pane closes or shows that the model cannot be used, it starts again
/// on the next model of tmux::MODELS, as the triager does.
/// shortcut: reads the screen for the triager's phrases for 30 s only, so a reply that quotes one of them moves the
/// conversation too, and a model that runs out later stays; read the transcript's API errors if either happens.
fn watch_start(app: &AppHandle, id: i64, pane: &str, m: usize) {
    let until = Instant::now() + TALK_START;
    let failed = loop {
        std::thread::sleep(Duration::from_secs(3));
        let lines = if crate::agent::is_json(pane) { crate::agent::screen_lines(pane) } else { tmux::screen_lines(pane) };
        match lines {
            Err(_) => break true,
            Ok(lines) if model_unavailable(&lines.join("\n")) => break true,
            Ok(_) if Instant::now() >= until => break false,
            Ok(_) => {}
        }
    };
    if failed && m + 1 < tmux::MODELS.len() {
        if let Err(e) = talk(app, id, m + 1) {
            eprintln!("queue: conversation {id}: {e}");
        } else {
            return;
        }
    }
    STARTING_TALKS.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
}

/// The judge's instructions. The criteria are a first set, for the owner to tune.
const JUDGE_RULES: &str = prompts::text(include_str!("../../prompts/judge.md"));

/// The judge's model.
const JUDGE_MODEL: &str = "claude-fable-5-2";
/// How long a pull request's head commit is open before it is judged.
const JUDGE_AFTER: Duration = Duration::from_secs(60);
/// A diff longer than this is a no without asking the judge.
const JUDGE_MAX_DIFF: usize = 200_000;

/// When this loop first saw each folder's pull request at each head commit.
static FIRST_SEEN: LazyLock<Mutex<HashMap<(String, i64, String), Instant>>> = LazyLock::new(Mutex::default);

/// One background loop, every 30 s: judges each open pull request the user wrote, in every folder of every project,
/// once its head commit has been open a minute, and saves the verdict; it merges nothing. A push moves the head, which
/// drops the verdict, so the new head is judged again. Judges run one at a time.
pub fn judge_prs(app: AppHandle) {
    std::thread::spawn(move || loop {
        if let Err(e) = judge_step(&app) {
            eprintln!("judge: {e}");
        }
        std::thread::sleep(Duration::from_secs(30));
    });
}

fn judge_step(app: &AppHandle) -> Result<(), String> {
    let db = app.state::<Db>();
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    let verdicts = with_db(&db, db::verdicts)?;
    // A repository in two folders is judged once.
    let mut heads = HashSet::new();
    let mut seen = HashSet::new();
    for project in &projects {
        for folder in project.folders.iter().map(|f| f.path.as_str()) {
            // Not a GitHub repository, or GitHub did not answer: its verdicts stay until it does.
            let Ok(prs) = crate::git::pull_requests(Path::new(folder)) else { continue };
            let prs = prs.as_array().map_or(&[][..], |v| v);
            let open = |n: i64, head: &str| prs.iter().any(|p| p["number"] == n && p["headRefOid"] == head);
            for v in verdicts.iter().filter(|v| v.folder == folder && !open(v.number, &v.head)) {
                with_db(&db, |c| db::delete_verdict(c, folder, v.number))?;
            }
            for pr in prs {
                let (Some(number), Some(head)) = (pr["number"].as_i64(), pr["headRefOid"].as_str()) else { continue };
                let key = (folder.to_string(), number, head.to_string());
                seen.insert(key.clone());
                let first = *FIRST_SEEN.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert_with(Instant::now);
                // Only the user's own, ready pull requests: someone else's is theirs to merge.
                if pr["mine"] != true || pr["isDraft"] == true || !heads.insert(head.to_string()) {
                    continue;
                }
                let title = pr["title"].as_str().unwrap_or_default();
                match verdicts.iter().find(|v| v.folder == folder && v.number == number && v.head == head) {
                    Some(_) => {}
                    None if first.elapsed() >= JUDGE_AFTER => {
                        let (yes, reason) = judge(app, project, folder, number).unwrap_or_else(|e| (false, format!("The judge failed: {e}")));
                        with_db(&db, |c| db::save_verdict(c, folder, number, head, yes, &reason))?;
                        eprintln!("judge: #{number} {title} in {folder}: {}: {reason}", if yes { "yes" } else { "no" });
                    }
                    None => {}
                }
            }
        }
    }
    FIRST_SEEN.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| seen.contains(k));
    Ok(())
}

/// The newest merged pull request in `merged` (`gh pr list`, newest first) whose head branch or title names deklonk.
fn deklonk_pr(merged: &Value) -> Option<&Value> {
    let named = |p: &Value, k: &str| p[k].as_str().is_some_and(|s| s.to_lowercase().contains("deklonk"));
    merged.as_array()?.iter().find(|p| named(p, "headRefName") || named(p, "title"))
}

/// Asks the judge (`JUDGE_RULES`) about pull request `number` in `folder`: whether it could merge by itself, and why.
/// With no deklonk pull request merged into its branch, the answer is no without asking.
fn judge(app: &AppHandle, project: &db::Project, folder: &str, number: i64) -> Result<(bool, String), String> {
    let cwd = Path::new(folder);
    let n = number.to_string();
    let pr: Value = serde_json::from_str(&crate::git::run("gh", cwd, &["pr", "view", &n, "--json", "title,body,headRefName"])?).map_err(|e| e.to_string())?;
    let branch = pr["headRefName"].as_str().unwrap_or_default();
    let merged: Value = serde_json::from_str(&crate::git::run(
        "gh",
        cwd,
        &["pr", "list", "--base", branch, "--state", "merged", "--json", "number,title,body,headRefName"],
    )?)
    .map_err(|e| e.to_string())?;
    let Some(deklonk) = deklonk_pr(&merged) else {
        return Ok((false, "No deklonk pull request merged into this branch.".into()));
    };
    let diff = crate::git::run("gh", cwd, &["pr", "diff", &n])?;
    if diff.len() > JUDGE_MAX_DIFF {
        return Ok((false, "The diff is too long to merge without the user.".into()));
    }
    let message = format!(
        "Pull request #{number}: {}\n\n## Description\n{}\n\n## Deklonk pull request #{}: {}\n{}\n\n## Diff\n```diff\n{diff}\n```\n",
        pr["title"].as_str().unwrap_or_default(),
        pr["body"].as_str().unwrap_or_default(),
        deklonk["number"],
        deklonk["title"].as_str().unwrap_or_default(),
        deklonk["body"].as_str().unwrap_or_default()
    );
    let token = {
        let db = app.state::<Db>();
        let account = with_db(&db, |c| accounts::pick(c, project.choice(), &crate::commands::settings::usage_dir(app)?))?;
        accounts::token_for(&account)?
    };
    let schema = json!({
        "type": "object",
        "properties": { "yes": { "type": "boolean" }, "reason": { "type": "string" } },
        "required": ["yes", "reason"],
        "additionalProperties": false,
    })
    .to_string();
    let mut cmd = Command::new("claude");
    cmd.current_dir(cwd)
        .args(["-p", "--no-session-persistence", "--model", JUDGE_MODEL])
        .args(["--output-format", "json", "--json-schema", &schema])
        .args(["--tools", "Read,Grep,Glob", "--permission-mode", "dontAsk"])
        .args(["--strict-mcp-config", "--disable-slash-commands", "--exclude-dynamic-system-prompt-sections"])
        .args(["--append-system-prompt", JUDGE_RULES])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(t) = &token {
        cmd.env("CLAUDE_CODE_OAUTH_TOKEN", t);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start Claude Code: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(message.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| {
        let err = String::from_utf8_lossy(&out.stderr);
        err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it gave no answer").to_string()
    })?;
    let b = &v["structured_output"];
    match (v["is_error"] == true, b["yes"].as_bool(), b["reason"].as_str()) {
        (false, Some(yes), Some(reason)) => Ok((yes, reason.trim().to_string())),
        _ => Err(v["result"].as_str().filter(|r| !r.is_empty()).unwrap_or("it returned no verdict").to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{checks_run, covers, deklonk_pr, first_message, free_branch, prompt_sections, front_position, held_by_another, conflict_brief, prs_text, waiting, model_unavailable, ready, deklonk_ready, report_prs, report_repo, same_part, set_working_limit, to_start, working_limit, worker_cleanup_rules, WAIT};
    use serde_json::{json, Value};
    use std::collections::{HashMap, HashSet};
    use std::path::Path;
    use std::time::Instant;
    use crate::db::{self, QueueItem};

    #[test]
    fn deklonk_pr_picks_the_newest_named_by_branch_or_title() {
        let merged = json!([
            {"number": 9, "title": "fix: typo", "headRefName": "typo"},
            {"number": 8, "title": "refactor: Split run", "headRefName": "Deklonk-run"},
            {"number": 7, "title": "DEKLONK: older", "headRefName": "x"},
        ]);
        assert_eq!(deklonk_pr(&merged).map(|p| p["number"].clone()), Some(json!(8)));
        assert_eq!(deklonk_pr(&json!([{"number": 7, "title": "a DEKLONK pass", "headRefName": "x"}])).map(|p| p["number"].clone()), Some(json!(7)));
        assert!(deklonk_pr(&json!([{"number": 9, "title": "fix", "headRefName": "typo"}])).is_none());
        assert!(deklonk_pr(&json!([])).is_none());
    }

    #[test]
    fn prompt_sections_lists_the_sources_in_the_order_claude_code_reads_them() {
        let root = std::env::temp_dir().join(format!("harness-raw-prompt-{}", std::process::id()));
        let (home, data, folder) = (root.join("home"), root.join("data"), root.join("work/repo"));
        for d in [home.join(".claude/rules"), data.clone(), folder.join(".claude")] {
            std::fs::create_dir_all(&d).unwrap();
        }
        let f = folder.to_string_lossy().into_owned();
        let records = super::sessions::records_dir(&home.join(".claude"), &f);
        std::fs::create_dir_all(records.join("memory")).unwrap();
        for (p, t) in [
            (data.join("launch-7.sh"), "exec claude --session-id s"),
            (data.join("worker-rules-7.md"), "rules"),
            (data.join("agents.json"), r#"{"coder":{"prompt":"persona"}}"#),
            (home.join(".claude/CLAUDE.md"), "global"),
            (home.join(".claude/rules/b.md"), "rule b"),
            (home.join(".claude/rules/a.md"), "rule a"),
            (root.join("work/CLAUDE.md"), "parent"),
            (folder.join("CLAUDE.md"), "project"),
            (records.join("memory/MEMORY.md"), "memory"),
            (records.join("s.jsonl"), "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"first\"}]}}\n"),
        ] {
            std::fs::write(p, t).unwrap();
        }
        let out = prompt_sections(&home, &data, 7, Some("coder"), &f, Some("s"));
        let _ = std::fs::remove_dir_all(&root);
        let at = |t: &str| out.find(&format!("\n\n{t}\n")).unwrap_or_else(|| panic!("{t} missing from {out}"));
        let order = ["exec claude --session-id s", "rules", "persona", "global", "rule a", "rule b", "parent", "project", "memory", "first"].map(at);
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{out}");
        assert!(out.starts_with("===== Command line: "));
    }

    #[test]
    fn first_message_takes_a_plain_or_a_block_message() {
        assert_eq!(first_message("{\"type\":\"summary\"}\n{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}").as_deref(), Some("hi"));
        assert_eq!(first_message("{\"type\":\"assistant\"}"), None);
    }

    #[test]
    fn free_branch_adds_a_number_past_local_and_remote_branches() {
        let root = std::env::temp_dir().join(format!("harness-queue-test-{}-free-branch", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir, origin) = (root.join("repo"), root.join("origin.git"));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |d: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(d)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&dir, &["init", "-q"]);
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "a"]);
        assert_eq!(free_branch(&dir, "add-charts"), "add-charts");
        git(&root, &["init", "-q", "--bare", "origin.git"]);
        git(&dir, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&dir, &["branch", "add-charts"]);
        // Only on GitHub: pushed, then deleted here.
        git(&dir, &["branch", "add-charts-2"]);
        git(&dir, &["push", "-q", "origin", "add-charts-2"]);
        git(&dir, &["branch", "-D", "add-charts-2"]);
        // A longer branch that ends the same does not count.
        git(&dir, &["push", "-q", "origin", "main:x/add-charts-3"]);
        assert_eq!(free_branch(&dir, "add-charts"), "add-charts-3");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn item(id: i64, project: &str, state: &str) -> QueueItem {
        QueueItem {
            id,
            project_id: project.into(),
            position: id,
            state: state.into(),
            text: String::new(),
            images: vec![],
            description: None,
            persona: None,
            model: None,
            model_reason: None,
            size: None,
            overlaps: vec![],
            note: None,
            triager_session_id: None,
            error: None,
            created_at: String::new(),
            updated_at: String::new(),
            worker_pane: None,
            worker_session_id: None,
            branch: None,
            worktree: None,
            attempts: 0,
            worker_report: None,
            kind: None,
            pr_number: None,
            pr_url: None,
            category: None,
            pr_folder: None,
            checks_head: None,
            pr_failure: None,
            added_by: None,
            overnight: false,
            merged_prs: vec![],
            archived_at: None,
            deleted: false,
            mode: None,
            group_id: None,
            parent_id: None,
            spawn_type: None,
            spawn_kind: None,
            agent_kind: None,
            agent_folder: None,
            name: None,
            agent_written: false,
            step: None,
            agent_working: false,
            agent_asking: false,
            agent_asked: None,
            agent_tokens: None,
            wait: None,
            deklonk: None,
        }
    }


    #[test]
    fn only_a_fable_worker_is_told_how_to_add_queue_items() {
        let rules = worker_cleanup_rules(Some("fable"));
        assert!(rules.contains("queue cleanup <file>") && rules.contains("Only when your item asks"));
        for model in [Some("opus"), Some("sonnet"), None] {
            assert_eq!(worker_cleanup_rules(model), "");
        }
    }

    #[test]
    fn a_saved_merged_clean_up_never_starts_or_holds_the_queue() {
        let projects = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let merged = |id, project| QueueItem { kind: Some("merged".into()), pr_folder: Some("/r".into()), ..item(id, project, "queued") };
        let items = vec![merged(1, "a"), merged(2, "b"), item(3, "b", "queued"), item(4, "c", "queued")];
        // Project a has only the old clean-up, so b comes first and c, below it, also starts.
        assert_eq!(to_start(&projects, &items, 5, false, &|_| true, &|_| Vec::new()), (vec![3, 4], Some(("b".into(), 1))));
    }

    #[test]
    fn starts_the_first_waiting_project_and_the_one_below_it() {
        let projects = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let items = vec![item(1, "a", "queued"), item(2, "a", "queued"), item(3, "b", "queued"), item(4, "c", "queued")];
        // a's items take places first, then b's; spare places do not pass down to c.
        assert_eq!(to_start(&projects, &items, 5, false, &|_| true, &|_| Vec::new()), (vec![1, 2, 3], Some(("a".into(), 2))));
        assert_eq!(to_start(&projects, &items, 2, false, &|_| true, &|_| Vec::new()), (vec![1, 2], Some(("a".into(), 2))));
        // With a empty, b and c share the places.
        assert_eq!(to_start(&projects, &items[2..], 5, false, &|_| true, &|_| Vec::new()), (vec![3, 4], Some(("b".into(), 1))));
        // The project directly below counts even with no items: c still waits.
        let gap = vec![item(1, "a", "queued"), item(4, "c", "queued")];
        assert_eq!(to_start(&projects, &gap, 5, false, &|_| true, &|_| Vec::new()), (vec![1], Some(("a".into(), 1))));
    }

    #[test]
    fn the_working_cap_limits_how_many_items_start() {
        let c = db::open(":memory:").unwrap();
        assert_eq!(working_limit(&c, 4).unwrap(), 4);
        set_working_limit(&c, 9, 4).unwrap();
        assert_eq!(working_limit(&c, 4).unwrap(), 4);
        set_working_limit(&c, 3, 4).unwrap();
        // "Agents at once" lowered below the cap wins.
        assert_eq!(working_limit(&c, 2).unwrap(), 2);
        let projects = vec!["a".to_string()];
        let items = vec![item(1, "a", "queued"), item(2, "a", "queued")];
        set_working_limit(&c, 1, 4).unwrap();
        assert_eq!(to_start(&projects, &items, working_limit(&c, 4).unwrap(), false, &|_| true, &|_| Vec::new()).0, vec![1]);
        set_working_limit(&c, 0, 4).unwrap();
        assert_eq!(to_start(&projects, &items, working_limit(&c, 4).unwrap(), false, &|_| true, &|_| Vec::new()).0, Vec::<i64>::new());
    }

    #[test]
    fn running_workers_take_places_and_an_item_waits_for_the_ones_above_it() {
        let projects = vec!["a".to_string()];
        let items = vec![item(1, "b", "working"), item(2, "a", "queued")];
        assert_eq!(to_start(&projects, &items, 2, false, &|_| true, &|_| Vec::new()).0, vec![2]);
        assert_eq!(to_start(&projects, &items, 1, false, &|_| true, &|_| Vec::new()).0, Vec::<i64>::new());
        let below = vec![item(1, "a", "working"), item(2, "a", "queued")];
        assert_eq!(to_start(&projects, &below, 4, false, &|_| true, &|_| Vec::new()).0, vec![2]);
    }

    #[test]
    fn a_working_item_does_not_stop_the_items_below_it() {
        let projects = vec!["a".to_string()];
        let items = vec![item(1, "a", "working"), item(2, "a", "queued"), item(3, "a", "queued"), item(4, "a", "queued")];
        assert_eq!(to_start(&projects, &items, 4, false, &|_| true, &|_| Vec::new()), (vec![2, 3, 4], Some(("a".into(), 4))));
        assert_eq!(to_start(&projects, &items, 2, false, &|_| true, &|_| Vec::new()).0, vec![2]);
    }

    #[test]
    fn two_queued_items_that_overlap_start_one_at_a_time() {
        let projects = vec!["a".to_string()];
        let items = vec![item(1, "a", "queued"), item(2, "a", "queued"), item(3, "a", "queued")];
        let files = |id: i64| match id {
            1 | 2 => vec!["src/queue.rs (to_start)".to_string()],
            _ => vec!["src/queue.rs (message)".to_string()],
        };
        assert_eq!(to_start(&projects, &items, 4, false, &|_| true, &files).0, vec![1, 3]);
        // Once the first runs, the second still waits; when it has gone, the second starts.
        let running = vec![item(1, "a", "working"), item(2, "a", "queued")];
        assert_eq!(to_start(&projects, &running, 4, false, &|_| true, &files).0, Vec::<i64>::new());
        assert_eq!(to_start(&projects, &running[1..], 4, false, &|_| true, &files).0, vec![2]);
    }

    #[test]
    fn same_part_matches_a_shared_path_and_part_name() {
        let f = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!same_part(&f(&["src/a.rs (one)"]), &f(&["src/a.rs (two)"])));
        assert!(same_part(&f(&["src/a.rs (one, two)"]), &f(&["src/a.rs (two)"])));
        assert!(same_part(&f(&["src/a.rs"]), &f(&["src/a.rs (two)"])));
        assert!(!same_part(&f(&["src/a.rs"]), &f(&["src/b.rs"])));
        assert!(!same_part(&[], &f(&["src/a.rs"])));
    }

    #[test]
    fn any_item_left_in_a_project_holds_lower_projects() {
        let projects = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        for state in ["triaging", "working", "checks", "hold", "failed"] {
            let items = vec![item(1, "a", state), item(2, "c", "queued")];
            assert_eq!(to_start(&projects, &items, 4, false, &|_| true, &|_| Vec::new()), (vec![], Some(("a".into(), 1))), "{state}");
        }
        let idle = vec![item(1, "a", "hold"), item(4, "a", "failed"), item(2, "c", "queued")];
        assert_eq!(to_start(&projects, &idle, 4, false, &|_| true, &|_| Vec::new()), (vec![], Some(("a".into(), 2))));
    }

    #[test]
    fn a_new_item_waits_and_a_held_one_waits_at_any_age() {
        let now = Instant::now();
        let waits = HashMap::from([(1, now + WAIT), (2, now - WAIT)]);
        let none = HashSet::new();
        assert!(!ready(1, &none, &waits, now), "briefed under 30 seconds ago");
        assert!(ready(2, &none, &waits, now), "briefed over 30 seconds ago");
        assert!(ready(3, &none, &waits, now), "briefed before Harness started");
        let held = HashSet::from([2, 3]);
        assert!(!ready(2, &held, &waits, now) && !ready(3, &held, &waits, now));
        // An item that is not ready is passed over, and it still holds lower projects back.
        let projects = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let items = vec![item(1, "a", "queued"), item(2, "a", "queued"), item(4, "c", "queued")];
        assert_eq!(to_start(&projects, &items, 4, false, &|id| ready(id, &none, &waits, now), &|_| Vec::new()), (vec![2], Some(("a".into(), 2))));
    }

    #[test]
    fn an_untriaged_item_stops_the_items_below_it_and_lower_projects() {
        let projects = vec!["a".to_string(), "b".to_string()];
        let untriaged = vec![item(1, "a", "triaging"), item(2, "a", "queued"), item(3, "b", "queued")];
        // The project directly below a is not stopped.
        assert_eq!(to_start(&projects, &untriaged, 4, false, &|_| true, &|_| Vec::new()), (vec![3], Some(("a".into(), 2))));
        let triaged = vec![item(1, "a", "queued"), item(2, "a", "queued"), item(3, "b", "queued")];
        assert_eq!(to_start(&projects, &triaged, 1, false, &|_| true, &|_| Vec::new()).0, vec![1]);
        // Items above it still start.
        let below = vec![item(1, "a", "queued"), item(2, "a", "triaging"), item(3, "a", "queued")];
        assert_eq!(to_start(&projects, &below, 4, false, &|_| true, &|_| Vec::new()).0, vec![1]);
    }

    #[test]
    fn a_held_item_stops_every_item_below_it_and_an_overlapping_one_does_not() {
        let projects = vec!["a".to_string()];
        let overlap = vec![item(9, "b", "working"), item(1, "a", "queued"), item(2, "a", "queued"), item(3, "a", "queued")];
        let files = |id: i64| if id == 9 || id == 1 { vec!["src/App.tsx (QueueRow)".to_string()] } else { Vec::new() };
        assert_eq!(to_start(&projects, &overlap, 4, false, &|_| true, &files).0, vec![2, 3]);
        let held = vec![item(1, "a", "hold"), item(2, "a", "queued"), item(3, "a", "queued")];
        assert_eq!(to_start(&projects, &held, 4, false, &|_| true, &|_| Vec::new()).0, Vec::<i64>::new());
        // Once the held item leaves the queue, the items below it start.
        assert_eq!(to_start(&projects, &held[1..], 4, false, &|_| true, &|_| Vec::new()).0, vec![2, 3]);
    }

    #[test]
    fn a_proposed_item_neither_starts_nor_counts_nor_holds_lower_items() {
        let projects = vec!["a".to_string(), "b".to_string()];
        let only = vec![item(1, "a", "proposed"), item(2, "b", "queued")];
        assert_eq!(to_start(&projects, &only, 4, false, &|_| true, &|_| Vec::new()), (vec![2], Some(("b".into(), 1))));
        let above = vec![item(1, "a", "proposed"), item(2, "a", "queued"), item(3, "a", "queued")];
        assert_eq!(to_start(&projects, &above, 2, false, &|_| true, &|_| Vec::new()), (vec![2, 3], Some(("a".into(), 2))));
    }

    #[test]
    fn a_project_left_out_of_to_start_neither_starts_nor_holds_lower_projects() {
        // A paused project is left out of `projects`; its running worker still takes a place.
        let projects = vec!["b".to_string()];
        let items = vec![item(1, "a", "queued"), item(2, "a", "working"), item(3, "b", "queued"), item(4, "b", "queued")];
        assert_eq!(to_start(&projects, &items, 2, false, &|_| true, &|_| Vec::new()), (vec![3], Some(("b".into(), 2))));
    }

    #[test]
    fn a_slot_is_held_by_another_live_item_only() {
        let at = |id, state: &str, w: &str| QueueItem { worktree: Some(w.into()), ..item(id, "p", state) };
        let slot = Path::new("/nowhere/agent-1");
        let items = [at(1, "talking", "/nowhere/agent-1"), at(2, "done", "/nowhere/agent-2"), at(3, "checks", "/nowhere/agent-3")];
        assert!(held_by_another(&items, 9, slot));
        // An item's own slot does not stop it from taking that slot again.
        assert!(!held_by_another(&items, 1, slot));
        // A finished item holds nothing.
        assert!(!held_by_another(&items, 9, Path::new("/nowhere/agent-2")));
        assert!(held_by_another(&items, 9, Path::new("/nowhere/agent-3")));
        // A conflict item holds each pull request's own working tree it resolves in.
        let own = db::MergedPr { worktree: Some("/nowhere/agent-4".into()), ..merged(5, "b") };
        let conflict = [QueueItem { merged_prs: vec![own], ..item(4, "p", "working") }];
        assert!(held_by_another(&conflict, 9, Path::new("/nowhere/agent-4")));
        assert!(!held_by_another(&conflict, 4, Path::new("/nowhere/agent-4")));
    }

    fn overnight(id: i64, project: &str, state: &str) -> QueueItem {
        QueueItem { overnight: true, ..item(id, project, state) }
    }

    #[test]
    fn an_overnight_item_does_not_block_the_item_below_it() {
        let projects = vec!["a".to_string(), "b".to_string()];
        let items = vec![overnight(1, "a", "queued"), item(2, "a", "queued")];
        assert_eq!(to_start(&projects, &items, 4, true, &|_| true, &|_| Vec::new()), (vec![2], Some(("a".into(), 1))));
        // Nor does it hold a lower project.
        let lower = vec![overnight(1, "a", "queued"), item(2, "b", "queued")];
        assert_eq!(to_start(&projects, &lower, 4, true, &|_| true, &|_| Vec::new()), (vec![2], Some(("b".into(), 1))));
    }

    #[test]
    fn an_overnight_item_waits_while_another_item_is_queued_or_working() {
        let projects = vec!["a".to_string(), "b".to_string()];
        let queued = vec![overnight(1, "a", "queued"), item(2, "b", "queued")];
        assert!(!to_start(&projects, &queued, 4, true, &|_| false, &|_| Vec::new()).0.contains(&1));
        let working = vec![overnight(1, "a", "queued"), item(2, "b", "working")];
        assert_eq!(to_start(&projects, &working, 4, true, &|_| true, &|_| Vec::new()), (vec![], Some(("b".into(), 1))));
        let triaging = vec![overnight(1, "a", "queued"), item(2, "b", "triaging")];
        assert_eq!(to_start(&projects, &triaging, 4, true, &|_| true, &|_| Vec::new()).0, Vec::<i64>::new());
    }

    #[test]
    fn an_overnight_item_starts_at_night_once_the_queues_are_empty() {
        let projects = vec!["a".to_string(), "b".to_string()];
        let items = vec![item(1, "a", "proposed"), overnight(2, "b", "queued"), overnight(3, "b", "queued")];
        assert_eq!(to_start(&projects, &items, 4, true, &|_| true, &|_| Vec::new()), (vec![2], None));
        assert_eq!(to_start(&projects, &items, 4, false, &|_| true, &|_| Vec::new()), (vec![], None));
        assert_eq!(to_start(&projects, &items, 4, true, &|_| false, &|_| Vec::new()), (vec![], None));
        // A running overnight item does not stop the next one.
        let next = vec![overnight(2, "b", "working"), overnight(3, "b", "queued")];
        assert_eq!(to_start(&projects, &next, 4, true, &|_| true, &|_| Vec::new()), (vec![3], None));
        assert_eq!(to_start(&projects, &next, 1, true, &|_| true, &|_| Vec::new()), (vec![], None));
    }

    #[test]
    fn finishing_items_go_below_the_front_run_and_above_the_rest() {
        assert_eq!(front_position(&[]), 1);
        assert_eq!(front_position(&[(1, false), (2, false)]), 1);
        assert_eq!(front_position(&[(1, true), (2, true), (3, false)]), 3);
        assert_eq!(front_position(&[(1, true), (2, true)]), 3);
        // One dragged down the queue is not part of the front run.
        assert_eq!(front_position(&[(1, true), (2, false), (3, true)]), 2);
    }

    fn merged(number: i64, branch: &str) -> db::MergedPr {
        db::MergedPr { number, title: format!("Title {number}"), branch: branch.to_string(), note: String::new(), into_branch: None, worktree: None }
    }

    fn conflicting(number: i64, branch: &str) -> db::MergedPr {
        db::MergedPr { note: "main".into(), ..merged(number, branch) }
    }

    #[test]
    fn one_conflict_item_waits_per_repository() {
        let waiting_item = |id, kind: &str, state, folder: &str, pane: Option<&str>| QueueItem {
            kind: Some(kind.into()),
            pr_folder: Some(folder.into()),
            worker_pane: pane.map(Into::into),
            merged_prs: vec![conflicting(id, "b")],
            ..item(id, "a", state)
        };
        let items = vec![
            waiting_item(1, "conflict", "working", "/r", Some("%1")),
            waiting_item(2, "merged", "queued", "/r", None),
            waiting_item(3, "conflict", "queued", "/other", None),
            waiting_item(4, "conflict", "queued", "/r", None),
        ];
        assert_eq!(waiting(&items, "conflict", "/r").map(|i| i.id), Some(4));
        // Once its worker started, a new conflict gets an item of its own; old merged items and checks are never joined.
        assert_eq!(waiting(&items, "merged", "/r").map(|i| i.id), None);
        assert_eq!(waiting(&items[..3], "conflict", "/r").map(|i| i.id), None);
        assert_eq!(waiting(&items, "checks", "/r").map(|i| i.id), None);
    }

    #[test]
    fn a_combined_conflict_item_names_each_pull_request() {
        let prs = [conflicting(328, "fix-a"), db::MergedPr { note: "fix-a".into(), ..conflicting(329, "feat-b") }];
        let brief = conflict_brief(&prs);
        assert!(brief.contains("- #328 (Title 328): branch `fix-a`, base branch `main`, in your working tree"));
        assert!(brief.contains("- #329 (Title 329): branch `feat-b`, base branch `fix-a`, in your working tree"));
        assert!(brief.contains("`origin/fix-a` checked out") && brief.contains("report `done` with #328"));
        // One with a working tree of its own is resolved there; the shared tree has the first without one checked out.
        let own = [db::MergedPr { worktree: Some("/wt/wt-3".into()), ..prs[0].clone() }, prs[1].clone()];
        let brief = conflict_brief(&own);
        assert!(brief.contains("- #328 (Title 328): branch `fix-a`, base branch `main`, in its own working tree `/wt/wt-3`"));
        assert!(brief.contains("`origin/feat-b` checked out") && !brief.contains("`origin/fix-a` checked out"));
        let all = [own[0].clone(), db::MergedPr { worktree: Some("/wt/wt-4".into()), ..prs[1].clone() }];
        assert!(!conflict_brief(&all).contains("checked out, detached"));
        // The Resolve conflicts button sends no base branch when GitHub's list lacks it.
        let unknown = [prs[0].clone(), db::MergedPr { note: String::new(), ..prs[1].clone() }];
        assert!(conflict_brief(&unknown).contains("- #329 (Title 329): branch `feat-b`, in your working tree"));
        assert_eq!(prs_text(&prs), "Resolve the conflicts of pull requests #328, #329: Title 328; Title 329");
        assert_eq!(prs_text(&prs[..1]), "Resolve the conflicts of pull request #328: Title 328");
        let combined = QueueItem { kind: Some("conflict".into()), pr_number: Some(328), pr_folder: Some("/repo".into()), merged_prs: prs.to_vec(), ..item(1, "p", "queued") };
        assert!(covers(&combined, "/repo", 329));
    }

    #[test]
    fn a_pull_request_inside_a_combined_clean_up_counts_as_taken() {
        let combined = QueueItem {
            kind: Some("merged".into()),
            pr_number: Some(328),
            pr_folder: Some("/repo".into()),
            merged_prs: vec![merged(328, "a"), merged(329, "b")],
            ..item(1, "p", "queued")
        };
        assert!(covers(&combined, "/repo", 329));
        assert!(covers(&combined, "/repo", 328));
        assert!(!covers(&combined, "/repo", 330));
        assert!(!covers(&combined, "/other", 329));
    }

    #[test]
    fn only_a_conflict_item_for_the_pull_request_takes_a_conflict() {
        let pr = |id: i64, kind: Option<&str>| QueueItem {
            kind: kind.map(Into::into),
            pr_number: Some(7),
            pr_folder: Some("/repo".into()),
            branch: Some("feat-a".into()),
            ..item(id, "p", "queued")
        };
        // The ticket that opened the pull request, on its branch, takes a checks fix but not a conflict.
        let ticket = [pr(1, None)];
        assert!(super::taken_by(&ticket, "conflict", "/repo", 7, "feat-a").is_none());
        assert_eq!(super::taken_by(&ticket, "checks", "/repo", 7, "feat-a").map(|i| i.id), Some(1));
        let both = [pr(1, None), pr(2, Some("conflict"))];
        assert_eq!(super::taken_by(&both, "conflict", "/repo", 7, "feat-a").map(|i| i.id), Some(2));
        assert!(super::taken_by(&both, "conflict", "/repo", 8, "feat-b").is_none());
        assert!(super::taken_by(&both, "change", "/repo", 7, "feat-a").is_none());
        assert!(super::conflict_brief(&[conflicting(7, "feat-a")]).trim_end().ends_with("## Approach\nResolve the conflicts in pull request #7."));
    }

    #[test]
    fn ticks_the_one_box_that_matches_and_nothing_else() {
        let brief = "## Approach\n### Phase 1: base\n- [ ] Add the command\n- [ ] Add the command's tests\n  - [x] Done before\nText - [ ] not a box\n- [ x] not a box\n";
        assert_eq!(
            super::tick(brief, "Add the command").unwrap(),
            "## Approach\n### Phase 1: base\n- [x] Add the command\n- [ ] Add the command's tests\n  - [x] Done before\nText - [ ] not a box\n- [ x] not a box\n"
        );
        assert_eq!(super::tick(brief, " tests ").unwrap(), brief.replacen("- [ ] Add the command's", "- [x] Add the command's", 1));
        assert!(super::tick(brief, "Add the").unwrap_err().starts_with("2 unticked boxes match"));
        assert_eq!(super::tick(brief, "Missing").unwrap_err(), "No unticked box matches \"Missing\".");
        assert_eq!(super::tick(brief, "Done before").unwrap_err(), "The box \"Done before\" is ticked already.");
        assert!(super::tick(brief, "").is_err());
        // A file without a final newline keeps it that way.
        assert_eq!(super::tick("- [ ] one", "one").unwrap(), "- [x] one");
    }

    #[test]
    fn a_change_goes_on_the_same_pull_request() {
        let same = super::change_brief(7, "Title", "feat-a", "Fix the label");
        assert!(same.contains("git push origin HEAD:feat-a") && same.contains("gh pr edit 7") && same.contains("Open no new pull request"));
        assert!(!same.contains("gh pr create"));
        let ticket = "## Approach\n- [x] Part one\n- [ ] Part two\n  - [ ] Part three\n";
        assert_eq!(super::unchecked_boxes(ticket), ["Part two", "Part three"]);
        assert!(super::unchecked_boxes("## Approach\nNo boxes.\n").is_empty());
    }

    #[test]
    fn reads_the_pull_request_number_from_a_done_report() {
        assert_eq!(report_prs("done\n#273\nChecked with cargo test."), [273]);
        assert_eq!(report_prs("done\nOpened #41, then #42."), [41, 42]);
        assert!(report_prs("done\nNo number here, # 5, [#207](https://harness.invalid/queue/207)").is_empty());
    }

    #[test]
    fn a_pull_request_is_deklonk_work_when_its_table_is_all_green() {
        let table = |rows: &str| format!("Intro.\n\n## Before and after\n| Function | Branches | Coverage | CRAP |\n|---|---|---|---|\n| `f` (before) | 14 | 0% | 210.0 |\n{rows}\n## Next\n");
        assert!(deklonk_ready(&table("| `f` | 6 | 100% | 6.0 |\n| `g` | 9 | 100% | 9.0 |")));
        assert!(!deklonk_ready(&table("| `f` | 6 | 100% | 6.0 |\n| `g` | 9 | 99% | 9.0 |")));
        assert!(!deklonk_ready(&table("| `f` | 10 | 100% | 10.0 |")));
        assert!(!deklonk_ready(&table("")), "only a before row");
        assert!(!deklonk_ready("A pull request with no table.\n| a | b |\n|---|---|\n| 1 | 2 |"));
        // Columns found by name, in any order, with others between; arrows and before/after columns give the after value.
        assert!(deklonk_ready("| crap | Mutation | function | coverage | branches |\n|-|-|-|-|-|\n| 12 → 6 | 5/5 | `f` | 0% -> 100% | 6 |"));
        assert!(!deklonk_ready("| Function | Branches | Coverage | CRAP |\n|-|-|-|-|\n| `f` | 6 | 100% → 80% | 6 |"));
        assert!(deklonk_ready("| Function | Branches | Coverage before | Coverage after | CRAP before | CRAP after |\n|-|-|-|-|-|-|\n| `f` | 6 | 0% | 100% | 42 | 6 |"));
        assert!(!deklonk_ready("| Function | Branches | Coverage before | Coverage after | CRAP before | CRAP after |\n|-|-|-|-|-|-|\n| `f` | 6 | 100% | 100% | 6 | 12 |"));
    }

    #[test]
    fn reads_the_pull_request_repository_from_a_link_in_the_report() {
        let report = "done\n#297\n- See [PR #12](https://github.com/A/b/pull/12) and [PR #297](https://github.com/AdeptMind/ai-agents/pull/297).";
        assert_eq!(report_repo(report, 297).as_deref(), Some("AdeptMind/ai-agents"));
        assert_eq!(report_repo(report, 29), None);
        assert_eq!(report_repo("done\n#297", 297), None);
    }

    #[test]
    fn moves_on_only_when_the_model_cannot_be_used() {
        assert!(model_unavailable("The triager failed: You're out of usage credits. Switch to another model, or manage usage credits at https://claude.ai/settings/usage?from=cc_cli_limit_message, to continue."));
        assert!(model_unavailable("The triager stopped: [claude-code:unrecognized_model] {\"model\":\"fable\"}"));
        assert!(!model_unavailable("The triager failed: it returned no brief"));
        assert!(!model_unavailable("The triager stopped: it gave no answer"));
    }

    #[test]
    fn a_heads_check_runs_count_once_all_have_finished() {
        let run = |a: &str, b: Option<&str>, c: &str| json!({ "started_at": a, "completed_at": b, "conclusion": c });
        let done = [run("2026-01-01T10:01:00Z", Some("2026-01-01T10:09:00Z"), "success"), run("2026-01-01T10:00:00Z", Some("2026-01-01T10:05:00Z"), "failure")];
        assert_eq!(
            checks_run("h", &done),
            Some(json!({ "head": "h", "started": "2026-01-01T10:00:00Z", "finished": "2026-01-01T10:09:00Z", "passed": false }))
        );
        assert_eq!(checks_run("h", &[run("2026-01-01T10:00:00Z", None, "")]), None);
        assert_eq!(checks_run("h", &[]), None);
    }


    #[test]
    fn conflict_event_is_added_only_when_the_conflict_changes() {
        use super::conflict_event;
        let conflicting = json!({"mergeable": "CONFLICTING"});
        let clean = json!({"mergeable": "MERGEABLE"});
        assert_eq!(conflict_event(&conflicting, None), Some("conflict"));
        assert_eq!(conflict_event(&conflicting, Some("conflict_cleared")), Some("conflict"));
        assert_eq!(conflict_event(&conflicting, Some("conflict")), None);
        assert_eq!(conflict_event(&clean, Some("conflict")), Some("conflict_cleared"));
        assert_eq!(conflict_event(&clean, Some("conflict_cleared")), None);
        assert_eq!(conflict_event(&clean, None), None);
        assert_eq!(conflict_event(&json!({}), Some("conflict")), Some("conflict_cleared"));
    }

    #[test]
    fn changed_head_branch_is_a_nonempty_branch_other_than_the_items() {
        use super::changed_head_branch;
        let on = |b: Option<&str>| QueueItem { branch: b.map(Into::into), ..item(1, "p", "checks") };
        let pr = json!({"headRefName": "theirs"});
        assert_eq!(changed_head_branch(&pr, &on(Some("mine"))), Some("theirs"));
        assert_eq!(changed_head_branch(&pr, &on(None)), Some("theirs"));
        assert_eq!(changed_head_branch(&pr, &on(Some("theirs"))), None);
        assert_eq!(changed_head_branch(&json!({"headRefName": ""}), &on(Some("mine"))), None);
        assert_eq!(changed_head_branch(&json!({}), &on(Some("mine"))), None);
    }

    #[test]
    fn just_opened_ticket_is_a_users_open_pull_request_not_yet_seen() {
        use super::just_opened_ticket;
        let open = json!({"state": "OPEN"});
        let ticket = item(1, "p", "checks");
        assert!(just_opened_ticket(&ticket, &open));
        assert!(!just_opened_ticket(&QueueItem { kind: Some("conflict".into()), ..item(1, "p", "checks") }, &open));
        assert!(!just_opened_ticket(&QueueItem { pr_url: Some("u".into()), ..item(1, "p", "checks") }, &open));
        assert!(!just_opened_ticket(&ticket, &json!({"state": "MERGED"})));
    }

    #[test]
    fn is_deklonk_pr_takes_the_kind_or_a_ready_description_without_a_live_deklonk_item() {
        use super::is_deklonk_pr;
        let ready = json!({"body": "| Function | Branches | Coverage | CRAP |\n|-|-|-|-|\n| `f` (before) | 20 | 0% | 420 |\n| `f` | 6 | 100% | 6.0 |"});
        let plain = json!({"body": "no table"});
        let deklonk = QueueItem { kind: Some("deklonk".into()), ..item(1, "p", "checks") };
        let ticket = item(1, "p", "checks");
        let unread = || -> Result<bool, String> { panic!("read the db") };
        assert_eq!(is_deklonk_pr(&deklonk, &plain, unread), Ok(true));
        assert_eq!(is_deklonk_pr(&ticket, &plain, unread), Ok(false));
        assert_eq!(is_deklonk_pr(&ticket, &json!({}), unread), Ok(false));
        assert_eq!(is_deklonk_pr(&ticket, &ready, || Ok(false)), Ok(true));
        assert_eq!(is_deklonk_pr(&ticket, &ready, || Ok(true)), Ok(false));
        assert_eq!(is_deklonk_pr(&ticket, &ready, || Err("db".into())), Err("db".to_string()));
    }

    #[test]
    fn pr_outcome_archives_keeps_waits_or_fails() {
        use super::{pr_outcome, PrOutcome::*};
        let pr = |state: &str| json!({"state": state, "headRefOid": "h2"});
        let checks = |state: &str| json!({"state": state});
        let told = |head: Option<&str>| QueueItem { checks_head: head.map(Into::into), ..item(1, "p", "checks") };
        let fresh = told(None);
        let unread = || -> Result<bool, String> { panic!("worked out waits") };
        // Merged or closed: archived whatever the checks, without working out whether it waits.
        for state in ["MERGED", "CLOSED", ""] {
            for c in ["passed", "none", "failed", "pending"] {
                assert_eq!(pr_outcome(&pr(state), &checks(c), &fresh, unread), Ok(Archive), "{state} {c}");
            }
        }
        // Open and passed (or no checks): kept while it waits, else archived.
        for c in ["passed", "none"] {
            assert_eq!(pr_outcome(&pr("OPEN"), &checks(c), &fresh, || Ok(true)), Ok(Keep));
            assert_eq!(pr_outcome(&pr("OPEN"), &checks(c), &fresh, || Ok(false)), Ok(Archive));
        }
        assert_eq!(pr_outcome(&pr("OPEN"), &checks("passed"), &fresh, || Err("db".into())), Err("db".to_string()));
        // Open and not passed: a failure on a head not yet told fails; anything else waits.
        assert_eq!(pr_outcome(&pr("OPEN"), &checks("pending"), &fresh, unread), Ok(Wait));
        assert_eq!(pr_outcome(&pr("OPEN"), &json!({}), &fresh, unread), Ok(Wait));
        assert_eq!(pr_outcome(&pr("OPEN"), &checks("failed"), &fresh, unread), Ok(Failed));
        assert_eq!(pr_outcome(&pr("OPEN"), &checks("failed"), &told(Some("h1")), unread), Ok(Failed));
        assert_eq!(pr_outcome(&pr("OPEN"), &checks("failed"), &told(Some("h2")), unread), Ok(Wait));
        // No head in the view reads as an empty one.
        assert_eq!(pr_outcome(&json!({"state": "OPEN"}), &checks("failed"), &told(Some("")), unread), Ok(Wait));
        assert_eq!(pr_outcome(&json!({"state": "OPEN"}), &checks("failed"), &fresh, unread), Ok(Failed));
    }

    #[test]
    fn pr_checks_reads_the_rollup_on_the_head() {
        use super::pr_checks;
        let pr = |rollup: Value| json!({"headRefOid": "h", "statusCheckRollup": rollup});
        let run = |name: &str, conclusion: &str| json!({"name": name, "status": "COMPLETED", "conclusion": conclusion});
        assert_eq!(pr_checks(&pr(json!([run("a", "SUCCESS")])))["state"], "passed");
        assert_eq!(pr_checks(&pr(json!([run("a", "SUCCESS"), run("b", "FAILURE")])))["failing"], json!(["b"]));
        assert_eq!(pr_checks(&pr(json!([{"name": "a", "status": "IN_PROGRESS"}])))["state"], "pending");
        assert_eq!(pr_checks(&json!({"headRefOid": "pr-checks-new-head"}))["state"], "pending", "no checks yet on a new head");
    }
}
