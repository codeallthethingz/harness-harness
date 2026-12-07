//! The Slack threads about a project: which channels talk about its GitHub repositories (found once a day), their
//! threads of the last 7 days (read every few minutes), and replies posted as the user.
//!
//! The user token (`xoxp-`, from a Slack app the user creates) lives only in the macOS Keychain, written and read
//! through `/usr/bin/security` with the token on stdin or stdout. `/usr/bin/curl` gets it in a configuration on its
//! standard input, never on its command line. No error message holds it.
//!
//! Threads, author names and the read loop's last error are kept in memory only: after a restart the first pass
//! reads the last 7 days again.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::{db, git, with_db, Db};

const SERVICE: &str = "dev.harness.desktop.slack-token";
const ACCOUNT: &str = "slack";
const SECURITY: &str = "/usr/bin/security";
/// How often monitored channels are read.
const PASS: Duration = Duration::from_secs(5 * 60);
/// Time between two Slack calls: 40 a minute, under the 50 the tightest method used here allows.
const GAP: Duration = Duration::from_millis(1500);
const DAY: u64 = 24 * 60 * 60;
const WEEK: u64 = 7 * DAY;

/// One top-level message of a monitored channel.
#[derive(Clone)]
struct Parent {
    ts: String,
    author: String,
    text: String,
    /// The newest reply's timestamp, or `ts` when it has none.
    latest: String,
}

/// Parents by channel id, from the last read.
static THREADS: Mutex<BTreeMap<String, Vec<Parent>>> = Mutex::new(BTreeMap::new());
/// Display names by user id.
static NAMES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// Whether a token is saved; None until the Keychain is first asked.
static HAS_TOKEN: Mutex<Option<bool>> = Mutex::new(None);
/// The read loop's last error, shown under the Slack heading.
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);
/// The workspace's address (`https://name.slack.com/`), for links.
static TEAM_URL: Mutex<Option<String>> = Mutex::new(None);
/// When the next Slack call may start.
static NEXT_CALL: Mutex<Option<Instant>> = Mutex::new(None);
/// Set to start a pass now (a token was saved).
static WAKE: AtomicBool = AtomicBool::new(false);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn ts_num(ts: &str) -> f64 {
    ts.parse().unwrap_or(0.0)
}

// ---- Token ----

/// Trims `token` and checks it looks like a Slack user token. The error never contains the token.
fn validate_token(token: &str) -> Result<&str, String> {
    let token = token.trim();
    let ok = token.starts_with("xoxp-")
        && (20..=300).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !ok {
        return Err("That does not look like a Slack user token. Copy the whole User OAuth Token, which starts with xoxp-.".into());
    }
    Ok(token)
}

/// Saves the token in the Keychain, and makes every project's channels be looked for again on the next pass, which
/// starts now.
pub fn save_token(c: &rusqlite::Connection, token: &str) -> Result<(), String> {
    let token = validate_token(token)?;
    // `-i` reads commands from stdin. Output is dropped: an error from `security` could quote the line.
    let mut child = Command::new(SECURITY)
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run {SECURITY}: {e}"))?;
    let line = format!("add-generic-password -U -s \"{SERVICE}\" -a \"{ACCOUNT}\" -w \"{token}\"\n");
    let written = child.stdin.take().map(|mut s| s.write_all(line.as_bytes()));
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    if !ok || !matches!(written, Some(Ok(()))) {
        return Err("The Keychain did not save the token.".into());
    }
    *HAS_TOKEN.lock().unwrap() = Some(true);
    *LAST_ERROR.lock().unwrap() = None;
    *TEAM_URL.lock().unwrap() = None;
    db::clear_slack_discovered(c)?;
    WAKE.store(true, Ordering::Relaxed);
    Ok(())
}

pub fn remove_token() -> Result<(), String> {
    let out = Command::new(SECURITY)
        .args(["delete-generic-password", "-s", SERVICE, "-a", ACCOUNT])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not run {SECURITY}: {e}"))?;
    // 44: no such item, which is the state wanted.
    if !out.status.success() && out.status.code() != Some(44) {
        return Err("The Keychain did not delete the token.".into());
    }
    *HAS_TOKEN.lock().unwrap() = Some(false);
    THREADS.lock().unwrap().clear();
    *LAST_ERROR.lock().unwrap() = None;
    Ok(())
}

