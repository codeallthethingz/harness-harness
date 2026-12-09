//! `harness teammate <data folder> <persona> <name> <working folder>`, with the brief on standard input: run by an
//! Orchestrator with Bash to start one of its personas as a teammate in a tmux pane beside its own. A teammate the
//! Agent tool starts with a persona gets its model but every tool, so Harness starts it instead. No Tauri.
//!
//! shortcut: adds the teammate to Claude Code's private `teams/<team>/config.json`, without which the lead cannot
//! message it; an undocumented format, replace when Claude Code offers a supported way to add a teammate.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::tmux::shell_quote;

/// The members Harness added, as `[{team, name, pane}]` in the data folder, so clean-up never touches another's.
const RECORD: &str = "teammates.json";
/// Light pastel text colours for the panes, one per open pane in the window.
const PANE_COLOURS: &[&str] = &["#f5c2e7", "#b4e4c1", "#b8d8f8", "#f9e2af", "#d8c4f5", "#f8c8b0"];
/// The colours Claude Code gives its own teammates.
const AGENT_COLOURS: &[&str] = &["blue", "green", "yellow", "purple", "orange", "pink", "cyan", "red"];

pub fn run(args: &[String]) -> i32 {
    match start(args) {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn start(args: &[String]) -> Result<String, String> {
    let [data, persona, name, folder] = args else {
        return Err("Usage: harness teammate <data folder> <persona> <name> <working folder>, with the brief on standard input.".into());
    };
    let data = Path::new(data);
    let claude = std::env::var_os("HOME").map(PathBuf::from).ok_or("HOME is not set.")?.join(".claude");
    let teams = claude.join("teams");
    // Without tmux's list, every pane would look closed.
    if let Some(live) = crate::sessions::live_panes() {
        clean(&data.join(RECORD), &teams, &live);
    }
    let ok = !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok || name == "team-lead" {
        return Err(format!("The name {name} must be lower-case letters, digits and hyphens, for example fix-login-timeout."));
    }
    let agents_file = data.join("agents.json");
    let agents: Value = read_json(&agents_file).ok_or("Harness has not written its personas file yet.")?;
    let Some(def) = agents.get(persona.as_str()) else {
        let names: Vec<&String> = agents.as_object().map(|o| o.keys().collect()).unwrap_or_default();
        return Err(format!("There is no persona named {persona}. The personas are: {names:?}."));
    };
    let folder = std::fs::canonicalize(folder).map_err(|_| format!("The folder {folder} does not exist."))?;
    let env = |k: &str| std::env::var(k).map_err(|_| format!("{k} is not set: run this from an Orchestrator's Bash tool."));
    let (id, pid, lead_pane) = (env("CLAUDE_CODE_SESSION_ID")?, env("CLAUDE_PID")?, env("TMUX_PANE")?);
    let pid: u32 = pid.parse().map_err(|_| "CLAUDE_PID is not a number.")?;
    let (team_dir, config) = crate::sessions::team(&claude, &id, pid)
        .ok_or("This session has no team. Harness starts Orchestrators with agent teams on; restart the Orchestrator.")?;
    let config_file = teams.join(&team_dir).join("config.json");
    let team = config["name"].as_str().unwrap_or(&team_dir).to_string();
    let lead = config["leadSessionId"].as_str().unwrap_or(&id).to_string();
    let members = config["members"].as_array().cloned().unwrap_or_default();
    if members.iter().any(|m| m["name"] == name.as_str()) {
        return Err(format!("A teammate named {name} is already in the team. Pick another name, or message that one."));
    }
    // Its transcript goes with the lead's, where the Harness app finds it, so it starts in the lead's folder.
    let cwd = members.iter().find(|m| m["agentType"] == "team-lead").and_then(|m| m["cwd"].as_str()).map(String::from);
    let cwd = cwd.unwrap_or_else(|| std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default());

    let mut brief = String::new();
    std::io::stdin().read_to_string(&mut brief).map_err(|e| e.to_string())?;
    if brief.trim().is_empty() {
        return Err("Give the teammate's brief on standard input.".into());
    }
    let folder = folder.to_string_lossy();
    let briefs = data.join("briefs");
    std::fs::create_dir_all(&briefs).map_err(|e| e.to_string())?;
    let brief_file = briefs.join(format!("{team_dir}-{name}.md"));
    std::fs::write(&brief_file, format!("Your working folder is {folder}. Work only there.\n\n{brief}")).map_err(|e| e.to_string())?;

    let q = |p: &Path| shell_quote(&p.to_string_lossy());
    let colour = AGENT_COLOURS[members.len() % AGENT_COLOURS.len()];
    let model = def["model"].as_str().filter(|m| crate::tmux::MODELS.contains(m));
    let mut command = format!(
        "exec claude --agent-id {} --agent-name {name} --team-name {} --agent-color {colour} --parent-session-id {} --agents \"$(cat {})\" --agent-type {} --settings {}",
        shell_quote(&format!("{name}@{team}")),
        shell_quote(&team),
        shell_quote(&lead),
        q(&agents_file),
        shell_quote(persona),
        shell_quote(&crate::usage::settings(&data.join("usage"))?),
    );
    if let Some(m) = model {
        command += &format!(" --model {m}");
    }
    if let Some(mode) = permission_mode(pid) {
        command += &format!(" --permission-mode {}", shell_quote(&mode));
    }
    // The brief file is removed once read; `--add-dir` takes every word after it, so it comes last.
    command += &format!(" \"$(cat {f} && rm {f})\" --add-dir {}", shell_quote(&folder), f = q(&brief_file));

    // `-d` leaves the Orchestrator's pane selected.
    let pane = tmux(&[
        "split-window", "-h", "-d", "-t", &lead_pane, "-c", &cwd, "-e", "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1", "-P", "-F", "#{pane_id}", &command,
    ])?;
    let open = tmux(&["list-panes", "-t", &lead_pane, "-F", "#{pane_id}"]).map_or(2, |s| s.lines().count());
    let _ = tmux(&["resize-pane", "-t", &pane, "-x", "50%"]);
    let _ = tmux(&["select-pane", "-t", &pane, "-P", &format!("fg={}", PANE_COLOURS[(open - 1) % PANE_COLOURS.len()])]);
    let _ = tmux(&["select-pane", "-t", &pane, "-T", name]);

    let member = json!({
        "agentId": format!("{name}@{team}"),
        "name": name,
        "agentType": persona,
        "color": colour,
        "joinedAt": crate::usage::now() * 1000,
        "tmuxPaneId": pane,
        "subscriptions": [],
        "model": model,
        "planModeRequired": false,
        "cwd": cwd,
        "backendType": "tmux",
        "isActive": true,
    });
    if let Err(e) = update(&config_file, |c| add_member(c, member)) {
        let _ = tmux(&["kill-pane", "-t", &pane]);
        return Err(e);
    }
    let record = data.join(RECORD);
    let mut ours: Vec<Value> = read_json(&record).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    ours.push(json!({ "team": team_dir, "name": name, "pane": pane }));
    write(&record, &Value::Array(ours).to_string())?;
    Ok(format!("Started {name} in tmux pane {pane}. Message it with SendMessage to \"{name}\"."))
}

/// The lead's `--permission-mode`, from its command line; a mode changed later in the session is not seen.
pub(crate) fn permission_mode(pid: u32) -> Option<String> {
    let out = Command::new("ps").args(["-o", "args=", "-p", &pid.to_string()]).output().ok()?;
    let args = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut words = args.split_whitespace();
    words.find(|w| *w == "--permission-mode")?;
    words.next().map(String::from)
}

fn tmux(args: &[&str]) -> Result<String, String> {
    let out = Command::new("tmux").args(args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("tmux {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Replaces `path` whole through a temporary file beside it, so Claude Code never reads half a file.
fn write(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("harness-tmp");
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

/// Applies `f` to the team file at `path`, keeping every field it does not change.
fn update(path: &Path, f: impl FnOnce(&mut Value) -> Result<(), String>) -> Result<(), String> {
    let mut config = read_json(path).ok_or_else(|| format!("Could not read the team file {}.", path.display()))?;
    f(&mut config)?;
    write(path, &serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?)
}

fn add_member(config: &mut Value, member: Value) -> Result<(), String> {
    let members = config["members"].as_array_mut().ok_or("The team file has no members list.")?;
    if members.iter().any(|m| m["name"] == member["name"]) {
        return Err(format!("A teammate named {} is already in the team.", member["name"]));
    }
    members.push(member);
    Ok(())
}

/// Removes the member named `name` in pane `pane`; a member of that name in another pane is someone else's.
fn remove_member(config: &mut Value, name: &str, pane: &str) {
    if let Some(members) = config["members"].as_array_mut() {
        members.retain(|m| !(m["name"] == name && m["tmuxPaneId"] == pane));
    }
}

/// Takes the members Harness added whose pane is gone out of their team files, and out of the record.
fn clean(record: &Path, teams: &Path, live: &HashSet<String>) {
    let Some(ours) = read_json(record).and_then(|v| v.as_array().cloned()) else {
        return;
    };
    let (gone, kept): (Vec<Value>, Vec<Value>) = ours.into_iter().partition(|r| !r["pane"].as_str().is_some_and(|p| live.contains(p)));
    if gone.is_empty() {
        return;
    }
    for r in &gone {
        let (Some(team), Some(name), Some(pane)) = (r["team"].as_str(), r["name"].as_str(), r["pane"].as_str()) else {
            continue;
        };
        // A team folder name never holds a path separator; one that does is not ours to open.
        if team.contains(['/', '\\']) || team.starts_with('.') {
            continue;
        }
        let _ = update(&teams.join(team).join("config.json"), |c| {
            remove_member(c, name, pane);
            Ok(())
        });
    }
    let _ = write(record, &Value::Array(kept).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-teammate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("teams/session-abc")).unwrap();
        dir
    }

    fn config() -> Value {
        json!({
            "name": "session-abc",
            "leadSessionId": "abc",
            "unknownTop": { "kept": true },
            "members": [
                { "name": "team-lead", "agentType": "team-lead", "tmuxPaneId": "leader", "extra": 1 },
                { "name": "helper", "agentType": "general-purpose", "tmuxPaneId": "%5", "backendType": "tmux" }
            ]
        })
    }

    #[test]
    fn adds_a_member_and_keeps_the_rest() {
        let dir = temp();
        let file = dir.join("teams/session-abc/config.json");
        std::fs::write(&file, config().to_string()).unwrap();
        update(&file, |c| add_member(c, json!({ "name": "fix-x", "tmuxPaneId": "%9" }))).unwrap();
        let c = read_json(&file).unwrap();
        let mut want = config();
        want["members"].as_array_mut().unwrap().push(json!({ "name": "fix-x", "tmuxPaneId": "%9" }));
        assert_eq!(c, want);
        assert!(!file.with_extension("harness-tmp").exists());
    }

    #[test]
    fn refuses_a_name_already_in_the_team() {
        let mut c = config();
        assert!(add_member(&mut c, json!({ "name": "helper", "tmuxPaneId": "%9" })).is_err());
        assert_eq!(c, config());
    }

    #[test]
    fn clean_removes_only_its_own_members_whose_pane_is_gone() {
        let dir = temp();
        let file = dir.join("teams/session-abc/config.json");
        let mut c = config();
        for (name, pane) in [("ours-gone", "%7"), ("ours-live", "%8"), ("reused", "%6")] {
            add_member(&mut c, json!({ "name": name, "tmuxPaneId": pane, "backendType": "tmux" })).unwrap();
        }
        std::fs::write(&file, c.to_string()).unwrap();
        let record = dir.join(RECORD);
        // "reused" was ours in pane %3, then someone else took the name in pane %6.
        let ours = json!([
            { "team": "session-abc", "name": "ours-gone", "pane": "%7" },
            { "team": "session-abc", "name": "ours-live", "pane": "%8" },
            { "team": "session-abc", "name": "reused", "pane": "%3" },
            { "team": "../evil", "name": "x", "pane": "%1" }
        ]);
        std::fs::write(&record, ours.to_string()).unwrap();
        // helper's pane %5 is gone too, but helper is not Harness's.
        clean(&record, &dir.join("teams"), &HashSet::from(["%8".to_string()]));
        let names: Vec<String> = read_json(&file).unwrap()["members"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(names, ["team-lead", "helper", "ours-live", "reused"]);
        assert_eq!(read_json(&file).unwrap()["unknownTop"], json!({ "kept": true }));
        assert_eq!(read_json(&record).unwrap(), json!([{ "team": "session-abc", "name": "ours-live", "pane": "%8" }]));
    }
}
