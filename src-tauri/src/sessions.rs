//! Claude Code sessions on this computer that have Remote Control turned on, or that the app started. No Tauri.
//!
//! shortcut: reads Claude Code's own `~/.claude/sessions/<pid>.json` records, an
//! undocumented format; replace when Claude Code offers a supported way to list them.
//! shortcut: agents come from Claude Code's private `teams/` and `projects/` files too;
//! replace together with the session records.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub pid: u32,
    /// Present only while Remote Control is on for the session; a cloud session has none.
    pub bridge_session_id: Option<String>,
    pub name: Option<String>,
    pub cwd: String,
    pub session_id: Option<String>,
    /// `<tmux session name>:@<window>.%<pane>`, present when Claude Code runs inside tmux.
    #[serde(skip_serializing)]
    tmux: Option<String>,
    /// The tmux session name from `tmux`, which the terminal pane attaches to.
    #[serde(skip_deserializing)]
    pub tmux_session: Option<String>,
    /// The `%<pane>` id from `tmux`: Claude Code's own pane, where text for it is typed.
    #[serde(skip_deserializing)]
    pub tmux_pane: Option<String>,
    #[serde(skip_deserializing)]
    pub working: bool,
    /// Waiting on the user: an unanswered AskUserQuestion, or an idle reply ending in a question.
    #[serde(skip_deserializing)]
    pub asking: bool,
    /// While `asking`: the AskUserQuestion's first question, else the last line of the reply. Not sent to the page.
    #[serde(skip)]
    pub question: Option<String>,
    #[serde(skip_deserializing)]
    pub asked: Option<Asked>,
    #[serde(skip_deserializing)]
    fable: bool,
    /// Live agents with their own pane, then unfinished agents that run inside the session, then those closed within the hour.
    #[serde(skip_deserializing)]
    agents: Vec<Agent>,
    #[serde(skip_deserializing)]
    cold: Option<Cold>,
}

/// An unanswered AskUserQuestion: its record's `timestamp` and its questions, for the page to show and answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Asked {
    pub time: String,
    pub questions: Vec<Ask>,
    /// A dialog Claude Code draws in its terminal (see `on_screen`), not an AskUserQuestion; its `time` is empty.
    #[serde(default)]
    pub screen: bool,
}

/// One question of an AskUserQuestion call, as Claude Code's tool input holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    pub question: String,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub options: Vec<Choice>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// Set when a conversation has been idle past its prompt cache's life with a context above `COLD_TOKENS`: the next
/// message re-sends the whole context at the price of writing the cache again.
#[derive(Debug, Serialize)]
pub struct Cold {
    minutes: u64,
    tokens: u64,
}

/// How long Claude Code's prompt cache lasts.
const CACHE_LIFE: Duration = Duration::from_secs(60 * 60);
/// A context above this many tokens is costly enough to re-send that the page warns before sending.
const COLD_TOKENS: u64 = 100_000;

/// An agent a session started: one with its own tmux pane (an agent team's member), or one that runs inside the
/// session (the Agent tool's).
#[derive(Debug, Serialize)]
pub struct Agent {
    pub name: String,
    pub working: bool,
    closed: bool,
    /// Waiting on the user, as `Session::asking`; only an agent with its own pane can be, as one inside the session answers its session.
    asking: bool,
    /// While `asking` on an AskUserQuestion; see `Asked`.
    asked: Option<Asked>,
    /// The model of its last assistant turn.
    model: Option<String>,
    /// The context its last assistant turn sent, in tokens (input plus cache read and written).
    tokens: Option<u64>,
    /// For `transcript_log`: the transcript's path inside the session's `projects/` child,
    /// without `.jsonl`. None for an agent with its own pane whose transcript was not found.
    transcript: Option<String>,
    /// While working: the folder under a `worktrees` folder it last named, from `worktree_in`.
    worktree: Option<String>,
    /// The agent's own tmux pane (`%<number>`), only while tmux lists it; None for an agent that runs inside its
    /// session, a closed agent, or when tmux could not be asked.
    pane: Option<String>,
    /// For a live agent with its own pane; see `Cold`.
    cold: Option<Cold>,
    /// What its lead session last gave it to do; see `intents`.
    intent: Option<String>,
    /// Its persona, from `agentType`; None when that is missing or generic (see `persona`).
    persona: Option<String>,
}

impl Session {
    /// The folders its working, unclosed agents last named (`Agent::worktree`).
    pub fn agent_worktrees(&self) -> impl Iterator<Item = &str> {
        self.agents.iter().filter(|a| a.working && !a.closed).filter_map(|a| a.worktree.as_deref())
    }

}

/// How long a closed agent is still listed.
const RECENT: Duration = Duration::from_secs(60 * 60);

/// How long a transcript can go unwritten before its session shows as idle, or its unfinished
/// agent as closed.
// shortcut: a tool running longer than this with no transcript writes shows as idle or closed
// until the transcript is written again; upgrade if Claude Code ever records a stop or heartbeat.
const STALE: Duration = Duration::from_secs(15 * 60);

/// Each listed session's agent intents seen so far, by session id, so a label outlives the
/// transcript tail it was read from.
static INTENTS: Mutex<BTreeMap<String, HashMap<String, String>>> = Mutex::new(BTreeMap::new());

/// Running sessions with Remote Control on, and the app's cloud sessions (`claude --teleport` runs
/// without Remote Control), read from `claude` (the `~/.claude` directory).
/// A missing or unreadable directory gives none.
pub fn list(claude: &Path) -> Vec<Session> {
    let Ok(entries) = std::fs::read_dir(claude.join("sessions")) else {
        return Vec::new();
    };
    let panes = live_panes();
    let mut known = INTENTS.lock().unwrap_or_else(|e| e.into_inner());
    let sessions: Vec<Session> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice::<Session>(&std::fs::read(e.path()).ok()?).ok())
        .filter(is_project_session)
        .map(|mut s| {
            fill_session(&mut s, claude, panes.as_ref(), &mut known);
            s
        })
        .collect();
    known.retain(|id, _| sessions.iter().any(|s| s.session_id.as_ref() == Some(id)));
    sessions
}

/// Whether `s` is a running project session: Remote Control on or a Harness cloud session, and not the assistant.
fn is_project_session(s: &Session) -> bool {
    // `harness-cloud-` is the prefix `tmux::start_cloud` gives a cloud session's tmux session.
    let harness = |prefix: &str| s.tmux.as_deref().is_some_and(|t| t.starts_with(prefix));
    // The assistant is never a project's session, even with Remote Control on.
    let assistant = s.tmux.as_deref().is_some_and(|t| t.split(':').next() == Some(crate::tmux::ASSISTANT));
    (s.bridge_session_id.is_some() || harness("harness-cloud-")) && !assistant && is_running(s.pid)
}

/// Fills in `s`'s tmux names, its state from its transcript, its agents and any question on screen.
fn fill_session(s: &mut Session, claude: &Path, panes: Option<&HashSet<String>>, known: &mut BTreeMap<String, HashMap<String, String>>) {
    s.tmux_session = s.tmux.as_deref().and_then(|t| t.split(':').next()).map(String::from);
    s.tmux_pane = s.tmux.as_deref().and_then(|t| t.rsplit('.').next()).filter(|p| p.starts_with('%')).map(String::from);
    if let Some(id) = &s.session_id {
        let dir = project_dir(claude, id);
        let (model, working, asking, question, asked, cold, intents_in, _) =
            dir.as_deref().and_then(|d| read_transcript(d, id)).unwrap_or_default();
        s.cold = cold;
        s.working = working;
        s.asking = asking;
        s.question = question;
        s.asked = asked;
        s.fable = is_fable(model.as_deref());
        s.agents = pane_agents(claude, dir.as_deref(), id, s.pid, panes).unwrap_or_default();
        let in_session = dir.and_then(|d| session_agents(&d, id));
        s.agents.extend(in_session.unwrap_or_default());
        let intents = known.entry(id.clone()).or_default();
        intents.extend(intents_in);
        merge_intents(&mut s.agents, intents);
        s.agents.sort_by_key(|a| a.closed);
    }
    add_questions_on_screen(s);
}

/// The questions the session's pane and its open agents' panes show, where the transcript has none.
fn add_questions_on_screen(s: &mut Session) {
    if s.asked.is_none() {
        if let Some(q) = on_screen(s.tmux_pane.as_deref()) {
            (s.asking, s.question, s.asked) = (true, Some(q.questions[0].question.clone()), Some(q));
        }
    }
    for a in s.agents.iter_mut().filter(|a| !a.closed && a.asked.is_none()) {
        if let Some(q) = on_screen(a.pane.as_deref()) {
            (a.asking, a.asked) = (true, Some(q));
        }
    }
}

/// The assistant's Claude Code session (see `tmux::assistant`), for its conversation page.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Assistant {
    /// Its `%<pane>`, where messages are typed; the caller clears it while a prompt shows there.
    pub pane: Option<String>,
    /// For `transcript_log`; None until the first message has been written.
    transcript: Option<String>,
    working: bool,
}

impl Assistant {
    /// An assistant in `pane` that has no session yet.
    pub fn starting(pane: &str) -> Self {
        Assistant { pane: Some(pane.into()), transcript: None, working: false }
    }
}

/// The running assistant session, read from `claude` as `list` reads others; None while Claude Code is starting.
pub fn assistant(claude: &Path) -> Option<Assistant> {
    let entries = std::fs::read_dir(claude.join("sessions")).ok()?;
    let s = entries
        .flatten()
        .filter_map(|e| serde_json::from_slice::<Session>(&std::fs::read(e.path()).ok()?).ok())
        .find(|s| s.tmux.as_deref().is_some_and(|t| t.split(':').next() == Some(crate::tmux::ASSISTANT)) && is_running(s.pid))?;
    let pane = s.tmux.as_deref().and_then(|t| t.rsplit('.').next()).filter(|p| p.starts_with('%')).map(String::from);
    Some(assistant_in(claude, pane, s.session_id?))
}

/// The assistant running in `pane` (a tmux pane or an agent.rs handle) as session `id`.
pub fn assistant_in(claude: &Path, pane: Option<String>, id: String) -> Assistant {
    let dir = project_dir(claude, &id);
    let working = dir.as_deref().and_then(|d| read_transcript(d, &id)).is_some_and(|(_, working, ..)| working);
    Assistant { pane, transcript: dir.map(|_| id), working }
}

/// Whether `pane` is an agent's own tmux pane in a team under `claude` (never a team lead's).
pub fn is_agent_pane(claude: &Path, pane: &str) -> bool {
    let Ok(teams) = std::fs::read_dir(claude.join("teams")) else { return false };
    teams.flatten().filter_map(|e| read_json(&e.path().join("config.json"))).any(|c| {
        c["members"].as_array().is_some_and(|ms| ms.iter().any(|m| m["agentType"] != "team-lead" && m["tmuxPaneId"] == pane))
    })
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn is_recent(path: &Path, within: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < within)
}

fn is_fable(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.to_lowercase().contains("fable"))
}

/// The model and context tokens of the last assistant turn in `dir`'s transcript `t` (its path without `.jsonl`).
fn model_tokens(dir: &Path, t: &str) -> (Option<String>, Option<u64>) {
    read_transcript(dir, t).map_or((None, None), |(model, .., tokens)| (model, tokens))
}