/// The saved token, None when there is none.
fn token() -> Option<String> {
    let out = Command::new(SECURITY)
        .args(["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let token = out.status.success().then(|| String::from_utf8(out.stdout).ok()).flatten();
    // Checked again because it goes into curl's configuration and the item may have been edited.
    let token = token.and_then(|t| validate_token(&t).ok().map(String::from));
    *HAS_TOKEN.lock().unwrap() = Some(token.is_some());
    token
}

pub fn has_token() -> bool {
    let known = *HAS_TOKEN.lock().unwrap();
    known.unwrap_or_else(|| token().is_some())
}

// ---- Calling Slack ----

/// Calls Slack's `method` with `params` form-encoded, at most one call per `GAP`, waiting out a 429's `Retry-After`.
/// Returns the answer when Slack says `ok`.
fn call(token: &str, method: &str, params: &[(&str, &str)]) -> Result<Value, String> {
    // In a quoted curl configuration value, \ and " are escaped and \n, \r and \t stand for those characters.
    let quote = |s: &str| {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t"))
    };
    let mut config = format!(
        "url = {}\nheader = {}\nproto = \"=https\"\nmax-time = 30\nsilent\nwrite-out = \"\\n%{{http_code}} %header{{retry-after}}\"\n",
        quote(&format!("https://slack.com/api/{method}")),
        quote(&format!("Authorization: Bearer {token}")),
    );
    for (k, v) in params {
        config += &format!("data-urlencode = {}\n", quote(&format!("{k}={v}")));
    }
    for _ in 0..3 {
        pace();
        let (status, retry, body) = curl(&config)?;
        if status == 429 {
            std::thread::sleep(Duration::from_secs(retry.clamp(1, 300)));
            continue;
        }
        let v: Value = serde_json::from_str(&body).map_err(|_| format!("Slack's answer to {method} was not readable (HTTP {status})."))?;
        if v["ok"] != true {
            let e = v["error"].as_str().unwrap_or("unknown error");
            return Err(format!("Slack refused {method}: {e}."));
        }
        return Ok(v);
    }
    Err(format!("Slack kept asking Harness to wait before calling {method}."))
}

/// Waits until `GAP` has passed since the last call started. Callers queue on the lock.
fn pace() {
    let mut next = NEXT_CALL.lock().unwrap();
    if let Some(at) = *next {
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
    }
    *next = Some(Instant::now() + GAP);
}

/// Runs /usr/bin/curl with `config` on its standard input; returns the HTTP status, Retry-After and the body.
fn curl(config: &str) -> Result<(u16, u64, String), String> {
    let mut child = Command::new("/usr/bin/curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let out = String::from_utf8_lossy(&out.stdout);
    let (body, tail) = out.rsplit_once('\n').unwrap_or(("", &out));
    let mut tail = tail.split_whitespace();
    let status = tail.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    if status == 0 {
        return Err("Harness could not reach Slack.".into());
    }
    Ok((status, tail.next().and_then(|s| s.parse().ok()).unwrap_or(30), body.to_string()))
}

/// Every channel (public or private, not archived) the token's user is a member of: id → (name, topic and purpose).
fn member_channels(token: &str) -> Result<HashMap<String, (String, String)>, String> {
    let mut channels = HashMap::new();
    let mut cursor = String::new();
    // shortcut: at most 20 pages of 200 channels; raise it for a workspace where the user is in more.
    for _ in 0..20 {
        let v = call(
            token,
            "users.conversations",
            &[("types", "public_channel,private_channel"), ("exclude_archived", "true"), ("limit", "200"), ("cursor", &cursor)],
        )?;
        for ch in v["channels"].as_array().into_iter().flatten() {
            let (Some(id), Some(name)) = (ch["id"].as_str(), ch["name"].as_str()) else { continue };
            let about = format!("{} {}", ch["topic"]["value"].as_str().unwrap_or(""), ch["purpose"]["value"].as_str().unwrap_or(""));
            channels.insert(id.to_string(), (name.to_string(), about));
        }
        cursor = v["response_metadata"]["next_cursor"].as_str().unwrap_or("").to_string();
        if cursor.is_empty() {
            break;
        }
    }
    Ok(channels)
}

/// The display name of `user`, from Slack once and then from memory; the id when Slack does not say.
fn author(token: &str, user: &str) -> String {
    if user.is_empty() {
        return "Unknown".into();
    }
    if let Some(n) = NAMES.lock().unwrap().get(user) {
        return n.clone();
    }
    let Ok(v) = call(token, "users.info", &[("user", user)]) else { return user.to_string() };
    let p = &v["user"]["profile"];
    let name = [&p["display_name"], &p["real_name"], &v["user"]["name"]]
        .iter()
        .filter_map(|n| n.as_str())
        .find(|n| !n.is_empty())
        .unwrap_or(user)
        .to_string();
    NAMES.lock().unwrap().insert(user.to_string(), name.clone());
    name
}

/// A message written by a person: no bot or app, and no channel event (join, topic, broadcast reply, ...).
fn by_person(m: &Value) -> bool {
    m.get("bot_id").is_none() && m.get("subtype").is_none()
}

// ---- Finding channels ----

/// A project name shorter than this is not looked for: so short a word matches too much.
const MIN_NAME: usize = 4;
/// A project name that would add more channels than this on its own is a common word in the workspace, and is dropped.
const MAX_NAME_CHANNELS: usize = 10;

/// Looks for `project`'s channels: those where at least 3 messages of the last 30 days name one of `repos`
/// (`owner/name`) or the project's `name`, and those whose name, topic or purpose holds a repository's name or the
/// project's. Only channels the user is a member of. A channel already in the table, removed or not, stays as it is.
fn discover(app: &AppHandle, token: &str, project: &str, name: &str, repos: &[String]) -> Result<(), String> {
    let members = member_channels(token)?;
    let mut found: Vec<(String, String, String)> = Vec::new();
    for repo in repos {
        let short = repo.rsplit('/').next().unwrap_or(repo).to_lowercase();
        for (ch, n) in mentions(token, &members, &[format!("github.com/{repo}"), repo.clone()])? {
            found.push((ch.clone(), members[&ch].0.clone(), format!("{n} messages of the last 30 days mention {repo}")));
        }
        for ch in titled(&members, &short) {
            found.push((ch.clone(), members[ch].0.clone(), format!("Its name, topic or purpose mentions {short}")));
        }
    }
    let lower = name.trim().to_lowercase();
    let checked = repos.iter().any(|r| r.rsplit('/').next().unwrap_or(r).to_lowercase() == lower);
    if lower.chars().count() >= MIN_NAME && !checked {
        let name = name.trim();
        let mut by_name: Vec<(String, String, String)> = Vec::new();
        for (ch, n) in mentions(token, &members, &[format!("\"{name}\"")])? {
            by_name.push((ch.clone(), members[&ch].0.clone(), format!("{n} messages of the last 30 days mention {name}")));
        }
        for ch in titled(&members, &lower) {
            by_name.push((ch.clone(), members[ch].0.clone(), format!("Its name, topic or purpose mentions {name}")));
        }
        let mut added: Vec<&String> = by_name.iter().map(|f| &f.0).filter(|ch| !found.iter().any(|f| &f.0 == *ch)).collect();
        added.sort();
        added.dedup();
        if added.len() <= MAX_NAME_CHANNELS {
            found.extend(by_name);
        }
    }
    with_db(&app.state::<Db>(), |c| found.iter().try_for_each(|(id, name, why)| db::add_slack_channel(c, project, id, name, why)))
}

/// Channels the user is a member of with at least 3 messages of the last 30 days found by `queries`, and how many.
fn mentions(token: &str, members: &HashMap<String, (String, String)>, queries: &[String]) -> Result<Vec<(String, usize)>, String> {
    let cutoff = (now() - 30 * DAY) as f64;
    // Messages by channel and timestamp, so one found by two searches counts once.
    let mut seen: HashMap<String, Vec<String>> = HashMap::new();
    for query in queries {
        // shortcut: the newest 100 matches of each search only; page through them if channels are missed.
        let v = call(token, "search.messages", &[("query", query), ("sort", "timestamp"), ("sort_dir", "desc"), ("count", "100")])?;
        for m in v["messages"]["matches"].as_array().into_iter().flatten() {
            let (Some(ch), Some(ts)) = (m["channel"]["id"].as_str(), m["ts"].as_str()) else { continue };
            if ts_num(ts) < cutoff || !members.contains_key(ch) {
                continue;
            }
            let list = seen.entry(ch.to_string()).or_default();
            if !list.iter().any(|t| t == ts) {
                list.push(ts.to_string());
            }
        }
    }
    Ok(seen.into_iter().filter(|(_, l)| l.len() >= 3).map(|(ch, l)| (ch, l.len())).collect())
}

/// Channels whose name, topic or purpose holds `word` (lower case); in the name also with its spaces as dashes, as
/// Slack channel names have no spaces.
fn titled<'a>(members: &'a HashMap<String, (String, String)>, word: &str) -> Vec<&'a String> {
    let dashed = word.replace(' ', "-");
    members
        .iter()
        .filter(|(_, (cname, about))| {
            let cname = cname.to_lowercase();
            cname.contains(word) || cname.contains(&dashed) || about.to_lowercase().contains(word)
        })
        .map(|(ch, _)| ch)
        .collect()
}

// ---- Reading ----

/// Starts the read loop on its own thread: every `PASS`, or at once after a token is saved.
pub fn watch(app: AppHandle) {
    std::thread::spawn(move || loop {
        if let Some(token) = token() {
            let result = pass(&app, &token);
            if let Err(e) = &result {
                eprintln!("Slack: {e}");
            }
            *LAST_ERROR.lock().unwrap() = result.err();
        }
        let start = Instant::now();
        while start.elapsed() < PASS && !WAKE.swap(false, Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

/// Finds channels for projects not looked at in a day, then reads the last 7 days of every monitored channel.
fn pass(app: &AppHandle, token: &str) -> Result<(), String> {
    let db = app.state::<Db>();
    let projects = with_db(&db, |c| db::list_projects(c, false))?;
    for p in &projects {
        let key = db::slack_discovered_key(&p.id);
        let last: u64 = with_db(&db, |c| db::get_setting(c, &key))?.and_then(|v| v.parse().ok()).unwrap_or(0);
        if now().saturating_sub(last) < DAY {
            continue;
        }
        let mut repos: Vec<String> = Vec::new();
        for f in &p.folders {
            let Some(url) = crate::notify::origin(&f.path).filter(|u| u.contains("github.com")) else { continue };
            let repo = git::owner_name(&url);
            if !repos.contains(&repo) {
                repos.push(repo);
            }
        }
        discover(app, token, &p.id, &p.name, &repos)?;
        with_db(&db, |c| db::set_setting(c, &key, &now().to_string()))?;
    }
    let channels = with_db(&db, db::monitored_slack_channels)?;
    let oldest = (now() - WEEK).to_string();
    for ch in &channels {
        // shortcut: the newest 200 top-level messages of the week only; page through them for busier channels.
        let v = call(token, "conversations.history", &[("channel", ch), ("oldest", &oldest), ("limit", "200")])?;
        let parents: Vec<Parent> = v["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| by_person(m))
            .filter_map(|m| {
                let ts = m["ts"].as_str()?.to_string();
                Some(Parent {
                    author: author(token, m["user"].as_str().unwrap_or("")),
                    text: m["text"].as_str().unwrap_or("").to_string(),
                    latest: m["latest_reply"].as_str().unwrap_or(&ts).to_string(),
                    ts,
                })
            })
            .collect();
        THREADS.lock().unwrap().insert(ch.clone(), parents);
    }
    THREADS.lock().unwrap().retain(|ch, _| channels.contains(ch));
    Ok(())
}

// ---- What the window asks ----

#[derive(Serialize)]
pub struct ThreadRow {
    channel: String,
    channel_name: String,
    ts: String,
    author: String,
    text: String,
    latest: String,
}

#[derive(Serialize)]
pub struct List {
    token: bool,
    error: Option<String>,
    threads: Vec<ThreadRow>,
    channels: Vec<db::SlackChannel>,
}

/// The project's threads not dismissed (or with a reply since), newest activity first, and its channels. Asks Slack
/// nothing.
pub fn list(c: &rusqlite::Connection, project: &str) -> Result<List, String> {
    if !has_token() {
        return Ok(List { token: false, error: None, threads: vec![], channels: vec![] });
    }
    let channels: Vec<db::SlackChannel> = db::slack_channels(c, project)?;
    let dismissed = db::slack_dismissed(c)?;
    let all = THREADS.lock().unwrap();
    let mut threads: Vec<ThreadRow> = channels
        .iter()
        .filter(|ch| !ch.removed)
        .flat_map(|ch| {
            all.get(&ch.id).into_iter().flatten().filter_map(|p| {
                let hidden = dismissed.get(&(ch.id.clone(), p.ts.clone())).is_some_and(|seen| ts_num(&p.latest) <= ts_num(seen));
                (!hidden).then(|| ThreadRow {
                    channel: ch.id.clone(),
                    channel_name: ch.name.clone(),
                    ts: p.ts.clone(),
                    author: p.author.clone(),
                    text: p.text.clone(),
                    latest: p.latest.clone(),
                })
            })
        })
        .collect();
    threads.sort_by(|a, b| ts_num(&b.latest).total_cmp(&ts_num(&a.latest)));
    Ok(List { token: true, error: LAST_ERROR.lock().unwrap().clone(), threads, channels })
}

#[derive(Serialize)]
pub struct Message {
    ts: String,
    author: String,
    text: String,
}

#[derive(Serialize)]
pub struct Thread {
    channel_name: String,
    url: String,
    messages: Vec<Message>,
}

/// The thread's parent and replies by people, oldest first, read from Slack now.
pub fn thread(channel: &str, ts: &str) -> Result<Thread, String> {
    let token = token().ok_or("No Slack token is saved. Add one in Settings.")?;
    // shortcut: the first 200 messages of a thread only.
    let v = call(&token, "conversations.replies", &[("channel", channel), ("ts", ts), ("limit", "200")])?;
    let messages = v["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| by_person(m))
        .filter_map(|m| {
            Some(Message {
                ts: m["ts"].as_str()?.to_string(),
                author: author(&token, m["user"].as_str().unwrap_or("")),
                text: m["text"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect();
    let info = call(&token, "conversations.info", &[("channel", channel)])?;
    let channel_name = info["channel"]["name"].as_str().unwrap_or(channel).to_string();
    Ok(Thread { channel_name, url: format!("{}archives/{channel}/p{}", team_url(&token)?, ts.replace('.', "")), messages })
}

/// The workspace's address, from `auth.test` once.
fn team_url(token: &str) -> Result<String, String> {
    if let Some(u) = TEAM_URL.lock().unwrap().clone() {
        return Ok(u);
    }
    let v = call(token, "auth.test", &[])?;
    let url = v["url"].as_str().filter(|u| u.starts_with("https://")).ok_or("Slack did not give the workspace's address.")?;
    let url = if url.ends_with('/') { url.to_string() } else { format!("{url}/") };
    *TEAM_URL.lock().unwrap() = Some(url.clone());
    Ok(url)
}

/// Hides the thread until a reply newer than the newest seen now, or than `after` (a reply just sent) if newer.
pub fn dismiss(c: &rusqlite::Connection, channel: &str, ts: &str, after: Option<&str>) -> Result<(), String> {
    let known = THREADS.lock().unwrap().get(channel).and_then(|ps| ps.iter().find(|p| p.ts == ts).map(|p| p.latest.clone()));
    let latest = [Some(ts.to_string()), known, after.map(String::from)]
        .into_iter()
        .flatten()
        .max_by(|a, b| ts_num(a).total_cmp(&ts_num(b)))
        .unwrap_or_default();
    db::dismiss_slack_thread(c, channel, ts, &latest)
}

// ---- Replying ----

// Customers are members of `cust-` channels, so a reply goes only where Slack names the channel now, without `cust-`.
fn may_post(token: &str, channel: &str) -> Result<(), String> {
    let info = call(token, "conversations.info", &[("channel", channel)]).map_err(|e| format!("Not sent: Harness could not check the channel's name. {e}"))?;
    match info["channel"]["name"].as_str() {
        Some(name) if !name.starts_with("cust-") => Ok(()),
        Some(_) => Err("Not sent: replies to customer channels are sent from Slack.".into()),
        None => Err("Not sent: Slack did not give the channel's name.".into()),
    }
}

/// Posts `text` as the user in the thread `ts` of `channel`; returns the reply's timestamp. Desktop window only: not in
/// remote.rs's `REMOTE` and not a tool in tools.rs.
pub fn reply(channel: &str, ts: &str, text: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err("Write a reply first.".into());
    }
    let token = token().ok_or("No Slack token is saved. Add one in Settings.")?;
    may_post(&token, channel)?;
    let v = call(&token, "chat.postMessage", &[("channel", channel), ("thread_ts", ts), ("text", text)])?;
    Ok(v["ts"].as_str().unwrap_or(ts).to_string())
}
