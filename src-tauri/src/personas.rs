//! Personas: the teammate types the Orchestrator starts sub-agents as. Each is a Claude Code agent definition
//! (name, description, model, a short tool list, and instructions that replace the default system prompt), so a
//! teammate starts with a much smaller context than one with every tool. The defaults are the files in
//! `personas/` in this repository; the user's edits are saved in the settings table. Each persona is written to
//! `~/.claude/agents/<name>.md`, where the Agent tool's `subagent_type` finds it. No Tauri.

use std::path::Path;

use rusqlite::Connection;

use crate::db;

/// The settings keys of the saved personas (JSON) and of the "When to use each persona" text.
const KEY: &str = "personas";
const GUIDE_KEY: &str = "persona_guide";

/// The project nav buttons a persona can serve, as the frontend's `Ask` kinds.
pub const BUTTONS: &[&str] = &["bug", "feature", "research"];

/// The line that marks an agent file as written by Harness; files without it are the user's own and never touched.
const MARKER: &str = "# Written by Harness from its settings. Edit this persona in Harness; changes made here are replaced.";

const DEFAULTS: &[&str] = &[
    include_str!("../../personas/coder.md"),
    include_str!("../../personas/simple-coder.md"),
    include_str!("../../personas/researcher.md"),
];

pub const DEFAULT_GUIDE: &str = "\
- coder: any code change that is not a small tweak. New features, bug fixes whose cause is not yet known, refactors, \
and anything that touches more than two files.
- simple-coder: wording, styling, or a tweak in one or two files, when your brief can name the lines to change. If it \
reports that the task is bigger, give it to a coder.
- researcher: questions to investigate and conversations with the user (a `Research:` message, a research agent or a \
research panel). It reads and searches but never edits files.
- No persona (the default teammate, every tool): a task that needs the browser, a skill, or tools from an MCP server.";

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Persona {
    pub name: String,
    pub description: String,
    /// One of `tmux::MODELS`, or empty for the model of the session that starts it.
    pub model: String,
    /// Comma-separated tool names; empty for every tool.
    pub tools: String,
    /// The nav buttons (`BUTTONS`) whose requests this persona takes.
    pub buttons: Vec<String>,
    pub body: String,
}

/// Reads an agent file: `key: value` frontmatter lines between `---` lines, then the body. A value in double quotes
/// is read as a JSON string, as `render` writes the description.
pub fn parse(text: &str) -> Option<Persona> {
    let (head, body) = text.strip_prefix("---\n")?.split_once("\n---\n")?;
    let mut p = Persona { name: String::new(), description: String::new(), model: String::new(), tools: String::new(), buttons: Vec::new(), body: body.trim().to_string() };
    for line in head.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let value = if value.starts_with('"') { serde_json::from_str(value).ok()? } else { value.to_string() };
        match key.trim() {
            "name" => p.name = value,
            "description" => p.description = value,
            "model" => p.model = value,
            "tools" => p.tools = value,
            "buttons" => p.buttons = value.split(',').map(|b| b.trim().to_string()).filter(|b| !b.is_empty()).collect(),
            _ => {}
        }
    }
    (!p.name.is_empty()).then_some(p)
}

/// The agent file Harness installs: the frontmatter Claude Code reads, the marker, then the body. The buttons stay
/// in Harness.
pub fn render(p: &Persona) -> String {
    let mut head = format!("name: {}\ndescription: {}\n", p.name, serde_json::to_string(&p.description).unwrap_or_default());
    if !p.model.is_empty() {
        head += &format!("model: {}\n", p.model);
    }
    if !p.tools.trim().is_empty() {
        head += &format!("tools: {}\n", p.tools.trim());
    }
    format!("---\n{head}{MARKER}\n---\n{}\n", p.body.trim())
}

pub fn defaults() -> Vec<Persona> {
    DEFAULTS.iter().filter_map(|t| parse(t)).collect()
}

/// The saved personas, or the defaults when none were ever saved.
pub fn load(c: &Connection) -> Result<Vec<Persona>, String> {
    match db::get_setting(c, KEY)? {
        Some(json) => serde_json::from_str(&json).map_err(|e| e.to_string()),
        None => Ok(defaults()),
    }
}

pub fn load_guide(c: &Connection) -> Result<String, String> {
    Ok(db::get_setting(c, GUIDE_KEY)?.unwrap_or_else(|| DEFAULT_GUIDE.into()))
}

pub fn save(c: &Connection, personas: &[Persona], guide: &str) -> Result<(), String> {
    db::set_setting(c, KEY, &serde_json::to_string(personas).map_err(|e| e.to_string())?)?;
    db::set_setting(c, GUIDE_KEY, guide)
}