/// The `projects/` child holding this session's transcript.
fn project_dir(claude: &Path, id: &str) -> Option<PathBuf> {
    std::fs::read_dir(claude.join("projects"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join(format!("{id}.jsonl")).is_file())
}

/// The JSON lines at the end of a transcript, oldest first: enough for 256 KiB of lines under 64 KiB each.
/// Transcripts run to megabytes and are polled, so only the tail is read. Lines of 64 KiB or more (a pasted
/// image is saved as base64 in its record) do not count toward the 256 KiB, so they cannot push the records
/// before them out; the window doubles until it holds enough, up to 16 MiB.
fn read_tail(path: &Path) -> Option<Vec<Value>> {
    const TAIL: usize = 256 * 1024;
    const BIG: usize = 64 * 1024;
    const MAX: u64 = 16 * 1024 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut window = TAIL as u64;
    loop {
        let start = len.saturating_sub(window);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).ok()?;
        let big: usize = tail.split(|&b| b == b'\n').map(<[u8]>::len).filter(|&n| n >= BIG).sum();
        if start == 0 || tail.len() - big >= TAIL || window >= MAX {
            // The first line is usually cut off and fails to parse.
            return Some(String::from_utf8_lossy(&tail).lines().filter_map(|l| serde_json::from_str(l).ok()).collect());
        }
        window *= 2;
    }
}

/// What a session used, from its transcript and its agents' (`usage`).
#[derive(Default, Debug, PartialEq)]
pub struct Usage {
    /// The session's newest model.
    pub model: Option<String>,
    /// Input, output, cache-read and cache-write tokens.
    pub tokens: [u64; 4],
    /// Seconds mid-turn: from each prompt to the last answer before the next.
    pub agent_secs: f64,
    /// Calls by tool and, for Bash, by program (the command's first word after any `NAME=value`; empty for other tools).
    pub tools: BTreeMap<(String, String), i64>,
}

/// What session `id` in `dir` used, with its agents' tokens and tool calls; their time falls inside its turns.
pub fn usage(dir: &Path, id: &str) -> Usage {
    let mut u = Usage::default();
    let mut seen = HashSet::new();
    // `subagents` is Claude Code's own name for the folder of a session's agents.
    let agents = std::fs::read_dir(dir.join(id).join("subagents")).into_iter().flatten().flatten().map(|e| e.path());
    let logs = std::iter::once(dir.join(format!("{id}.jsonl"))).chain(agents.filter(|p| p.extension().is_some_and(|e| e == "jsonl")));
    for (n, log) in logs.enumerate() {
        let Ok(text) = std::fs::read_to_string(&log) else { continue };
        add_usage(&mut u, text.lines().filter_map(|l| serde_json::from_str(l).ok()), n == 0, &mut seen);
    }
    u
}

fn add_usage(u: &mut Usage, lines: impl Iterator<Item = Value>, main: bool, seen: &mut HashSet<String>) {
    let (mut start, mut last) = (None::<f64>, None::<f64>);
    for v in lines {
        let at = v["timestamp"].as_str().and_then(unix_secs);
        let m = &v["message"];
        if v["type"] == "assistant" && !m["model"].as_str().is_some_and(|m| m.starts_with('<')) {
            last = at.or(last);
            // Claude Code writes each content block of one answer as its own record, each with the answer's usage.
            if m["usage"].is_object() && seen.insert(format!("{}/{}", m["id"].as_str().unwrap_or_default(), v["requestId"].as_str().unwrap_or_default())) {
                let n = |k: &str| m["usage"][k].as_u64().unwrap_or(0);
                for (t, k) in u.tokens.iter_mut().zip(["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]) {
                    *t += n(k);
                }
            }
            if main && v["isSidechain"] != true {
                u.model = m["model"].as_str().map(String::from).or(u.model.take());
            }
            for b in m["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                if !seen.insert(b["id"].as_str().unwrap_or_default().to_string()) {
                    continue;
                }
                let program = if b["name"] == "Bash" { b["input"]["command"].as_str().and_then(|c| c.split_whitespace().find(|w| !w.contains('='))).unwrap_or_default() } else { "" };
                *u.tools.entry((b["name"].as_str().unwrap_or_default().to_string(), program.to_string())).or_default() += 1;
            }
        }
        let content = &m["content"];
        let prompt = v["type"] == "user"
            && v["isMeta"] != true
            && v["isSidechain"] != true
            && (content.as_str().is_some_and(|c| !c.starts_with('<'))
                || content.as_array().is_some_and(|b| b.iter().any(|b| b["type"] == "text")));
        if main && prompt {
            u.agent_secs += start.zip(last).map_or(0.0, |(s, l)| (l - s).max(0.0));
            (start, last) = (at, None);
        }
    }
    u.agent_secs += start.zip(last).map_or(0.0, |(s, l)| (l - s).max(0.0));
}

/// The unix time of a UTC time such as `2026-12-06T12:34:56.789Z`, by Howard Hinnant's `days_from_civil`.
pub fn unix_secs(t: &str) -> Option<f64> {
    let num = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let secs: f64 = t.get(17..)?.trim_end_matches('Z').parse().ok()?;
    Some(((era * 146_097 + doe - 719_468) * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60) as f64 + secs)
}

/// The JSON lines in the first 64 KiB of a transcript, read lazily so a caller can stop early.
fn read_head(path: &Path) -> Option<impl Iterator<Item = Value>> {
    let file = std::fs::File::open(path).ok()?;
    let lines = BufReader::new(file.take(64 * 1024)).split(b'\n').map_while(Result::ok);
    Some(lines.filter_map(|l| serde_json::from_slice(&l).ok()))
}

/// The newest tool call in a transcript, as its name and argument cut to `max` characters; the queue's triager step.
pub fn last_tool(path: &Path, max: usize) -> Option<String> {
    let lines = read_tail(path)?;
    let call = lines.iter().rev().find_map(|v| {
        log_lines(v, &HashMap::new()).into_iter().rev().find_map(|e| match e.kind {
            Kind::Tool { name, arg, .. } => Some(format!("{name} {arg}").trim().to_string()),
            _ => None,
        })
    })?;
    Some(match call.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &call[..i]),
        None => call,
    })
}

/// What a queue worker or conversation is doing now, for the grey line under its name: the `description` of its
/// newest tool call that has one (Bash and Agent calls carry a short "Rebase the branch"), cut to `max` characters.
/// Never the command itself, which says less than the description.
pub fn last_intent(path: &Path, max: usize) -> Option<String> {
    intent_of(&read_tail(path)?, max)
}

fn intent_of(lines: &[Value], max: usize) -> Option<String> {
    let text = lines
        .iter()
        .rev()
        .filter(|v| v["type"] == "assistant" && v["isSidechain"] != true)
        .flat_map(|v| v["message"]["content"].as_array().into_iter().flatten().rev())
        .filter(|b| b["type"] == "tool_use")
        .find_map(|b| b["input"]["description"].as_str().map(str::trim).filter(|t| !t.is_empty()))?;
    Some(match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    })
}

/// Whether the session `id` in `dir` is mid-turn, whether its last turn asks the user something, and its unanswered
/// AskUserQuestion, and the tokens its context holds; false, false, None and None with no transcript.
pub fn turn(dir: &Path, id: &str) -> (bool, bool, Option<Asked>, Option<u64>) {
    read_transcript(dir, id).map_or((false, false, None, None), |(_, working, asking, _, asked, _, _, tokens)| (working, asking, asked, tokens))
}

/// Where Claude Code keeps the transcripts of conversations run in `folder`: a folder named by its path with each
/// character other than a letter or digit as `-`.
pub fn records_dir(claude: &Path, folder: &str) -> PathBuf {
    claude.join("projects").join(folder.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>())
}

/// One piece of an agent's log, keyed by its transcript record so a refresh keeps it stable.
#[derive(Serialize)]
pub struct Entry {
    key: String,
    /// The record's ISO 8601 time.
    time: Option<String>,
    #[serde(flatten)]
    kind: Kind,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Kind {
    /// The agent's task: the first message it was given, shown even when outside the tail.
    Task { from: Option<String>, text: String },
    /// A prompt (no `from`) or a message from another agent.
    Message { from: Option<String>, text: String },
    /// The agent's own text, in markdown.
    Text { text: String },
    /// `diff`: an Edit's or Write's change, as hunks of lines starting `+`, `-` or a space.
    Tool {
        name: String,
        arg: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        diff: Option<Value>,
        /// What the call returned, cut short, on the log's last call only; shown only for a research agent.
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
    },
    /// An AskUserQuestion that has been answered; an unanswered one is shown by the page's question card instead.
    Answered { questions: Vec<Answered> },
    /// Records left out between the task and the tail.
    Gap,
}

/// One question of an answered AskUserQuestion and the answer chosen.
#[derive(Serialize)]
struct Answered {
    header: String,
    question: String,
    answer: String,
}

/// What an agent was asked, what it said and the tools it called, from the transcript at
/// `<session's projects/ child>/<transcript>.jsonl`: its task, then the end of the transcript.
/// `running`: the shell command the agent's tmux pane shows running, added as its last call until the transcript has it.
/// Log entries for messages Claude Code sent that Harness has no reading for, each shown as its raw JSON.
pub fn raw_entries(values: &[Value]) -> Vec<Entry> {
    values
        .iter()
        .enumerate()
        .map(|(i, v)| Entry { key: format!("raw-{i}"), time: None, kind: Kind::Text { text: format!("```json\n{}\n```", serde_json::to_string_pretty(v).unwrap_or_default()) } })
        .collect()
}

pub fn transcript_log(claude: &Path, session_id: &str, transcript: &str, running: Option<&str>) -> Result<Vec<Entry>, String> {
    // Both come from the front end; keep them to plain names so the path stays inside projects/.
    if !safe_name(session_id) || !transcript.split('/').all(safe_name) {
        return Err("Not a transcript name.".into());
    }
    let Some(dir) = project_dir(claude, session_id) else {
        // A queue worker's conversation, started with `--session-id`, has no file until Claude Code writes its first message.
        return if transcript == session_id { Ok(Vec::new()) } else { Err("The session's transcripts were not found.".into()) };
    };
    let path = dir.join(format!("{transcript}.jsonl"));
    let lines = read_tail(&path).ok_or("The transcript could not be read.")?;
    // The file of an agent inside a session is all sidechain; in one with its own pane, sidechain lines are someone else's.
    let sidechain = transcript.contains('/');
    let ours = |v: &Value| v["isSidechain"] == sidechain;
    let mut out = restore_lost_task(&path, &lines, &ours);
    // Tool result records by call id.
    let results: HashMap<&str, &Value> =
        lines.iter().filter_map(|v| Some((v["message"]["content"][0]["tool_use_id"].as_str()?, v))).collect();
    for v in lines.iter().filter(|v| ours(v)) {
        out.extend(log_lines(v, &results));
    }
    if let Some(command) = running.filter(|_| !sidechain) {
        push_running_command(&mut out, command);
    }
    keep_last_result(&mut out);
    Ok(out)
}

/// The agent's task, read from the head of the transcript at `path`, and a gap entry, when the tail `lines` no longer holds it.
fn restore_lost_task(path: &Path, lines: &[Value], ours: &dyn Fn(&Value) -> bool) -> Vec<Entry> {
    let mut out = Vec::new();
    // shortcut: assumes the task is within the first 64 KiB, as it is (at about 11 KiB) today.
    let none = HashMap::new();
    let task = read_head(path).and_then(|mut h| h.find(|v| v["type"] == "user" && ours(v) && !log_lines(v, &none).is_empty()));
    if let Some(task) = task.filter(|t| !lines.iter().any(|v| v["uuid"] == t["uuid"])) {
        out.extend(log_lines(&task, &none).into_iter().map(|mut e| {
            if let Kind::Message { from, text } = e.kind {
                e.kind = Kind::Task { from, text };
            }
            e
        }));
        out.push(Entry { key: "gap".into(), time: None, kind: Kind::Gap });
    }
    out
}

/// Adds the Bash `command` the pane shows running as the last call, until the transcript has it.
fn push_running_command(out: &mut Vec<Entry>, command: &str) {
    // Claude Code writes a call to the transcript up to seconds after it starts, so a short one would show only once done.
    let last_call = out.iter().rev().find_map(|e| match &e.kind {
        Kind::Tool { name, arg, result, .. } => Some((name == "Bash", arg.as_str(), result.is_none())),
        _ => None,
    });
    let shown = command.trim_end_matches('…');
    // Not when the transcript has a call still running, or the pane still shows the one just finished.
    if !last_call.is_some_and(|(bash, arg, open)| open || bash && arg.starts_with(shown)) {
        let kind = Kind::Tool { name: "Bash".into(), arg: command.into(), diff: None, result: None };
        out.push(Entry { key: format!("running:{command}"), time: None, kind });
    }
}

/// Clears every tool result but the last.
fn keep_last_result(out: &mut [Entry]) {
    // The log is polled every second, often over a phone's connection, and only the last response is shown.
    let mut tools = out.iter_mut().rev().filter_map(|e| match &mut e.kind {
        Kind::Tool { result, .. } => Some(result),
        _ => None,
    });
    tools.next();
    tools.for_each(|r| *r = None);
}

fn safe_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// An artifact a session published on claude.ai.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    title: String,
    url: String,
    /// The publish result's ISO 8601 time.
    published_at: Option<String>,
    /// The artifact's slug, or its address when the result has none: republishes share it.
    #[serde(skip)]
    key: String,
}

