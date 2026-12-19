//! The Slack triager (personas::SLACK_TRIAGER): which projects a new Slack conversation is about, and whether replies
//! go in its thread or the channel. Slack text comes from other people, so the triager runs locked down (locked.rs)
//! and can only answer in the shape below; ids it makes up are dropped. A mention inside a thread is always answered
//! in the thread.
//!
//! It is shown the images in the messages it reads, up to `MAX_IMAGES` of them.
//!
//! The triager first reads only the messages that mention the user. When it is sure of the projects from those, that
//! answer stands and Claude is later given only them; otherwise it reads the whole conversation.
//!
//! It can read, and only read, the folders of every project's contexts, to check a project's code for what the
//! conversation names before picking it.

use std::path::Path;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::locked::{self, Image};
use super::{channel, images};
use super::triage_prompt::{description, message, readme, Context, Conversation, Project};
use crate::db::{self, SlackMessage, SlackThread, REPLY_CHANNEL, REPLY_THREAD};
use crate::{personas, with_db, Db};

/// The most images one triage is shown, and the largest, in bytes, that the model takes.
const MAX_IMAGES: usize = 8;
const MAX_IMAGE: usize = 5 * 1024 * 1024;

/// What the triager decided, and whether from the mentions alone.
#[derive(Debug, PartialEq)]
pub struct Answer {
    pub projects: Vec<String>,
    pub reply_to: String,
    pub mention_only: bool,
}

/// Triages each open thread the triager has not answered for, saving its answer or why it failed.
pub fn pending(app: &AppHandle, token: &str) -> Result<(), String> {
    let db = app.state::<Db>();
    for thread in with_db(&db, db::untriaged_slack_threads)? {
        let result = with_db(&db, |c| db::slack_messages(c, thread.id)).and_then(|messages| ask(app, token, &thread, &messages));
        with_db(&db, |c| match &result {
            Ok(answer) => db::set_slack_triage(c, thread.id, &answer.projects, &answer.reply_to, answer.mention_only),
            Err(e) => db::set_slack_triage_error(c, thread.id, e),
        })?;
    }
    Ok(())
}

fn ask(app: &AppHandle, token: &str, thread: &SlackThread, messages: &[SlackMessage]) -> Result<Answer, String> {
    let projects = with_db(&app.state::<Db>(), |c| db::visible_projects(c, false))?;
    let listed = projects.iter().map(|p| seen_by_triager(&app.state::<Db>(), p)).collect::<Result<Vec<_>, String>>()?;
    let about = if thread.direct { String::new() } else { channel::about(token, &thread.channel) };
    let ids: Vec<&str> = projects.iter().map(|p| p.id.as_str()).collect();
    let folders = readable_folders(&listed);
    let run = |messages: &[SlackMessage], mention_only| {
        let (attached, images) = shown(app, messages);
        let conversation = Conversation { thread, about: &about, messages, mention_only, attached: &attached };
        let prompt = message(&listed, &conversation);
        locked::run(app, personas::SLACK_TRIAGER, &schema(), &prompt, &images, &folders).map(|v| answer(&v, &ids, thread, mention_only))
    };
    if let Some(mentions) = mentions_alone(messages) {
        let first = run(&mentions, true)?;
        if first.mention_only {
            return Ok(first);
        }
    }
    run(messages, false)
}

/// The images in `messages` the triager is shown, in order, with their Slack file ids; one that could not be
/// downloaded or is too large is left out.
fn shown(app: &AppHandle, messages: &[SlackMessage]) -> (Vec<String>, Vec<Image>) {
    let fetched = messages.iter().flat_map(|m| &m.files).filter_map(|f| images::fetch(app, f).ok().map(|(path, bytes)| (f, path, bytes)));
    let small = fetched.filter(|(_, _, bytes)| bytes.len() <= MAX_IMAGE).take(MAX_IMAGES);
    small.map(|(f, path, bytes)| (f.id.clone(), Image { media_type: images::media_type(&path), bytes })).unzip()
}

/// The messages that mention the user, when there are some and others besides them.
pub fn mentions_alone(messages: &[SlackMessage]) -> Option<Vec<SlackMessage>> {
    let mentions: Vec<SlackMessage> = messages.iter().filter(|m| m.mention).cloned().collect();
    (!mentions.is_empty() && mentions.len() < messages.len()).then_some(mentions)
}

/// The triager's answer for `thread`, keeping only ids of real projects, and where replies go unless the thread fixes
/// that (db.rs `fixed_reply_to`).
/// `mention_only`: it read only the mentions, so the answer counts as from them alone only when it was sure and picked
/// a project; picking none from the mentions alone sends it on to the whole conversation.
pub fn answer(v: &Value, ids: &[&str], thread: &SlackThread, mention_only: bool) -> Answer {
    let picked = v["projects"].as_array().map(Vec::as_slice).unwrap_or_default();
    let projects: Vec<String> = picked.iter().filter_map(Value::as_str).filter(|id| ids.contains(id)).map(String::from).collect();
    let asked = if v["reply_to"] == REPLY_CHANNEL { REPLY_CHANNEL } else { REPLY_THREAD };
    let sure = mention_only && v["sure"] == true && !projects.is_empty();
    Answer { projects, reply_to: db::fixed_reply_to(thread.direct, thread.in_thread).unwrap_or(asked).into(), mention_only: sure }
}

/// The folders of the projects' contexts that exist, each once: what the triager may read.
pub fn readable_folders(projects: &[Project]) -> Vec<String> {
    let mut folders: Vec<String> = projects.iter().flat_map(|p| &p.contexts).map(|c| c.path.clone()).filter(|f| Path::new(f).is_dir()).collect();
    folders.sort();
    folders.dedup();
    folders
}

/// `project` as the triager sees it: each context with its folder, the context mapper's description of it and its README's start.
pub fn seen_by_triager(db: &Db, project: &db::Project) -> Result<Project, String> {
    let mut contexts = Vec::new();
    for f in &project.project_contexts {
        let entries = with_db(db, |c| db::context_entries(c, &project.id, &f.path))?;
        let folder = Path::new(&f.path);
        let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.path.clone());
        contexts.push(Context { name, path: f.path.clone(), description: description(&entries), readme: readme(folder) });
    }
    Ok(Project { id: project.id.clone(), name: project.name.clone(), contexts })
}

/// The shape of the triager's answer.
fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "projects": { "type": "array", "items": { "type": "string" } },
            "reply_to": { "type": "string", "enum": [REPLY_THREAD, REPLY_CHANNEL] },
            "sure": { "type": "boolean" },
        },
        "required": ["projects", "reply_to", "sure"],
        "additionalProperties": false,
    })
}