/// Checks what the settings dialog sends before it is saved or written to disk.
pub fn validate(personas: &[Persona], models: &[&str]) -> Result<(), String> {
    for (i, p) in personas.iter().enumerate() {
        let ok_name = !p.name.is_empty() && p.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !ok_name {
            return Err(format!("The persona name \"{}\" may hold only lower-case letters, digits and hyphens.", p.name));
        }
        if personas[..i].iter().any(|q| q.name == p.name) {
            return Err(format!("Two personas are named {}.", p.name));
        }
        if p.description.trim().is_empty() || p.description.contains('\n') {
            return Err(format!("The persona {} needs a description of one line.", p.name));
        }
        if !p.model.is_empty() && !models.contains(&p.model.as_str()) {
            return Err(format!("The persona {} has an unknown model, {}.", p.name, p.model));
        }
        if p.tools.contains('\n') {
            return Err(format!("The tools of the persona {} must be on one line.", p.name));
        }
        if let Some(b) = p.buttons.iter().find(|b| !BUTTONS.contains(&b.as_str())) {
            return Err(format!("The persona {} names an unknown button, {b}.", p.name));
        }
    }
    Ok(())
}

/// Writes each persona to `dir/<name>.md` and removes the files Harness wrote for personas no longer in the list.
/// A file without the marker is the user's own: it is never changed or removed, and a persona with its name is an
/// error, found before anything is written.
pub fn install(dir: &Path, personas: &[Persona]) -> Result<(), String> {
    let ours = |path: &Path| std::fs::read_to_string(path).is_ok_and(|t| t.lines().any(|l| l == MARKER));
    for p in personas {
        let path = dir.join(format!("{}.md", p.name));
        if path.exists() && !ours(&path) {
            return Err(format!("{} already exists and was not written by Harness. Rename the persona {}.", path.display(), p.name));
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        if path.extension().is_some_and(|e| e == "md") && !personas.iter().any(|p| p.name == stem) && ours(&path) {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
    }
    for p in personas {
        let path = dir.join(format!("{}.md", p.name));
        let text = render(p);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&path, text).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// The Orchestrator's rules for starting teammates as personas, with the guide and the list. Empty with no personas.
pub fn rules(personas: &[Persona], guide: &str) -> String {
    if personas.is_empty() {
        return String::new();
    }
    let list: Vec<String> = personas.iter().map(|p| format!("- `{}`: {}", p.name, p.description)).collect();
    format!(
        r#"## Personas
- Start every sub-agent and teammate with one of the personas below as `subagent_type`, and the task's name as `name`, for example `subagent_type: "coder", name: "fix-login-timeout"`. A persona sets the agent's model, its instructions and a short list of tools, so it starts with a much smaller context. Do not pass `model` as well. This overrides any rule above about which model a sub-agent uses.
- The exception: a task that needs the browser, a skill, or tools from an MCP server gets the default teammate, with no `subagent_type`, as a persona's tool list leaves those out.
- A research agent is still named `research-<topic>` and still gets its own pane, whichever persona it uses.
- A message from the Harness app may end with a line naming the personas for that request. Pick one of them.

### When to use each persona
{}

### The personas
{}"#,
        guide.trim(),
        list.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-personas-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_parse_and_survive_a_render() {
        let all = defaults();
        assert_eq!(all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["coder", "simple-coder", "researcher"]);
        validate(&all, crate::tmux::MODELS).unwrap();
        for p in &all {
            let back = parse(&render(p)).unwrap();
            // The buttons are not written to the agent file.
            assert_eq!(back, Persona { buttons: Vec::new(), ..p.clone() });
        }
    }

    #[test]
    fn a_description_with_a_colon_is_quoted() {
        let p = Persona { description: "Use when: small".into(), ..defaults()[0].clone() };
        assert!(render(&p).contains("description: \"Use when: small\"\n"));
        assert_eq!(parse(&render(&p)).unwrap().description, "Use when: small");
    }

    #[test]
    fn install_touches_only_files_harness_wrote() {
        let dir = temp_dir("install");
        let mine = "---\nname: mine\n---\nThe user's own.\n";
        std::fs::write(dir.join("mine.md"), mine).unwrap();
        let all = defaults();
        install(&dir, &all).unwrap();
        assert!(dir.join("coder.md").exists());

        // Deleting a persona removes its file; the user's file stays.
        install(&dir, &all[1..]).unwrap();
        assert!(!dir.join("coder.md").exists());
        assert_eq!(std::fs::read_to_string(dir.join("mine.md")).unwrap(), mine);

        // A persona named like the user's file is refused, and nothing is written.
        let clash = Persona { name: "mine".into(), ..all[0].clone() };
        assert!(install(&dir, &[all[0].clone(), clash]).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("mine.md")).unwrap(), mine);
        assert!(!dir.join("coder.md").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