/// How far one transcript has been read for artifacts, and every publish found so far.
#[derive(Default)]
pub struct ArtifactScan {
    offset: u64,
    /// Publish calls whose result was not yet read: call id to tool name.
    pending: HashMap<String, String>,
    found: Vec<Artifact>,
}

/// Scans by transcript path, so a poll reads only what was written since the last one.
pub type ArtifactScans = Mutex<HashMap<PathBuf, ArtifactScan>>;

/// Claude Code's artifact tools that publish; the built-in `Artifact` tool publishes when called with no `action`.
const PUBLISH_TOOLS: [&str; 4] = [
    "mcp__claude-artifacts__publish_files",
    "mcp__claude-artifacts__publish_version",
    "mcp__claude-artifacts__edit_version",
    "mcp__claude-artifacts__create_from_type",
];

/// The artifacts session `session_id` and the agents inside it published, newest first, one per artifact
/// with its latest title. Addresses come only from publish results, never from text that mentions one.
// shortcut: transcripts of agents with their own pane are left out, as finding them needs the team config and goes
// stale an hour after they close; add them if those agents publish.
pub fn session_artifacts(claude: &Path, scans: &ArtifactScans, session_id: &str) -> Result<Vec<Artifact>, String> {
    if !safe_name(session_id) {
        return Err("Not a session id.".into());
    }
    let Some(dir) = project_dir(claude, session_id) else {
        return Ok(Vec::new());
    };
    let mut paths = vec![dir.join(format!("{session_id}.jsonl"))];
    // `subagents` is Claude Code's own name for the folder of a session's agents.
    if let Ok(entries) = std::fs::read_dir(dir.join(session_id).join("subagents")) {
        paths.extend(entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")));
    }
    let mut scans = scans.lock().map_err(|e| e.to_string())?;
    let mut all: Vec<Artifact> = Vec::new();
    for path in paths {
        let scan = scans.entry(path.clone()).or_default();
        scan_artifacts(&path, scan);
        all.extend(scan.found.iter().cloned());
    }
    all.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    let mut out: Vec<Artifact> = Vec::new();
    for a in all {
        if !out.iter().any(|o| o.key == a.key) {
            out.push(a);
        }
    }
    Ok(out)
}

/// Reads the transcript at `path` on from `scan.offset`, adding the publishes it finds to `scan`.
/// Starts over if the file is shorter than the offset.
fn scan_artifacts(path: &Path, scan: &mut ArtifactScan) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    if file.metadata().map_or(0, |m| m.len()) < scan.offset {
        *scan = ArtifactScan::default();
    }
    if file.seek(SeekFrom::Start(scan.offset)).is_err() {
        return;
    }
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        // A last line without its newline is still being written: leave it for the next poll.
        if !matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) || !line.ends_with(b"\n") {
            break;
        }
        scan.offset += line.len() as u64;
        let has_pending = !scan.pending.is_empty();
        let Some(record) = std::str::from_utf8(&line).ok().and_then(|text| parse_artifact_record(text, has_pending)) else {
            continue;
        };
        for block in record["message"]["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_use" {
                note_publish_call(block, &mut scan.pending);
            } else if let Some(name) = block["tool_use_id"].as_str().and_then(|id| scan.pending.remove(id)) {
                scan.found.extend(read_published_artifact(&record, block, &name));
            }
        }
    }
}

/// The transcript line `text` parsed, when it can hold a publish call or, with `has_pending`, a publish result.
fn parse_artifact_record(text: &str, has_pending: bool) -> Option<Value> {
    // Transcripts run to tens of megabytes, so only lines that can matter are parsed.
    let call = text.contains("\"name\":\"mcp__claude-artifacts__") || text.contains("\"name\":\"Artifact\"");
    let result = has_pending && text.contains("claude.ai/artifact/");
    if !call && !result {
        return None;
    }
    serde_json::from_str(text).ok()
}

/// Adds the `tool_use` `block` to `pending` when it is a publish call.
fn note_publish_call(block: &Value, pending: &mut HashMap<String, String>) {
    let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) else {
        return;
    };
    if PUBLISH_TOOLS.contains(&name) || (name == "Artifact" && block["input"]["action"].is_null()) {
        pending.insert(id.to_string(), name.to_string());
    }
}

/// The artifact that the result `block` of transcript `record`, for a call to tool `name`, published.
fn read_published_artifact(record: &Value, block: &Value, name: &str) -> Option<Artifact> {
    if block["is_error"] == true {
        return None;
    }
    // The built-in tool's result is an object on the record; an MCP tool's is JSON in its first text block.
    let result = if name == "Artifact" {
        record["toolUseResult"].clone()
    } else {
        let text = block["content"][0]["text"].as_str().or(block["content"].as_str()).unwrap_or_default();
        serde_json::from_str(text).unwrap_or_default()
    };
    // The address is handed to open_url, so only claude.ai's own are kept.
    let url = result["url"].as_str().filter(|u| u.starts_with("https://claude.ai/"))?;
    Some(Artifact {
        title: result["title"].as_str().unwrap_or(url).to_string(),
        url: url.to_string(),
        published_at: record["timestamp"].as_str().map(String::from),
        key: result["slug"].as_str().or(result["artifact_id"].as_str()).unwrap_or(url).to_string(),
    })
}

/// A transcript record as log entries: messages to the agent (sent or queued), its own text and its tool calls.
/// Tool results, system reminders and other records give none.
/// shortcut: relies on Claude Code's private transcript records and tool argument names.
fn log_lines(v: &Value, results: &HashMap<&str, &Value>) -> Vec<Entry> {
    let uuid = v["uuid"].as_str().unwrap_or_default();
    let time = v["timestamp"].as_str().map(String::from);
    let entry = |key: String, kind: Kind| Entry { key, time: time.clone(), kind };
    // A message typed while the agent is working is saved only as a queued_command attachment, never as a user record.
    let queued = v["type"] == "attachment" && v["attachment"]["type"] == "queued_command";
    let content = if queued { &v["attachment"]["prompt"] } else { &v["message"]["content"] };
    let blocks = content.as_array().into_iter().flatten();
    if v["type"] == "user" || queued {
        let texts = content.as_str().into_iter().chain(
            blocks.filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()),
        );
        return texts.filter_map(message).enumerate().map(|(i, k)| entry(format!("{uuid}:{i}"), k)).collect();
    }
    if v["type"] != "assistant" {
        return Vec::new();
    }
    blocks
        .enumerate()
        .filter_map(|(i, b)| {
            let mut key = format!("{uuid}:{i}");
            let kind = match b["type"].as_str()? {
                "text" => Kind::Text { text: b["text"].as_str()?.trim().to_string() },
                "tool_use" if b["name"] == "AskUserQuestion" => {
                    let record = results.get(b["id"].as_str().unwrap_or_default())?;
                    // Claude Code keeps the answers by question text; a declined or failed call has none, so show what the model was told.
                    let answers = &record["toolUseResult"]["answers"];
                    let told = tool_output(&record["message"]["content"][0]["content"]);
                    let str = |q: &Value, k: &str| q[k].as_str().unwrap_or_default().to_string();
                    let questions = b["input"]["questions"].as_array().into_iter().flatten().map(|q| Answered {
                        header: str(q, "header"),
                        question: str(q, "question"),
                        answer: answers[q["question"].as_str().unwrap_or_default()].as_str().map_or_else(|| told.clone(), String::from),
                    });
                    Kind::Answered { questions: questions.collect() }
                }
                "tool_use" => {
                    let input = &b["input"];
                    let arg = ["file_path", "command", "pattern", "to", "description", "prompt", "query", "url", "path", "skill"]
                        .iter()
                        .find_map(|k| input[k].as_str())
                        .and_then(|a| a.lines().find(|l| !l.trim().is_empty()))
                        .unwrap_or_default()
                        .trim();
                    // A file inside the agent's folder by its path from there.
                    let cwd = v["cwd"].as_str().unwrap_or_default();
                    let arg = arg.strip_prefix(cwd).and_then(|a| a.strip_prefix('/')).filter(|_| !cwd.is_empty()).unwrap_or(arg);
                    let arg = match arg.char_indices().nth(200) {
                        Some((i, _)) => format!("{}…", &arg[..i]),
                        None => arg.to_string(),
                    };
                    let record = results.get(b["id"].as_str().unwrap_or_default()).copied();
                    // Claude Code's record of what the call did, beside the result the model was given.
                    let result = record.map(|r| &r["toolUseResult"]);
                    let diff = diff(b, result);
                    // Entries are drawn once per key, so the result's patch replacing the fallback needs a new one.
                    if diff.is_some() && result.is_some() {
                        key.push_str(":done");
                    }
                    let result = record.map(|r| tool_output(&r["message"]["content"][0]["content"]));
                    Kind::Tool { name: b["name"].as_str()?.to_string(), arg, diff, result }
                }
                _ => return None,
            };
            Some(entry(key, kind))
        })
        .collect()
}

/// A tool result's text (a string, or text blocks), cut to its first 12 lines and 2,000 characters.
fn tool_output(content: &Value) -> String {
    let text = match content.as_str() {
        Some(s) => s.to_string(),
        None => content.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
    };
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let mut out = lines[..lines.len().min(12)].join("\n");
    let mut cut = lines.len() > 12;
    if let Some((i, _)) = out.char_indices().nth(2000) {
        out.truncate(i);
        cut = true;
    }
    if cut {
        out.push('…');
    }
    out
}

/// The change an Edit or Write call makes: Claude Code's patch from the call's result, which has
/// line numbers and context, else (before the result lands, or on an error) the call's own
/// arguments, the old text as removed lines and the new as added.
fn diff(call: &Value, result: Option<&Value>) -> Option<Value> {
    let input = &call["input"];
    let lines = |k: &str, sign: char| -> Vec<String> {
        input[k].as_str().unwrap_or_default().lines().map(|l| format!("{sign}{l}")).collect()
    };
    let name = call["name"].as_str()?;
    if !matches!(name, "Edit" | "Write") {
        return None;
    }
    // A Write that creates a file has an empty patch.
    if let Some(patch) = result.map(|r| &r["structuredPatch"]).filter(|p| p.as_array().is_some_and(|a| !a.is_empty())) {
        return Some(patch.clone());
    }
    Some(if name == "Edit" {
        serde_json::json!([{ "lines": ([lines("old_string", '-'), lines("new_string", '+')].concat()) }])
    } else {
        let added = lines("content", '+');
        serde_json::json!([{ "oldStart": 0, "oldLines": 0, "newStart": 1, "newLines": added.len(), "lines": added }])
    })
}

