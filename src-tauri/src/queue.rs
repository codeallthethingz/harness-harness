//! A project's queue of work. Each item is the user's text and images plus a brief, which a triager writes: a short
//! `claude -p` run in the project's main folder that reads a little of the code and returns the brief as structured
//! output. Its opening (system prompt, tools, schema) is the same on every run so the prompt cache holds; all that
//! varies goes in the message, on stdin.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::db::{self, QueueItem};
use crate::{accounts, data_dir, home, personas, sessions, tmux, with_db, workspace, Db};

pub const SIZES: &[&str] = &["paper cut", "small", "large", "x-large"];
pub const WHENS: &[&str] = &["now", "tonight"];
/// How much of the triager's newest step a row shows.
const STEP_CHARS: usize = 60;

const RULES: &str = "You triage one item of work for a software project's queue. You do not do the work and you change \
no file: you read the item, look at the code just enough to plan it, and return a brief for whoever does it.

Keep the look short: at most five searches or file reads in all (Grep, Glob or Read), then answer. Read every image \
the item lists first; those reads do not count.

The brief:
- description: one line, under 80 characters, naming what the work does, like a title.
- files: the files the work will change, as paths from the project's folder. Empty if you could not tell.
- approach: how to do it, in short markdown: what to change in each file, and how to check it works.
- persona: the persona that should do the work, from the list below, or an empty string for none.
- model: the model to run it on, strongest first: fable, opus, sonnet, haiku. Start from the persona's own model, \
then move it:
  - Up toward fable when the cause is unknown, the work crosses the back end and the user interface (Rust and the \
UI, say), it involves timing or tmux state, or an earlier attempt failed.
  - Down toward sonnet or haiku when the exact file and change are known and nothing needs diagnosing.
- model_reason: one line saying why that model.
- size: paper cut (a line or two), small (one file or a short change), large (several files), x-large (big enough \
to split).
- when: now, unless the work is large, needs nobody watching and can wait for the night; then tonight. If the item \
says when, follow it.
- overlaps: the numbers of the other items in the message that will change any of the same files.

When the message asks for changes to a brief, start from the current brief, change what the note asks and keep the \
rest.";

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

/// The project's queue, each triaging item with its triager's newest step.
pub fn list(app: &AppHandle, project: &str) -> Result<Vec<QueueItem>, String> {
    let db = app.state::<Db>();
    let mut items = with_db(&db, |c| db::queue_items(c, project))?;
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

/// Starts a triager for the item, which must already be Triaging under `triager_session_id`, on its own thread.
pub fn start(app: &AppHandle, id: i64, triager_session_id: &str) -> Result<(), String> {
    let db = app.state::<Db>();
    let item = with_db(&db, |c| db::queue_item(c, id))?;
    let project = with_db(&db, |c| db::list_projects(c, true))?
        .into_iter()
        .find(|p| p.id == item.project_id)
        .ok_or("This item's project no longer exists.")?;
    let personas = with_db(&db, personas::load)?.personas;
    let others = with_db(&db, |c| db::queue_items(c, &item.project_id))?;
    let account = with_db(&db, |c| accounts::pick(c, project.choice(), &crate::usage_dir(app)?))?;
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
            "description": { "type": "string" },
            "files": { "type": "array", "items": { "type": "string" } },
            "approach": { "type": "string" },
            "persona": { "enum": names },
            "model": { "enum": tmux::MODELS },
            "model_reason": { "type": "string" },
            "size": { "enum": SIZES },
            "when": { "enum": WHENS },
            "overlaps": { "type": "array", "items": { "type": "integer" } },
        },
        "required": ["description", "files", "approach", "persona", "model", "model_reason", "size", "when", "overlaps"],
        "additionalProperties": false,
    });

    let message = message(app, &item, &others);
    let transcript = sessions::records_dir(&home(app)?.join(".claude"), &folder).join(format!("{triager_session_id}.jsonl"));
    let schema = schema.to_string();
    let session = triager_session_id.to_string();
    // Starts the triager on tmux::MODELS[m]; --fallback-model covers a busy model, and the models below it in order.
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
    let mut child = spawn(0)?;
    let app = app.clone();
    let triager_session_id = triager_session_id.to_string();
    let ids: Vec<i64> = others.iter().map(|o| o.id).filter(|&o| o != id).collect();
    // shortcut: a triager runs to its end even if its item is deleted meanwhile; its result is then dropped.
    std::thread::spawn(move || {
        let mut m = 0;
        let result = loop {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(message.as_bytes());
            }
            let out = child.wait_with_output();
            let result = out.map_err(|e| e.to_string()).and_then(|o| finish(&app, id, &triager_session_id, &o.stdout, &o.stderr, &ids));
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
        if let Err(e) = result {
            let _ = with_db(&app.state::<Db>(), |c| db::fail_triage(c, id, &triager_session_id, &e));
        }
    });
    Ok(())
}

