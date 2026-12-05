//! Claude Code sessions on this computer that have Remote Control turned on. No Tauri.
//!
//! shortcut: reads Claude Code's own `~/.claude/sessions/<pid>.json` records, an
//! undocumented format; replace when Claude Code offers a supported way to list them.
//! shortcut: sub-agents come from Claude Code's private `teams/` and `projects/` files too;
//! replace together with the session records.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pid: u32,
    /// Present only while Remote Control is on for the session.
    bridge_session_id: Option<String>,
    name: Option<String>,
    cwd: String,
    session_id: Option<String>,
    #[serde(skip_deserializing)]
    working: bool,
    #[serde(skip_deserializing)]
    fable: bool,
    /// Live teammates, then unfinished in-process sub-agents, then those closed within the hour.
    #[serde(skip_deserializing)]
    agents: Vec<Agent>,
}

#[derive(Debug, Serialize)]
pub struct Agent {
    name: String,
    working: bool,
    fable: bool,
    closed: bool,
}

/// How long a closed agent is still listed.
const RECENT: Duration = Duration::from_secs(60 * 60);

/// Running sessions with Remote Control on, read from `claude` (the `~/.claude` directory).
/// A missing or unreadable directory gives none.
pub fn list(claude: &Path) -> Vec<Session> {
    let Ok(entries) = std::fs::read_dir(claude.join("sessions")) else {
        return Vec::new();
    };
    let panes = live_panes();
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice::<Session>(&std::fs::read(e.path()).ok()?).ok())
        .filter(|s| s.bridge_session_id.is_some() && is_running(s.pid))
        .map(|mut s| {
            if let Some(id) = &s.session_id {
                let dir = project_dir(claude, id);
                let (model, working) =
                    dir.as_deref().and_then(|d| read_transcript(d, id)).unwrap_or_default();
                s.working = working;
                let model = model.as_deref();
                s.fable = is_fable(model);
                s.agents =
                    teammates(claude, dir.as_deref(), id, panes.as_ref(), model).unwrap_or_default();
                let subagents = dir.and_then(|d| subagents(&d.join(id).join("subagents"), model));
                s.agents.extend(subagents.unwrap_or_default());
                s.agents.sort_by_key(|a| a.closed);
            }
            s
        })
        .collect()
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn is_recent(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < RECENT)
}

fn is_fable(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.to_lowercase().contains("fable"))
}

/// The `projects/` child holding this session's transcript.
fn project_dir(claude: &Path, id: &str) -> Option<PathBuf> {
    std::fs::read_dir(claude.join("projects"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join(format!("{id}.jsonl")).is_file())
}

/// Model of the last assistant turn, and whether the session is mid-task, from the transcript.
/// The session record's own `status` goes stale, so it is not used.
fn read_transcript(dir: &Path, id: &str) -> Option<(Option<String>, bool)> {
    // Transcripts run to megabytes and this is polled, so read only the tail.
    const TAIL: u64 = 256 * 1024;
    // shortcut: a tool running longer than this with no transcript writes shows as idle.
    const STALE: Duration = Duration::from_secs(15 * 60);
    let mut file = std::fs::File::open(dir.join(format!("{id}.jsonl"))).ok()?;
    let meta = file.metadata().ok()?;
    let recent = meta
        .modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < STALE);
    file.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL))).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    // The first line is usually cut off and fails to parse.
    let lines: Vec<Value> = String::from_utf8_lossy(&tail)
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let model = lines
        .iter()
        .filter(|v| v["type"] == "assistant")
        .find_map(|v| v["message"]["model"].as_str().map(String::from));
    let last_turn = lines.iter().find(|v| {
        let content = &v["message"]["content"];
        v["isSidechain"] != true
            && (v["type"] == "assistant" || v["type"] == "user")
            // Local slash-command records such as <command-name>, not prompts.
            && !(v["type"] == "user" && content.as_str().is_some_and(|c| c.starts_with('<')))
    });
    let working = recent
        && last_turn.is_some_and(|v| {
            let message = &v["message"];
            if v["type"] == "assistant" {
                return matches!(message["stop_reason"].as_str(), None | Some("tool_use"));
            }
            let content = &message["content"];
            let blocks = content.as_array().into_iter().flatten();
            let mut texts = content
                .as_str()
                .into_iter()
                .chain(blocks.filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()));
            !texts.any(|t| t.starts_with("[Request interrupted"))
        });
    Some((model, working))
}

/// Teammates whose pane is alive, plus those whose pane is gone and who closed within the hour.
fn teammates(
    claude: &Path,
    dir: Option<&Path>,
    id: &str,
    panes: Option<&HashSet<String>>,
    session_model: Option<&str>,
) -> Option<Vec<Agent>> {
    let team = format!("session-{}", id.get(..8)?);
    let config = read_json(&claude.join("teams").join(&team).join("config.json"))?;
    if config["leadSessionId"] != id {
        return None;
    }
    let members: Vec<&Value> =
        config["members"].as_array()?.iter().filter(|m| m["agentType"] != "team-lead").collect();
    // Members stay in the file after their pane closes.
    let live = |m: &Value| {
        m["backendType"] != "tmux"
            || panes.is_none_or(|p| m["tmuxPaneId"].as_str().is_some_and(|id| p.contains(id)))
    };
    let recent = match dir {
        Some(d) if !members.iter().all(|m| live(m)) => recent_teammates(d, &team),
        _ => HashSet::new(),
    };
    Some(
        members
            .into_iter()
            .filter_map(|m| {
                let name = m["name"].as_str()?;
                let closed = !live(m);
                if closed && !recent.contains(name) {
                    return None;
                }
                Some(Agent {
                    name: name.to_string(),
                    working: !closed && m["isActive"] == true,
                    fable: is_fable(m["model"].as_str().or(session_model)),
                    closed,
                })
            })
            .collect(),
    )
}

/// Names of `team`'s teammates whose transcript in `dir` was written within the hour.
/// A teammate's transcript is named by its own id, so match on the names in its first lines.
fn recent_teammates(dir: &Path, team: &str) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && is_recent(p))
        .filter_map(|p| {
            let mut head = Vec::new();
            std::fs::File::open(&p).ok()?.take(64 * 1024).read_to_end(&mut head).ok()?;
            let line = String::from_utf8_lossy(&head)
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .find(|v| v["agentName"].is_string() && v["teamName"].is_string())?;
            line["agentName"].as_str().filter(|_| line["teamName"] == team).map(String::from)
        })
        .collect()
}

fn subagents(dir: &Path, session_model: Option<&str>) -> Option<Vec<Agent>> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("agent-") && n.ends_with(".meta.json"))
        })
        .collect();
    paths.sort(); // read_dir order is unspecified; keep the sidebar from shuffling between polls.
    Some(
        paths
            .iter()
            .filter_map(|p| {
                let m = read_json(p)?;
                let closed = m["finished"] == true;
                if closed && !is_recent(p) {
                    return None;
                }
                let name = m["description"].as_str().or(m["agentType"].as_str())?;
                Some(Agent {
                    name: name.to_string(),
                    working: !closed,
                    fable: is_fable(m["model"].as_str().or(session_model)),
                    closed,
                })
            })
            .collect(),
    )
}

/// Pane ids of every tmux pane, or None if tmux could not be asked.
fn live_panes() -> Option<HashSet<String>> {
    let out = Command::new("tmux")
        .args(["list-panes", "-a", "-F", "#{pane_id}"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect())
}

// A crashed session leaves its record behind, so check the process still exists.
// shortcut: shells out to `kill -0`, which is Unix only; needs another check on Windows.
fn is_running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