/// A prompt or a message from another agent, with who it is from; None for system reminders,
/// slash-command records, other text in angle brackets and team protocol messages in JSON.
fn message(text: &str) -> Option<Kind> {
    // `teammate-message` and `teammate_id` are Claude Code's own names in the transcript.
    let Some(rest) = text.strip_prefix("<teammate-message teammate_id=\"") else {
        return (!text.starts_with('<')).then(|| Kind::Message { from: None, text: unwrap_pastes(text).trim().to_string() });
    };
    let (from, rest) = rest.split_once('"')?;
    let body = rest.split_once('>')?.1;
    let body = body.split("</teammate-message>").next()?.trim();
    (!body.starts_with('{')).then(|| Kind::Message { from: Some(from.to_string()), text: body.to_string() })
}

/// `text` without the `<pasted_content id="X">` … `</pasted_content id="X">` wrapper Claude Code puts
/// around pasted input, which is how Harness sends messages. Other angle-bracket text is kept.
/// shortcut: an empty paste (`>\n</…`) is left wrapped; Harness never sends an empty message.
fn unwrap_pastes(text: &str) -> String {
    const OPEN: &str = "<pasted_content id=\"";
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        let block = rest[i + OPEN.len()..].split_once("\">").and_then(|(id, body)| {
            if id.is_empty() || id.contains(['"', '<', '>', '\n']) {
                return None;
            }
            // Claude Code puts the pasted text on lines of its own; tags quoted inline in a message are text.
            let body = body.strip_prefix('\n')?;
            let close = format!("\n</pasted_content id=\"{id}\">");
            let end = body.find(&close)?;
            Some((&body[..end], &body[end + close.len()..]))
        });
        match block {
            Some((inner, after)) => {
                out.push_str(&rest[..i]);
                out.push_str(inner);
                rest = after;
            }
            // Not a whole block: keep the `<` and look on from after it.
            None => {
                out.push_str(&rest[..=i]);
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Model of the last assistant turn, whether the session is mid-task, whether it is asking, the question's text
/// (see `Session::question`), its unanswered AskUserQuestion (`Asked`), whether it is `Cold`, its agents' `intents` and the tokens its context holds, from the transcript. The session record's own
/// `status` goes stale, so it is not used.
#[allow(clippy::type_complexity)]
fn read_transcript(
    dir: &Path,
    id: &str,
) -> Option<(Option<String>, bool, bool, Option<String>, Option<Asked>, Option<Cold>, HashMap<String, String>, Option<u64>)> {
    let path = dir.join(format!("{id}.jsonl"));
    let recent = is_recent(&path, STALE);
    let idle = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    let mut lines = read_tail(&path)?;
    lines.reverse();
    let model = lines
        .iter()
        .filter(|v| v["type"] == "assistant")
        // Claude Code writes notices such as a usage-limit message as model "<synthetic>".
        .find_map(|v| v["message"]["model"].as_str().filter(|m| !m.starts_with('<')).map(String::from));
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
    // Each content block is its own record, and an answered or declined question writes a user
    // tool_result record, so a last turn holding the AskUserQuestion means it is unanswered.
    let asking = last_turn.is_some_and(|v| {
        let mut blocks = v["message"]["content"].as_array().into_iter().flatten();
        let ends_in_question = |t: &str| {
            t.trim_end_matches(|c: char| c.is_whitespace() || "*_)\"'”’".contains(c)).ends_with('?')
        };
        let last_text = blocks.clone().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).last();
        v["type"] == "assistant"
            && (blocks.any(|b| b["type"] == "tool_use" && b["name"] == "AskUserQuestion")
                || !working && last_text.is_some_and(ends_in_question))
    });
    let question = last_turn.filter(|_| asking).and_then(|v| {
        let blocks = v["message"]["content"].as_array().into_iter().flatten();
        let asked = blocks.clone().find(|b| b["type"] == "tool_use" && b["name"] == "AskUserQuestion");
        asked
            .and_then(|b| b["input"]["questions"][0]["question"].as_str())
            .or_else(|| {
                let text = blocks.filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).last()?;
                text.lines().rev().find(|l| !l.trim().is_empty())
            })
            .map(String::from)
    });
    let asked = last_turn.filter(|_| asking).and_then(asked_in);
    // What the next message re-sends: the newest request's whole context, or the summary of a newer compaction.
    // The transcript of an agent inside a session is all sidechain records; skip them only in a session's.
    let main = lines.iter().any(|v| v["type"] == "assistant" && v["isSidechain"] != true);
    let context = lines.iter().filter(|v| !main || v["isSidechain"] != true).find_map(|v| {
        if v["subtype"] == "compact_boundary" {
            return Some(v["compactMetadata"]["postTokens"].as_u64().unwrap_or(0));
        }
        let usage = &v["message"]["usage"];
        let synthetic = v["message"]["model"].as_str().is_some_and(|m| m.starts_with('<'));
        (v["type"] == "assistant" && !synthetic && usage.is_object()).then(|| {
            ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"].iter().filter_map(|k| usage[k].as_u64()).sum::<u64>()
        })
    });
    let cold = idle
        .filter(|age| *age >= CACHE_LIFE)
        .zip(context.filter(|t| *t > COLD_TOKENS))
        .map(|(age, tokens)| Cold { minutes: age.as_secs() / 60, tokens });
    Some((model, working, asking, question, asked, cold, intents(&lines), context))
}

/// A dialog Claude Code draws in `pane` and never writes to the transcript, such as a choice of model, as an `Asked`
/// with one question for the page to show and answer.
// shortcut: reads the pane's screen on every poll for each session and live agent with its own pane and no AskUserQuestion; read
// only idle ones if the tmux calls ever show up in the poll's time.
pub fn on_screen(pane: Option<&str>) -> Option<Asked> {
    let (text, choices, _) = crate::tmux::screen_dialog(pane?).ok()??;
    let options = choices.into_iter().map(|label| Choice { label, description: String::new() }).collect();
    let ask = Ask { question: text, header: "Claude Code".into(), options, multi_select: false };
    Some(Asked { time: String::new(), questions: vec![ask], screen: true })
}

/// The AskUserQuestion in assistant record `v`, with the record's time; None when it holds none or its input is not the expected form.
fn asked_in(v: &Value) -> Option<Asked> {
    let blocks = v["message"]["content"].as_array()?;
    let call = blocks.iter().find(|b| b["type"] == "tool_use" && b["name"] == "AskUserQuestion")?;
    let questions: Vec<Ask> = serde_json::from_value(call["input"]["questions"].clone()).ok()?;
    Some(Asked { time: v["timestamp"].as_str()?.to_string(), questions, screen: false }).filter(|a| !a.questions.is_empty())
}

/// What the session last gave each agent to do, by its name: the `summary` of the newest
/// `SendMessage` to it with a written message, or else the `description` of the `Agent` call that
/// started it. `lines` are newest first.
// shortcut: only the transcript's tail is read and `INTENTS` lives in memory, so after Harness restarts
// a label older than the tail is not shown until new work is handed over; scan the whole file if that matters.
fn intents(lines: &[Value]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let calls = lines
        .iter()
        .filter(|v| v["type"] == "assistant" && v["isSidechain"] != true)
        .flat_map(|v| v["message"]["content"].as_array().into_iter().flatten())
        .filter(|b| b["type"] == "tool_use");
    for b in calls {
        let input = &b["input"];
        // A protocol message such as a shutdown request has an object `message`, and gives no work.
        let (name, text) = match b["name"].as_str() {
            Some("SendMessage") if input["message"].is_string() => (&input["to"], &input["summary"]),
            Some("Agent") => (&input["name"], &input["description"]),
            _ => continue,
        };
        let (Some(name), Some(text)) = (name.as_str(), text.as_str().map(str::trim).filter(|t| !t.is_empty())) else {
            continue;
        };
        // Shown on one line.
        let text = if text.chars().count() > 80 { format!("{}…", text.chars().take(79).collect::<String>()) } else { text.to_string() };
        out.entry(name.to_string()).or_insert(text);
    }
    out
}

/// Sets each agent's intent from `intents`, by its name, or for an agent started without a name by
/// its agent id, which SendMessage then uses. An agent inside a session starts with its meta's
/// description, kept when the transcript tail no longer has its start.
fn merge_intents(agents: &mut [Agent], intents: &HashMap<String, String>) {
    for a in agents {
        let id = a.transcript.as_deref().and_then(|t| t.rsplit_once("/agent-")).map(|(_, id)| id);
        a.intent = intents.get(&a.name).or_else(|| intents.get(id?)).cloned().or(a.intent.take());
    }
}

/// The team folder name and `config.json` of the session `id` (process `pid`) as lead.
pub fn team(claude: &Path, id: &str, pid: u32) -> Option<(String, Value)> {
    let teams = claude.join("teams");
    let by_id = format!("session-{}", id.get(..8)?);
    read_json(&teams.join(&by_id).join("config.json"))
        .filter(|c| c["leadSessionId"] == id)
        .map(|c| (by_id, c))
        // `/clear` gives the session a new id but keeps its team, so fall back to the lead's pid.
        .or_else(|| {
            std::fs::read_dir(&teams)
                .ok()?
                .flatten()
                .filter_map(|e| {
                    let c = read_json(&e.path().join("config.json"))?;
                    Some((e.file_name().to_string_lossy().into_owned(), c))
                })
                .filter(|(_, c)| c["leadProcess"]["pid"] == pid)
                .max_by_key(|(_, c)| c["createdAt"].as_u64().unwrap_or(0))
        })
}

/// A member's or agent's persona: its `agentType`, unless that is missing or one Claude Code gives every agent.
fn persona(m: &Value) -> Option<String> {
    m["agentType"].as_str().filter(|t| !["", "general-purpose", "team-lead"].contains(t)).map(String::from)
}

/// Agents with their own pane whose pane is alive, plus those whose pane is gone and who closed within the hour.
fn pane_agents(
    claude: &Path,
    dir: Option<&Path>,
    id: &str,
    pid: u32,
    panes: Option<&HashSet<String>>,
) -> Option<Vec<Agent>> {
    let (dir_name, config) = team(claude, id, pid)?;
    let team = config["name"].as_str().map_or(dir_name, String::from);
    let members: Vec<&Value> =
        config["members"].as_array()?.iter().filter(|m| m["agentType"] != "team-lead").collect();
    // A tmux member can stay in the file after its pane closes; one that approved a shutdown
    // request is removed, and is found from its transcript below.
    let live = |m: &Value| {
        m["backendType"] != "tmux"
            || panes.is_none_or(|p| m["tmuxPaneId"].as_str().is_some_and(|id| p.contains(id)))
    };
    // A live agent's transcript has been written since it joined, however long it has idled;
    // a closed one is listed only if written within the hour. A missing joinedAt scans everything.
    let joined = members.iter().filter(|m| live(m)).map(|m| m["joinedAt"].as_u64().unwrap_or(0)).min();
    let since = joined
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
        .into_iter()
        .chain(SystemTime::now().checked_sub(RECENT))
        .min();
    let transcripts = match (dir, since) {
        (Some(d), Some(since)) => pane_agent_transcripts(d, &team, since),
        _ => HashMap::new(),
    };
    // Agents gone from the config, listed while their transcript is under an hour old.
    let mut gone: Vec<&String> = transcripts
        .keys()
        .filter(|n| !members.iter().any(|m| m["name"] == n.as_str()))
        .filter(|n| dir.is_some_and(|d| is_recent(&d.join(format!("{}.jsonl", transcripts[*n])), RECENT)))
        .collect();
    gone.sort(); // HashMap order changes between polls.
    let gone: Vec<Agent> = gone
        .into_iter()
        .map(|n| {
            let (model, tokens) = dir.map_or((None, None), |d| model_tokens(d, &transcripts[n]));
            Agent {
                name: n.clone(),
                working: false,
                closed: true,
                asking: false,
                asked: None,
                model,
                tokens,
                transcript: Some(transcripts[n].clone()),
                worktree: None,
                pane: None,
                cold: None,
                intent: None,
                persona: None,
            }
        })
        .collect();
    Some(
        members
            .into_iter()
            .filter_map(|m| {
                let name = m["name"].as_str()?;
                let closed = !live(m);
                let transcript = transcripts.get(name).cloned();
                if closed && transcript.is_none() {
                    return None;
                }
                let working = !closed && m["isActive"] == true;
                let worktree = transcript.as_ref().filter(|_| working).and_then(|t| {
                    dir.and_then(|d| worktree_in(&d.join(format!("{t}.jsonl"))))
                });
                let pane = m["tmuxPaneId"]
                    .as_str()
                    .filter(|id| m["backendType"] == "tmux" && panes.is_some_and(|p| p.contains(*id)))
                    .map(String::from);
                let read = transcript.as_deref().zip(dir).and_then(|(t, d)| read_transcript(d, t));
                let (model, asking, asked, cold, tokens) = read.map_or((None, false, None, None, None), |(model, _, asking, _, asked, cold, _, tokens)| {
                    (model, asking, asked, cold, tokens)
                });
                let (asking, asked, cold) = (asking && !closed, asked.filter(|_| !closed), cold.filter(|_| !closed));
                Some(Agent { name: name.to_string(), working, closed, asking, asked, model, tokens, transcript, worktree, pane, cold, intent: None, persona: persona(m) })
            })
            .chain(gone)
            .collect(),
    )
}

/// Names of `team`'s agents whose transcript in `dir` was written at or after `since`, each with
/// its most recently written transcript's file stem. An agent's transcript is named by its own id,
/// so match on the names in its first lines.
fn pane_agent_transcripts(dir: &Path, team: &str, since: SystemTime) -> HashMap<String, String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashMap::new();
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((std::fs::metadata(&p).and_then(|m| m.modified()).ok()?, p)))
        .filter(|(t, _)| *t >= since)
        .collect();
    paths.sort(); // Oldest first, so a reused name keeps its newest transcript.
    paths
        .into_iter()
        .filter_map(|(_, p)| {
            // In such an agent's transcript the names are on the second line, so stop reading there.
            let line = read_head(&p)?.find(|v| v["agentName"].is_string() && v["teamName"].is_string())?;
            let name = line["agentName"].as_str().filter(|_| line["teamName"] == team)?;
            Some((name.to_string(), p.file_stem()?.to_str()?.to_string()))
        })
        .collect()
}