/// Whether a triager failed because its model cannot be used on this account (no access, or out of usage credits),
/// so the next model down should try.
fn model_unavailable(error: &str) -> bool {
    let e = error.to_lowercase();
    ["out of usage credits", "switch to another model", "unrecognized_model", "not available", "do not have access", "don't have access", "may not have access"]
        .iter()
        .any(|p| e.contains(p))
}

/// What varies from run to run, after the fixed opening: the item, its images, the rest of the queue, and on a
/// revision the note and the current brief.
fn message(app: &AppHandle, item: &QueueItem, others: &[QueueItem]) -> String {
    let mut m = format!("The item to triage:\n\n{}\n", item.text.trim());
    if !item.images.is_empty() {
        m.push_str("\nImages that come with it; Read each one:\n");
        item.images.iter().for_each(|i| m.push_str(&format!("- {i}\n")));
    }
    m.push_str("\nThe other items in this queue:\n");
    let mut any = false;
    for o in others.iter().filter(|o| o.id != item.id && o.description.is_some()) {
        let brief = brief(app, o.id);
        let files = brief_files(&brief);
        let files = if files.is_empty() { "not known".to_string() } else { files.join(", ") };
        m.push_str(&format!("- {}: {}. Files: {files}\n", o.id, o.description.as_deref().unwrap_or_default()));
        any = true;
    }
    if !any {
        m.push_str("None.\n");
    }
    if let Some(note) = &item.note {
        m.push_str(&format!(
            "\nThe user asked for changes to the brief:\n\n{}\n\nThe current brief:\n\nDescription: {}\nPersona: {}\nModel: {} ({})\nSize: {}\nWhen: {}\n\n{}\n",
            note.trim(),
            item.description.as_deref().unwrap_or_default(),
            item.persona.as_deref().filter(|p| !p.is_empty()).unwrap_or("none"),
            item.model.as_deref().unwrap_or_default(),
            item.model_reason.as_deref().unwrap_or_default(),
            item.size.as_deref().unwrap_or_default(),
            item.when,
            brief(app, item.id).trim(),
        ));
    }
    m
}

/// Saves the brief from the triager's output, or returns why there is none.
fn finish(app: &AppHandle, id: i64, triager_session_id: &str, stdout: &[u8], stderr: &[u8], ids: &[i64]) -> Result<(), String> {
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
    let overlaps: Vec<i64> = b["overlaps"].as_array().into_iter().flatten().filter_map(|o| o.as_i64()).filter(|o| ids.contains(o)).collect();
    let dir = brief_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not save the brief: {e}"))?;
    // Under a new name and renamed only once the row takes it, so a dropped run never replaces a kept brief.
    let tmp = dir.join(format!("{id}-{triager_session_id}.md"));
    std::fs::write(&tmp, md).map_err(|e| format!("Could not save the brief: {e}"))?;
    let brief = db::Brief {
        description: &text("description"),
        persona: &text("persona"),
        model: &text("model"),
        model_reason: &text("model_reason"),
        size: &text("size"),
        when: &text("when"),
        overlaps: &overlaps,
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
    }
    kept.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::model_unavailable;

    #[test]
    fn moves_on_only_when_the_model_cannot_be_used() {
        assert!(model_unavailable("The triager failed: You're out of usage credits. Switch to another model, or manage usage credits at https://claude.ai/settings/usage?from=cc_cli_limit_message, to continue."));
        assert!(model_unavailable("The triager stopped: [claude-code:unrecognized_model] {\"model\":\"fable\"}"));
        assert!(!model_unavailable("The triager failed: it returned no brief"));
        assert!(!model_unavailable("The triager stopped: it gave no answer"));
    }
}