/// Agents that run inside session `id`, whose project directory is `dir`.
fn session_agents(dir: &Path, id: &str) -> Option<Vec<Agent>> {
    // `subagents` is Claude Code's own name for the folder of a session's agents.
    let mut paths: Vec<_> = std::fs::read_dir(dir.join(id).join("subagents"))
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
                let stem = p.file_name()?.to_str()?.strip_suffix(".meta.json")?;
                // A stopped agent never gets `finished`; its transcript goes quiet instead.
                let log = p.with_file_name(format!("{stem}.jsonl"));
                let last = if log.exists() { &log } else { p };
                // A finished agent resumed with SendMessage writes its transcript again, not its meta file.
                let resumed = modified(&log).zip(modified(p)).is_some_and(|(l, m)| l > m + RESUMED);
                let finished = m["finished"] == true && !resumed;
                let closed = finished || !is_recent(last, STALE) || was_interrupted(&log);
                if closed && !is_recent(p, RECENT) && !is_recent(&log, RECENT) {
                    return None;
                }
                // Named like the Agent call's `name`, which SendMessage and the intents map use. An agent started
                // without one (a background Agent call) gets its type and short id: unique, as the page picks agents by name.
                let named = m["name"].as_str().filter(|n| !n.is_empty()).map(String::from);
                let name = named.unwrap_or_else(|| format!("{} {}", m["agentType"].as_str().unwrap_or("agent"), stem.trim_start_matches("agent-").chars().take(7).collect::<String>()));
                let intent = m["description"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(String::from);
                // `subagents` is Claude Code's own name for the folder of a session's agents.
                let transcript = format!("{id}/subagents/{stem}");
                let (model, tokens) = model_tokens(dir, &transcript);
                Some(Agent {
                    name,
                    working: !closed,
                    closed,
                    asking: false,
                    asked: None,
                    model,
                    tokens,
                    transcript: Some(transcript),
                    worktree: if closed { None } else { worktree_in(&log) },
                    pane: None,
                    cold: None,
                    intent,
                    persona: persona(&m),
                })
            })
            .collect(),
    )
}

/// The last absolute path through a `worktrees` folder that the agent itself named in the tail of
/// its transcript: a record's `cwd`, or its own tool calls and text. Its process folder usually stays
/// at the lead's, as it runs `cd <working tree> && …`, so `cwd` alone misses it. Tool output and
/// messages to it are skipped, so a `git worktree list` or a lead naming another tree does not count.
// shortcut: only finds working trees under a folder named `worktrees` (Harness's own and Claude Code's
// `.claude/worktrees`); match the repository's `git worktree list` paths if agents use other places.
fn worktree_in(log: &Path) -> Option<String> {
    let lines = read_tail(log)?;
    let mut texts = Vec::new();
    for v in &lines {
        texts.extend(v["cwd"].as_str());
        if v["type"] == "assistant" {
            strings(&v["message"]["content"], &mut texts);
        }
    }
    texts.iter().rev().find_map(|t| worktree_paths(t).next())
}

/// Every string inside `v`.
pub fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// The absolute paths in `t` that go through a folder named `worktrees`, last first; `~/…` comes out under the home folder.
pub fn worktree_paths(t: &str) -> impl Iterator<Item = String> + '_ {
    let path_char = |c: char| c.is_alphanumeric() || "/._-~".contains(c);
    t.rmatch_indices("/worktrees/").filter_map(move |(i, _)| {
        let start = t[..i].char_indices().rev().find(|&(_, c)| !path_char(c)).map_or(0, |(s, c)| s + c.len_utf8());
        let end = t[i..].find(|c| !path_char(c)).map_or(t.len(), |e| i + e);
        let path = t[start..end].trim_end_matches(['/', '.']);
        let path = match path.strip_prefix("~/") {
            Some(rest) => format!("{}/{rest}", std::env::var("HOME").ok()?),
            None => path.to_string(),
        };
        (path.starts_with('/') && !path.ends_with("/worktrees")).then_some(path)
    })
}

/// How much later than its meta file a finished agent's transcript must be written to count as resumed; Claude
/// Code writes both within the same second when the agent finishes.
const RESUMED: Duration = Duration::from_secs(5);

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether the transcript's last record is Claude Code's marker for a stopped agent.
fn was_interrupted(log: &Path) -> bool {
    read_tail(log).and_then(|l| l.last().cloned()).is_some_and(|v| {
        v["type"] == "user"
            // Also "[Request interrupted by user for tool use]".
            && v["message"]["content"][0]["text"].as_str().is_some_and(|t| t.starts_with("[Request interrupted by user"))
    })
}

/// Pane ids of every tmux pane (none when no tmux server runs, as when every agent runs without a terminal),
/// or None if tmux could not be asked.
pub fn live_panes() -> Option<HashSet<String>> {
    let out = Command::new("tmux").args(["list-panes", "-a", "-F", "#{pane_id}"]).output().ok()?;
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && (err.contains("no server running") || err.contains("error connecting to")) {
        return Some(HashSet::new());
    }
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect())
}

// A crashed session leaves its record behind, so check the process still exists.
// Shells out to `kill -0`, which is Unix only.
fn is_running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_record_does_not_push_earlier_records_out_of_the_tail() {
        let dir = std::env::temp_dir().join(format!("harness-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = |n: usize| serde_json::json!({"type": "user", "n": n}).to_string();
        let image = serde_json::json!({"type": "user", "n": 3, "data": "A".repeat(1024 * 1024)}).to_string();
        let text = [small(0), small(1), small(2), image, small(4)].join("\n") + "\n";
        let path = dir.join("t.jsonl");
        std::fs::write(&path, text).unwrap();
        let got = read_tail(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got.iter().map(|v| v["n"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn an_agent_transcript_gives_its_model_and_tokens() {
        let dir = std::env::temp_dir().join(format!("harness-tokens-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({
            "type": "assistant",
            "isSidechain": true,
            "message": {"model": "claude-opus-5-5", "usage": {"input_tokens": 2, "cache_read_input_tokens": 90000, "cache_creation_input_tokens": 600, "output_tokens": 50}, "content": []}
        });
        std::fs::write(dir.join("a.jsonl"), format!("{record}\n")).unwrap();
        let got = model_tokens(&dir, "a");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, (Some("claude-opus-5-5".into()), Some(90602)));
    }

    #[test]
    fn an_unanswered_question_is_read_whole() {
        let dir = std::env::temp_dir().join(format!("harness-asked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-01-02T00:00:00.000Z",
            "message": {"model": "claude-opus", "stop_reason": "tool_use", "content": [{"type": "tool_use", "name": "AskUserQuestion", "input": {"questions": [
                {"question": "Pick a colour?", "header": "Colour", "multiSelect": false, "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}]},
                {"question": "Pick fruits?", "header": "Fruit", "multiSelect": true, "options": [{"label": "Apple"}, {"label": "Pear"}]}
            ]}}]}
        });
        std::fs::write(dir.join("s.jsonl"), format!("{record}\n")).unwrap();
        let (_, _, asking, question, asked, ..) = read_transcript(&dir, "s").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(asking);
        assert_eq!(question.as_deref(), Some("Pick a colour?"));
        let asked = asked.unwrap();
        assert_eq!(asked.time, "2026-01-02T00:00:00.000Z");
        let q = &asked.questions;
        assert_eq!((q.len(), q[0].header.as_str(), q[0].multi_select, q[1].multi_select), (2, "Colour", false, true));
        assert_eq!((q[0].options[1].label.as_str(), q[0].options[1].description.as_str()), ("Blue", "cool"));
        assert_eq!((q[1].options[0].label.as_str(), q[1].options[0].description.as_str()), ("Apple", ""));
    }

    #[test]
    fn a_queue_worker_turn_gives_its_unanswered_question() {
        let dir = std::env::temp_dir().join(format!("harness-worker-asked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The records a queue researcher's transcript holds while its tabbed question shows in its terminal.
        let question = |q: &str, h: &str| serde_json::json!({"question": q, "header": h, "multiSelect": false, "options": [
            {"label": "Files on a volume (Recommended)", "description": "The phases stay as they are."},
            {"label": "Straight into Postgres", "description": "Each phase is rewritten to read and write tables."}]});
        let records = [
            serde_json::json!({"type": "assistant", "isSidechain": false, "timestamp": "2026-12-10T02:31:23.463Z",
                "message": {"model": "claude-opus-5-5", "stop_reason": null, "content": [{"type": "thinking", "thinking": ""}]}}),
            serde_json::json!({"type": "assistant", "isSidechain": false, "timestamp": "2026-12-10T02:31:31.154Z",
                "message": {"model": "claude-opus-5-5", "stop_reason": null, "content": [{"type": "tool_use", "id": "toolu_1", "name": "AskUserQuestion",
                    "input": {"questions": [question("Where should results go?", "Record"), question("What starts a run?", "Trigger"), question("Who keeps the inputs?", "Hand inputs")]}}]}}),
            serde_json::json!({"type": "tools-used", "tools": ["Bash", "AskUserQuestion"]}),
        ];
        let text: String = records.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(dir.join("s.jsonl"), text).unwrap();
        let (_, asking, asked, _) = turn(&dir, "s");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(asking);
        let asked = asked.unwrap();
        assert_eq!(asked.questions.iter().map(|q| q.header.as_str()).collect::<Vec<_>>(), ["Record", "Trigger", "Hand inputs"]);
        assert!(!asked.screen);
    }

    #[test]
    fn an_answered_question_stays_in_the_log() {
        let call = serde_json::json!({
            "type": "assistant", "uuid": "a",
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {"questions": [
                {"question": "Pick a colour?", "header": "Colour", "multiSelect": false, "options": [{"label": "Red"}, {"label": "Blue"}]}
            ]}}]}
        });
        let result = serde_json::json!({
            "type": "user", "uuid": "b",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "Your questions have been answered: \"Pick a colour?\"=\"Blue\"."}]},
            "toolUseResult": {"answers": {"Pick a colour?": "Blue"}}
        });
        // Unanswered: the page's question card shows it, so the log holds nothing.
        assert!(log_lines(&call, &HashMap::new()).is_empty());
        let results = HashMap::from([("t1", &result)]);
        let got = serde_json::to_value(log_lines(&call, &results)).unwrap();
        assert_eq!(got, serde_json::json!([{"key": "a:0", "time": null, "kind": "answered",
            "questions": [{"header": "Colour", "question": "Pick a colour?", "answer": "Blue"}]}]));
    }

    #[test]
    fn persona_is_read_from_agent_type() {
        let p = |j: &str| persona(&serde_json::from_str(j).unwrap());
        assert_eq!(p(r#"{"agentType":"coder"}"#).as_deref(), Some("coder"));
        assert_eq!(p(r#"{"agentType":"general-purpose"}"#), None);
        assert_eq!(p(r#"{"name":"x"}"#), None);
    }

    #[test]
    fn worktree_paths_expands_a_tilde() {
        let home = std::env::var("HOME").unwrap();
        let found: Vec<_> = worktree_paths("cd ~/h/worktrees/a && ls /x/worktrees/b").collect();
        assert_eq!(found, ["/x/worktrees/b".to_string(), format!("{home}/h/worktrees/a")]);
    }

    #[test]
    fn a_conversation_not_yet_written_has_an_empty_log() {
        let claude = std::env::temp_dir().join(format!("harness-log-{}", std::process::id()));
        std::fs::create_dir_all(claude.join("projects/-x")).unwrap();
        let id = "794235d1-a93c-4c81-a603-a59a6a9703b4";
        // A worker started with `--session-id` before Claude Code writes its first line.
        assert!(transcript_log(&claude, id, id, None).unwrap().is_empty());
        // An agent of a session that cannot be found is still an error.
        assert!(transcript_log(&claude, id, "other", None).is_err());
        std::fs::remove_dir_all(&claude).unwrap();
    }

    #[test]
    fn a_worker_running_bash_has_its_description_as_intent() {
        let line = |content: Value| serde_json::json!({"type": "assistant", "message": {"content": content}});
        let lines = [
            line(serde_json::json!([{"type": "tool_use", "name": "Bash", "input": {"command": "git rebase origin/main", "description": "Rebase the branch"}}])),
            // A newer call with no description, such as a Read, leaves the line as it was.
            line(serde_json::json!([{"type": "tool_use", "name": "Read", "input": {"file_path": "/a/b.rs"}}])),
        ];
        assert_eq!(intent_of(&lines, 80).as_deref(), Some("Rebase the branch"));
        assert_eq!(intent_of(&lines, 6).as_deref(), Some("Rebase…"));
    }

    #[test]
    fn an_unnamed_background_agent_has_an_intent() {
        let dir = std::env::temp_dir().join(format!("harness-session-agents-{}", std::process::id()));
        // `subagents` is Claude Code's own name for the folder of a session's agents.
        let subs = dir.join("s").join("subagents");
        std::fs::create_dir_all(&subs).unwrap();
        let meta = r#"{"agentType":"general-purpose","description":"Build queue and sorter","toolUseId":"toolu_1","requestShape":"background"}"#;
        std::fs::write(subs.join("agent-a9b41bd058b4211dc.meta.json"), meta).unwrap();
        std::fs::write(subs.join("agent-a9b41bd058b4211dc.jsonl"), "").unwrap();
        let mut agents = session_agents(&dir, "s").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(agents[0].name, "general-purpose a9b41bd");
        assert_eq!(agents[0].intent.as_deref(), Some("Build queue and sorter"));
        // A later SendMessage to an unnamed agent names it by its agent id.
        let send = serde_json::json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "SendMessage", "input": {"to": "a9b41bd058b4211dc", "summary": "Fix the sort order", "message": "…"}},
            {"type": "tool_use", "name": "Agent", "input": {"description": "Build queue and sorter", "prompt": "…"}}
        ]}});
        merge_intents(&mut agents, &intents(&[send]));
        assert_eq!(agents[0].intent.as_deref(), Some("Fix the sort order"));
    }

    /// The log's last entry, for a transcript of `records` and a pane showing `running`.
    fn last_entry(name: &str, records: &[Value], running: Option<&str>) -> Value {
        let claude = std::env::temp_dir().join(format!("harness-{name}-{}", std::process::id()));
        std::fs::create_dir_all(claude.join("projects/-x")).unwrap();
        let id = "794235d1-a93c-4c81-a603-a59a6a9703b4";
        let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(claude.join(format!("projects/-x/{id}.jsonl")), lines).unwrap();
        let log = transcript_log(&claude, id, id, running).unwrap();
        std::fs::remove_dir_all(&claude).unwrap();
        serde_json::to_value(log.last()).unwrap()
    }

    fn bash(uuid: &str, id: &str, command: &str) -> Value {
        serde_json::json!({"type": "assistant", "uuid": uuid, "isSidechain": false,
            "message": {"content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}]}})
    }

    fn result(uuid: &str, id: &str) -> Value {
        serde_json::json!({"type": "user", "uuid": uuid, "isSidechain": false,
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]}})
    }

    #[test]
    fn a_call_with_no_result_yet_is_the_logs_last_entry() {
        let got = last_entry("running", &[bash("a", "t1", "ls"), result("b", "t1"), bash("c", "t2", "sleep 60")], None);
        assert_eq!(got, serde_json::json!({"key": "c:0", "time": null, "kind": "tool", "name": "Bash", "arg": "sleep 60"}));
        // The pane's call is the same one: not shown twice.
        let got = last_entry("running-same", &[bash("a", "t1", "ls"), result("b", "t1"), bash("c", "t2", "sleep 60")], Some("sleep 60"));
        assert_eq!(got["key"], "c:0");
    }

    #[test]
    fn a_call_the_pane_shows_before_the_transcript_does_is_added() {
        let got = last_entry("pane", &[bash("a", "t1", "ls"), result("b", "t1")], Some("sleep 60"));
        assert_eq!(got, serde_json::json!({"key": "running:sleep 60", "time": null, "kind": "tool", "name": "Bash", "arg": "sleep 60"}));
        // The pane still shows a call that has just finished, cut short by its width.
        let got = last_entry("pane-done", &[bash("a", "t1", "sleep 60 && make all"), result("b", "t1")], Some("sleep 60 && ma…"));
        assert_eq!(got["key"], "a:0");
    }

    /// An empty folder for one test, under the system's temp folder.
    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-pin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes `records` to `path` as JSON lines, making its folder.
    fn write_jsonl(path: &Path, records: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, records.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
    }

    fn set_age(path: &Path, age: Duration) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    // `list` keeps intents in the process-wide `INTENTS`, so its tests take turns.
    static LIST_LOCK: Mutex<()> = Mutex::new(());

    /// A `claude` folder whose `sessions/` holds four sessions `list` shows and seven it leaves out.
    fn sessions_folder(name: &str) -> PathBuf {
        let claude = fresh_dir(name);
        let me = std::process::id();
        let sessions = claude.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let session = |file: &str, v: Value| std::fs::write(sessions.join(file), v.to_string()).unwrap();
        session("live.json", serde_json::json!({"pid": me, "bridgeSessionId": "b1", "name": "live", "cwd": "/w", "sessionId": "S1", "tmux": "proj:@1.%999901"}));
        session("cloud.json", serde_json::json!({"pid": me, "name": "cloud", "cwd": "/c", "sessionId": "S2", "tmux": "harness-cloud-7:@2.%999902"}));
        session("plain.json", serde_json::json!({"pid": me, "bridgeSessionId": "b3", "name": "plain", "cwd": "/p", "tmux": "proj:@1"}));
        session("asker.json", serde_json::json!({"pid": me, "bridgeSessionId": "b4", "name": "asker", "cwd": "/a", "sessionId": "S3"}));
        // Only the assistant's own tmux session is left out, not one whose name starts the same.
        session("near.json", serde_json::json!({"pid": me, "bridgeSessionId": "b5", "name": "near", "cwd": "/n", "sessionId": "S4", "tmux": "harness-assistant-2:@1.%999903"}));
        session("assistant.json", serde_json::json!({"pid": me, "bridgeSessionId": "b6", "name": "assistant", "cwd": "/", "tmux": "harness-assistant:@1.%999904"}));
        session("dead.json", serde_json::json!({"pid": 99_999_999, "bridgeSessionId": "b7", "name": "dead", "cwd": "/"}));
        session("local.json", serde_json::json!({"pid": me, "name": "local", "cwd": "/", "tmux": "other:@1.%999905"}));
        session("named-cloud.json", serde_json::json!({"pid": me, "name": "named-cloud", "cwd": "/", "tmux": "x-harness-cloud-1:@1.%999906"}));
        session("notes.txt", serde_json::json!({"pid": me, "bridgeSessionId": "b8", "name": "notes", "cwd": "/"}));
        std::fs::write(sessions.join("broken.json"), "{").unwrap();

        let project = claude.join("projects/-w");
        let assistant = |model: &str, stop: &str, content: Value| {
            serde_json::json!({"type": "assistant", "isSidechain": false, "timestamp": "2026-01-02T00:00:00Z",
                "message": {"model": model, "stop_reason": stop, "content": content}})
        };
        let start_helper = assistant("claude-fable-5", "tool_use", serde_json::json!([
            {"type": "tool_use", "id": "a1", "name": "Agent", "input": {"name": "helper", "description": "Write the tests"}}]));
        let ask_to_push = assistant("claude-fable-5", "end_turn", serde_json::json!([{"type": "text", "text": "Done.\nShall I push?"}]));
        write_jsonl(&project.join("S1.jsonl"), &[start_helper, ask_to_push]);
        // `subagents` is Claude Code's own name for the folder of a session's agents.
        let folder = project.join("S1/subagents");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("agent-aaa.meta.json"), r#"{"name":"done-one","finished":true,"description":"Old job"}"#).unwrap();
        std::fs::write(folder.join("agent-aaa.jsonl"), "").unwrap();
        std::fs::write(folder.join("agent-bbb.meta.json"), r#"{"name":"helper","agentType":"coder"}"#).unwrap();
        write_jsonl(&folder.join("agent-bbb.jsonl"), &[serde_json::json!({"type": "assistant", "isSidechain": true,
            "message": {"model": "claude-opus-x", "usage": {"input_tokens": 10}, "content": []}})]);

        let pick = assistant("claude-opus-5", "tool_use", serde_json::json!([{"type": "tool_use", "id": "q1", "name": "AskUserQuestion",
            "input": {"questions": [{"question": "Pick one?", "header": "Pick", "options": [{"label": "A"}]}]}}]));
        let mut pick = pick;
        pick["message"]["usage"] = serde_json::json!({"input_tokens": 150_000});
        write_jsonl(&project.join("S3.jsonl"), &[pick]);
        set_age(&project.join("S3.jsonl"), Duration::from_secs(2 * 60 * 60));

        write_jsonl(&project.join("S4.jsonl"), &[assistant("claude-opus-5", "tool_use", serde_json::json!([
            {"type": "tool_use", "id": "r1", "name": "Read", "input": {"file_path": "/n/a.rs"}}]))]);
        claude
    }

    /// `list`'s sessions by name, as the page receives them, with each one's question.
    fn listed(claude: &Path) -> BTreeMap<String, (Value, Option<String>)> {
        list(claude).into_iter().map(|s| (s.name.clone().unwrap(), (serde_json::to_value(&s).unwrap(), s.question))).collect()
    }

    #[test]
    fn list_shows_running_project_sessions_with_their_state_and_agents() {
        let _turn = LIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let claude = sessions_folder("list");
        let got = listed(&claude);
        std::fs::remove_dir_all(&claude).unwrap();
        assert_eq!(got.keys().collect::<Vec<_>>(), ["asker", "cloud", "live", "near", "plain"]);

        let (live, question) = &got["live"];
        assert_eq!(question.as_deref(), Some("Shall I push?"));
        let agent = |a: &Value| (a["name"].clone(), a["working"].clone(), a["closed"].clone(), a["intent"].clone(), a["model"].clone(), a["tokens"].clone(), a["persona"].clone());
        assert_eq!(
            live["agents"].as_array().unwrap().iter().map(agent).collect::<Vec<_>>(),
            [
                (serde_json::json!("helper"), serde_json::json!(true), serde_json::json!(false), serde_json::json!("Write the tests"), serde_json::json!("claude-opus-x"), serde_json::json!(10), serde_json::json!("coder")),
                (serde_json::json!("done-one"), serde_json::json!(false), serde_json::json!(true), serde_json::json!("Old job"), Value::Null, Value::Null, Value::Null),
            ]
        );
        let mut live = live.clone();
        live.as_object_mut().unwrap().remove("agents");
        assert_eq!(live, serde_json::json!({"pid": std::process::id(), "bridgeSessionId": "b1", "name": "live", "cwd": "/w", "sessionId": "S1",
            "tmuxSession": "proj", "tmuxPane": "%999901", "working": false, "asking": true, "asked": null, "fable": true, "cold": null}));

        let (asker, question) = &got["asker"];
        assert_eq!(question.as_deref(), Some("Pick one?"));
        assert_eq!((&asker["working"], &asker["asking"], &asker["fable"], &asker["tmuxSession"], &asker["tmuxPane"]),
            (&serde_json::json!(false), &serde_json::json!(true), &serde_json::json!(false), &Value::Null, &Value::Null));
        assert_eq!(asker["asked"], serde_json::json!({"time": "2026-01-02T00:00:00Z", "screen": false,
            "questions": [{"question": "Pick one?", "header": "Pick", "options": [{"label": "A", "description": ""}], "multiSelect": false}]}));
        assert_eq!(asker["cold"], serde_json::json!({"minutes": 120, "tokens": 150_000}));

        let (near, _) = &got["near"];
        assert_eq!((&near["working"], &near["asking"], &near["tmuxSession"]), (&serde_json::json!(true), &serde_json::json!(false), &serde_json::json!("harness-assistant-2")));

        // A cloud session has no Remote Control id, and this one no transcript yet.
        let (cloud, question) = &got["cloud"];
        assert_eq!(question, &None);
        assert_eq!(cloud, &serde_json::json!({"pid": std::process::id(), "bridgeSessionId": null, "name": "cloud", "cwd": "/c", "sessionId": "S2",
            "tmuxSession": "harness-cloud-7", "tmuxPane": "%999902", "working": false, "asking": false, "asked": null, "fable": false, "agents": [], "cold": null}));

        // A tmux name with no pane part gives the session but no pane.
        let (plain, _) = &got["plain"];
        assert_eq!((&plain["tmuxSession"], &plain["tmuxPane"], &plain["agents"]), (&serde_json::json!("proj"), &Value::Null, &serde_json::json!([])));
    }

    #[test]
    fn a_finished_agent_resumed_later_shows_as_working_again() {
        let dir = fresh_dir("resumed");
        // `subagents` is Claude Code's own name for the folder of a session's agents.
        let agents = dir.join("S/subagents");
        let record = serde_json::json!({"type": "assistant", "isSidechain": true, "message": {"content": []}});
        // Finished three hours ago, then resumed: its transcript is written again, its meta file is not.
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("agent-old.meta.json"), r#"{"name":"old","finished":true}"#).unwrap();
        set_age(&agents.join("agent-old.meta.json"), Duration::from_secs(3 * 60 * 60));
        write_jsonl(&agents.join("agent-old.jsonl"), &[record.clone()]);
        // Finished just now: meta and transcript written together.
        std::fs::write(agents.join("agent-new.meta.json"), r#"{"name":"new","finished":true}"#).unwrap();
        write_jsonl(&agents.join("agent-new.jsonl"), &[record]);
        let got: Vec<_> = session_agents(&dir, "S").unwrap().into_iter().map(|a| (a.name, a.working, a.closed)).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [("new".to_string(), false, true), ("old".to_string(), true, false)]);
    }

    #[test]
    fn list_keeps_an_agents_intent_while_its_session_is_listed() {
        let _turn = LIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let claude = sessions_folder("list-intents");
        let helper_intent = |claude: &Path| listed(claude)["live"].0["agents"][0]["intent"].clone();
        assert_eq!(helper_intent(&claude), "Write the tests");
        // The call that gave the intent has left the transcript's tail.
        let transcript = claude.join("projects/-w/S1.jsonl");
        let text = std::fs::read_to_string(&transcript).unwrap();
        std::fs::write(&transcript, text.lines().nth(1).unwrap().to_owned() + "\n").unwrap();
        assert_eq!(helper_intent(&claude), "Write the tests");
        // Once the session drops out of the list, what was kept for it goes.
        let record = claude.join("sessions/live.json");
        let saved = std::fs::read(&record).unwrap();
        std::fs::remove_file(&record).unwrap();
        assert!(!listed(&claude).contains_key("live"));
        std::fs::write(&record, saved).unwrap();
        let got = helper_intent(&claude);
        std::fs::remove_dir_all(&claude).unwrap();
        assert_eq!(got, Value::Null);
    }

    #[test]
    fn list_without_a_sessions_folder_is_empty() {
        let claude = fresh_dir("list-none");
        let got = list(&claude);
        std::fs::remove_dir_all(&claude).unwrap();
        assert!(got.is_empty());
    }

    const LOG_ID: &str = "794235d1-a93c-4c81-a603-a59a6a9703b4";

    /// The log of transcript `transcript` of session `LOG_ID`, whose records are `records`, as the page receives it.
    fn log_of(name: &str, transcript: &str, records: &[Value], running: Option<&str>) -> Value {
        let claude = fresh_dir(name);
        let project = claude.join("projects/-x");
        write_jsonl(&project.join(format!("{LOG_ID}.jsonl")), &[]);
        write_jsonl(&project.join(format!("{transcript}.jsonl")), records);
        let log = transcript_log(&claude, LOG_ID, transcript, running).unwrap();
        std::fs::remove_dir_all(&claude).unwrap();
        serde_json::to_value(log).unwrap()
    }

    fn prompt(uuid: &str, sidechain: bool, text: &str) -> Value {
        serde_json::json!({"type": "user", "uuid": uuid, "isSidechain": sidechain, "timestamp": "2026-01-02T00:00:00Z", "message": {"content": text}})
    }

    fn said(uuid: &str, sidechain: bool, text: &str) -> Value {
        serde_json::json!({"type": "assistant", "uuid": uuid, "isSidechain": sidechain, "message": {"content": [{"type": "text", "text": text}]}})
    }

    fn read_call(uuid: &str, id: &str) -> Value {
        serde_json::json!({"type": "assistant", "uuid": uuid, "isSidechain": false,
            "message": {"content": [{"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": "/a.rs"}}]}})
    }

    #[test]
    fn transcript_log_refuses_names_that_leave_the_projects_folder() {
        let claude = fresh_dir("log-names");
        let refused = |id: &str, transcript: &str| transcript_log(&claude, id, transcript, None).err();
        let not_a_name = Some("Not a transcript name.".to_string());
        assert_eq!(refused("../x", "x"), not_a_name);
        assert_eq!(refused("", "x"), not_a_name);
        assert_eq!(refused("x", "a/../b"), not_a_name);
        assert_eq!(refused("x", "a//b"), not_a_name);
        assert_eq!(refused("x", "a.b"), not_a_name);
        std::fs::remove_dir_all(&claude).unwrap();
    }

    #[test]
    fn transcript_log_of_a_missing_transcript_is_an_error() {
        let claude = fresh_dir("log-missing");
        write_jsonl(&claude.join(format!("projects/-x/{LOG_ID}.jsonl")), &[]);
        let got = transcript_log(&claude, LOG_ID, "other", None).err();
        std::fs::remove_dir_all(&claude).unwrap();
        assert_eq!(got.as_deref(), Some("The transcript could not be read."));
    }

    #[test]
    fn transcript_log_shows_the_task_and_a_gap_once_the_tail_has_lost_them() {
        // Over the 256 KiB tail, in records that give no log lines and are small enough to count toward it.
        let filler = |uuid: &str| serde_json::json!({"type": "system", "uuid": uuid, "content": "x".repeat(60 * 1024)});
        let records = [
            prompt("other", true, "Someone else's task"),
            prompt("reminder", false, "<system-reminder>Not a task</system-reminder>"),
            prompt("task", false, "Do the task"),
            filler("f1"),
            filler("f2"),
            filler("f3"),
            filler("f4"),
            filler("f5"),
            prompt("later", false, "And this"),
        ];
        let got = log_of("log-task", LOG_ID, &records, None);
        assert_eq!(got, serde_json::json!([
            {"key": "task:0", "time": "2026-01-02T00:00:00Z", "kind": "task", "from": null, "text": "Do the task"},
            {"key": "gap", "time": null, "kind": "gap"},
            {"key": "later:0", "time": "2026-01-02T00:00:00Z", "kind": "message", "from": null, "text": "And this"},
        ]));
    }

    #[test]
    fn transcript_log_shows_a_task_still_in_the_tail_once() {
        let got = log_of("log-task-tail", LOG_ID, &[prompt("task", false, "Do the task"), said("s", false, "On it.")], None);
        assert_eq!(got, serde_json::json!([
            {"key": "task:0", "time": "2026-01-02T00:00:00Z", "kind": "message", "from": null, "text": "Do the task"},
            {"key": "s:0", "time": null, "kind": "text", "text": "On it."},
        ]));
    }

    #[test]
    fn an_agents_log_is_its_sidechain_records_without_the_pane_command() {
        // `subagents` is Claude Code's own name for the folder of a session's agents.
        let transcript = format!("{LOG_ID}/subagents/agent-a1");
        let records = [prompt("task", true, "Sub task"), said("lead", false, "Not the agent's"), said("s", true, "Sub text")];
        let got = log_of("log-sub", &transcript, &records, Some("make"));
        assert_eq!(got, serde_json::json!([
            {"key": "task:0", "time": "2026-01-02T00:00:00Z", "kind": "message", "from": null, "text": "Sub task"},
            {"key": "s:0", "time": null, "kind": "text", "text": "Sub text"},
        ]));
    }

    #[test]
    fn a_pane_agents_log_leaves_out_its_sidechain_records() {
        let records = [said("side", true, "Someone else"), said("own", false, "Mine")];
        let got = log_of("log-mate", LOG_ID, &records, None);
        assert_eq!(got, serde_json::json!([{"key": "own:0", "time": null, "kind": "text", "text": "Mine"}]));
    }

    #[test]
    fn only_the_logs_last_call_keeps_its_result() {
        let records = [read_call("a", "t1"), result("b", "t1"), bash("c", "t2", "ls"), result("d", "t2"), said("e", false, "Done.")];
        let got = log_of("log-results", LOG_ID, &records, None);
        assert_eq!(got, serde_json::json!([
            {"key": "a:0", "time": null, "kind": "tool", "name": "Read", "arg": "/a.rs"},
            {"key": "c:0", "time": null, "kind": "tool", "name": "Bash", "arg": "ls", "result": "ok"},
            {"key": "e:0", "time": null, "kind": "text", "text": "Done."},
        ]));
    }

    #[test]
    fn the_pane_command_is_added_after_text_and_after_another_tools_call() {
        let running = |e: &Value| e["key"] == "running:make";
        // The last call is a finished Bash with another command; text after it does not count as a call.
        let got = log_of("log-run-1", LOG_ID, &[bash("a", "t1", "ls"), result("b", "t1"), said("c", false, "Next.")], Some("make"));
        assert!(running(&got[2]));
        assert_eq!(got[0]["result"], Value::Null, "the pane's call is now the last");
        // A finished call to another tool whose argument starts with the command.
        let read_make = serde_json::json!({"type": "assistant", "uuid": "a", "isSidechain": false,
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "make"}}]}});
        let got = log_of("log-run-2", LOG_ID, &[read_make, result("b", "t1")], Some("make"));
        assert!(running(&got[1]));
        // No calls at all.
        let got = log_of("log-run-3", LOG_ID, &[said("a", false, "Hello")], Some("make"));
        assert!(running(&got[1]));
    }

    #[test]
    fn the_pane_command_waits_while_another_call_is_open() {
        let got = log_of("log-run-open", LOG_ID, &[read_call("a", "t1")], Some("make"));
        assert_eq!(got.as_array().unwrap().len(), 1);
        assert_eq!(got[0]["key"], "a:0");
    }

    /// `(title, url, published_at, key)` of each artifact `scan` has found.
    fn found(scan: &ArtifactScan) -> Vec<(String, String, Option<String>, String)> {
        scan.found.iter().map(|a| (a.title.clone(), a.url.clone(), a.published_at.clone(), a.key.clone())).collect()
    }

    fn call(id: Option<&str>, name: &str, input: Value) -> Value {
        let mut b = serde_json::json!({"type": "tool_use", "name": name, "input": input});
        if let Some(id) = id {
            b["id"] = id.into();
        }
        serde_json::json!({"type": "assistant", "message": {"content": [b]}})
    }

    fn mcp_result(id: &str, time: Option<&str>, content: Value, is_error: bool) -> Value {
        let mut v = serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error}]}});
        if let Some(time) = time {
            v["timestamp"] = time.into();
        }
        v
    }

    fn text_block(r: Value) -> Value {
        serde_json::json!([{"type": "text", "text": r.to_string()}])
    }

    #[test]
    fn scan_artifacts_finds_each_publish_from_its_result() {
        let dir = fresh_dir("artifacts");
        let path = dir.join("t.jsonl");
        let report = serde_json::json!({"url": "https://claude.ai/artifact/abc", "title": "Report", "slug": "report"});
        let mut lines: Vec<String> = [
            // A result before any call is pending is not read.
            mcp_result("c1", Some("T0"), text_block(report.clone()), false),
            call(Some("c1"), "mcp__claude-artifacts__publish_files", serde_json::json!({})),
            mcp_result("c1", Some("T1"), text_block(report.clone()), false),
            // The built-in tool publishes when it has no action; its result is on the record.
            call(Some("c2"), "Artifact", serde_json::json!({"file": "x"})),
            serde_json::json!({"type": "user", "timestamp": "T2", "toolUseResult": {"url": "https://claude.ai/artifact/def", "artifact_id": "id-def"},
                "message": {"content": [{"type": "tool_result", "tool_use_id": "c2", "content": "done"}]}}),
            call(Some("c3"), "Artifact", serde_json::json!({"action": "list"})),
            serde_json::json!({"type": "user", "toolUseResult": {"url": "https://claude.ai/artifact/listed"},
                "message": {"content": [{"type": "tool_result", "tool_use_id": "c3", "content": "listed"}]}}),
            call(Some("c4"), "mcp__claude-artifacts__guide", serde_json::json!({})),
            mcp_result("c4", None, text_block(serde_json::json!({"url": "https://claude.ai/artifact/guide"})), false),
            // A failed call is dropped, and a later result for it ignored.
            call(Some("c5"), "mcp__claude-artifacts__publish_version", serde_json::json!({})),
            mcp_result("c5", None, text_block(serde_json::json!({"url": "https://claude.ai/artifact/err"})), true),
            mcp_result("c5", None, text_block(serde_json::json!({"url": "https://claude.ai/artifact/late"})), false),
            call(Some("c6"), "mcp__claude-artifacts__edit_version", serde_json::json!({})),
            mcp_result("c6", None, text_block(serde_json::json!({"url": "https://evil.example/claude.ai/artifact/x"})), false),
            // An MCP result as a plain string; no title, slug or time.
            call(Some("c7"), "mcp__claude-artifacts__create_from_type", serde_json::json!({})),
            mcp_result("c7", None, serde_json::json!({"url": "https://claude.ai/artifact/ghi"}).to_string().into(), false),
            call(None, "mcp__claude-artifacts__publish_files", serde_json::json!({})),
            mcp_result("c99", None, text_block(serde_json::json!({"url": "https://claude.ai/artifact/unknown"})), false),
        ]
        .iter()
        .map(|v| format!("{v}\n"))
        .collect();
        lines.insert(3, "{\"name\":\"Artifact\" not json\n".into());
        let mut bytes: Vec<u8> = lines.concat().into_bytes();
        bytes.extend(b"\xff\xfe claude.ai/artifact/ \"name\":\"Artifact\"\n");
        std::fs::write(&path, &bytes).unwrap();
        let mut scan = ArtifactScan::default();
        scan_artifacts(&path, &mut scan);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found(&scan), [
            ("Report".into(), "https://claude.ai/artifact/abc".into(), Some("T1".into()), "report".into()),
            ("https://claude.ai/artifact/def".into(), "https://claude.ai/artifact/def".into(), Some("T2".into()), "id-def".into()),
            ("https://claude.ai/artifact/ghi".into(), "https://claude.ai/artifact/ghi".into(), None, "https://claude.ai/artifact/ghi".into()),
        ]);
        assert_eq!(scan.offset, bytes.len() as u64);
        assert!(scan.pending.is_empty());
    }

    #[test]
    fn scan_artifacts_leaves_a_line_still_being_written_for_the_next_poll() {
        let dir = fresh_dir("artifacts-partial");
        let path = dir.join("t.jsonl");
        let publish = format!("{}\n", call(Some("c1"), "mcp__claude-artifacts__publish_files", serde_json::json!({})));
        let done = format!("{}\n", mcp_result("c1", Some("T1"), text_block(serde_json::json!({"url": "https://claude.ai/artifact/abc"})), false));
        let (head, tail) = done.split_at(done.len() / 2);
        std::fs::write(&path, format!("{publish}{head}")).unwrap();
        let mut scan = ArtifactScan::default();
        scan_artifacts(&path, &mut scan);
        assert_eq!((scan.offset, scan.found.len()), (publish.len() as u64, 0));
        std::fs::write(&path, format!("{publish}{done}")).unwrap();
        scan_artifacts(&path, &mut scan);
        assert_eq!((scan.offset, found(&scan)[0].1.as_str()), ((publish.len() + done.len()) as u64, "https://claude.ai/artifact/abc"));
        // Read again with nothing new: nothing is added.
        scan_artifacts(&path, &mut scan);
        assert_eq!(scan.found.len(), 1);
        // A shorter file is a new transcript: read from its start, dropping what was found.
        std::fs::write(&path, tail).unwrap();
        scan_artifacts(&path, &mut scan);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((scan.offset, scan.found.len(), scan.pending.len()), (tail.len() as u64, 0, 0));
    }

    #[test]
    fn scan_artifacts_of_a_missing_file_changes_nothing() {
        let mut scan = ArtifactScan { offset: 7, ..Default::default() };
        scan.pending.insert("c1".into(), "Artifact".into());
        scan_artifacts(&std::env::temp_dir().join("harness-pin-no-such-transcript.jsonl"), &mut scan);
        assert_eq!((scan.offset, scan.pending.len()), (7, 1));
    }

    #[test]
    fn usage_counts_tokens_once_tools_by_program_and_time_mid_turn() {
        let lines = [
            serde_json::json!({"type": "user", "timestamp": "2026-12-06T10:00:00.000Z", "message": {"content": "go"}}),
            serde_json::json!({"type": "assistant", "timestamp": "2026-12-06T10:00:10.000Z", "requestId": "r", "message": {"id": "a", "model": "m1", "usage": {"input_tokens": 3, "output_tokens": 5, "cache_read_input_tokens": 7, "cache_creation_input_tokens": 11}, "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "A=1 cargo  test"}}]}}),
            serde_json::json!({"type": "assistant", "timestamp": "2026-12-06T10:00:20.000Z", "requestId": "r", "message": {"id": "a", "model": "m1", "usage": {"input_tokens": 3, "output_tokens": 5, "cache_read_input_tokens": 7, "cache_creation_input_tokens": 11}, "content": [{"type": "tool_use", "id": "t2", "name": "Read", "input": {}}]}}),
            serde_json::json!({"type": "user", "timestamp": "2026-12-06T10:00:21.000Z", "message": {"content": [{"type": "tool_result", "tool_use_id": "t2"}]}}),
            serde_json::json!({"type": "assistant", "timestamp": "2026-12-06T10:00:30.000Z", "requestId": "s", "message": {"id": "b", "model": "m2", "usage": {"output_tokens": 1}, "content": [{"type": "text", "text": "ok"}]}}),
            serde_json::json!({"type": "user", "timestamp": "2026-12-06T11:00:00.000Z", "message": {"content": "again"}}),
            serde_json::json!({"type": "assistant", "timestamp": "2026-12-06T11:00:05.500Z", "message": {"id": "c", "model": "<synthetic>", "content": []}}),
        ];
        let mut u = Usage::default();
        add_usage(&mut u, lines.into_iter(), true, &mut HashSet::new());
        assert_eq!((u.model.as_deref(), u.tokens, u.agent_secs), (Some("m2"), [3, 6, 7, 11], 30.0));
        assert_eq!(u.tools.into_iter().collect::<Vec<_>>(), [(("Bash".into(), "cargo".into()), 1), (("Read".into(), String::new()), 1)]);
        assert_eq!(unix_secs("1970-01-02T00:01:01.5Z"), Some(86_461.5));
    }
}
