//! Personas: the teammate types the Orchestrator starts sub-agents as. Each is a Claude Code agent definition
//! (name, description, model, a short tool list, and instructions that replace the default system prompt), so a
//! teammate starts with a much smaller context than one with every tool. The defaults are the files in
//! `personas/` in this repository, copied into the settings table at first start; the table holds the user's edits.
//! The JSON for `claude --agents` is written to the data folder, where `harness teammate` (teammate.rs) starts them.
//! No Tauri.

use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::db;

/// The settings key of the user's personas and guide, with what each default came from (`Store`, as JSON).
const KEY: &str = "persona_store";

/// The shipped project nav buttons, as (id, label). A button's id is its `Ask` kind in the frontend and stays when
/// the user renames it; the personas name buttons by id.
const DEFAULT_BUTTONS: &[(&str, &str)] = &[("bug", "Bug"), ("feature", "Feature"), ("research", "Conversation")];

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
- No persona (a teammate started with the Agent tool, with every tool): a task that needs the browser, a skill, or tools from an MCP server.";

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Persona {
    pub name: String,
    pub description: String,
    /// One of `tmux::MODELS`, or empty for the model of the session that starts it.
    pub model: String,
    /// Comma-separated tool names; empty for every tool.
    pub tools: String,
    /// The ids of the nav buttons (`Store::buttons`) whose requests this persona takes.
    pub buttons: Vec<String>,
    pub body: String,
}

/// A project nav button that sends a request to the Orchestrator.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Button {
    pub id: String,
    pub label: String,
}

pub fn default_buttons() -> Vec<Button> {
    DEFAULT_BUTTONS.iter().map(|(id, label)| Button { id: (*id).into(), label: (*label).into() }).collect()
}

/// What the database holds. A default's base is the shipped text the user's copy was last brought up to date with;
/// a default with a base but no persona of its name was deleted by the user and stays deleted.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Store {
    pub personas: Vec<Persona>,
    pub guide: String,
    pub bases: BTreeMap<String, Persona>,
    pub guide_base: String,
    /// Shipped defaults newer than their base, for personas the user changed: shown in Settings until they choose.
    pub newer: BTreeMap<String, Persona>,
    pub newer_guide: Option<String>,
    /// The nav buttons, in the order the nav bar shows them, with the same bases as the personas. Absent in a store
    /// saved before buttons could be edited, so they default to empty and reconcile adds the shipped ones.
    #[serde(default)]
    pub buttons: Vec<Button>,
    #[serde(default)]
    pub button_bases: BTreeMap<String, Button>,
}

/// Reads a persona file: `key: value` frontmatter lines between `---` lines, then the body. A value in double quotes
/// is read as a JSON string.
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

pub fn defaults() -> Vec<Persona> {
    DEFAULTS.iter().filter_map(|t| parse(t)).collect()
}

/// Brings `stored` up to date with the shipped defaults; None (nothing stored yet) gives the defaults. A default whose
/// shipped text changed replaces the user's copy while that copy still equals its base, and otherwise waits in
/// `newer` for the user to choose. A deleted default stays deleted; a default new in this version is added.
/// A button changed by the user keeps their copy, with no newer default offered.
pub fn reconcile(shipped: &[Persona], shipped_guide: &str, shipped_buttons: &[Button], stored: Option<Store>) -> Store {
    let Some(mut s) = stored else {
        return Store {
            personas: shipped.to_vec(),
            guide: shipped_guide.into(),
            bases: shipped.iter().map(|d| (d.name.clone(), d.clone())).collect(),
            guide_base: shipped_guide.into(),
            buttons: shipped_buttons.to_vec(),
            button_bases: shipped_buttons.iter().map(|d| (d.id.clone(), d.clone())).collect(),
            ..Store::default()
        };
    };
    update(shipped, |p| &p.name, &mut s.personas, &mut s.bases, &mut s.newer);
    update(shipped_buttons, |b| &b.id, &mut s.buttons, &mut s.button_bases, &mut BTreeMap::new());
    if s.guide == shipped_guide || s.guide == s.guide_base {
        s.guide = shipped_guide.into();
        s.guide_base = shipped_guide.into();
        s.newer_guide = None;
    } else if s.guide_base != shipped_guide {
        s.newer_guide = Some(shipped_guide.into());
    } else {
        s.newer_guide = None;
    }
    s
}

/// Brings the user's `mine` up to date with the `shipped` defaults, each known by `key`; see `reconcile`.
fn update<T: Clone + PartialEq>(shipped: &[T], key: fn(&T) -> &String, mine: &mut Vec<T>, bases: &mut BTreeMap<String, T>, newer: &mut BTreeMap<String, T>) {
    for d in shipped {
        let k = key(d);
        let i = mine.iter().position(|p| key(p) == k);
        match (i, bases.get(k)) {
            (None, Some(_)) => continue, // deleted by the user
            (None, None) => mine.push(d.clone()),
            (Some(i), b) if mine[i] == *d || b == Some(d) => {}
            (Some(i), Some(b)) if mine[i] == *b => mine[i] = d.clone(),
            // Changed by the user, or one of theirs that a new default is named like.
            (Some(_), _) => {
                newer.insert(k.clone(), d.clone());
                continue;
            }
        }
        newer.remove(k);
        bases.insert(k.clone(), d.clone());
    }
}

fn load_store(c: &Connection) -> Result<Option<Store>, String> {
    db::get_setting(c, KEY)?.map(|json| serde_json::from_str(&json).map_err(|e| e.to_string())).transpose()
}

fn write_store(c: &Connection, s: &Store) -> Result<(), String> {
    db::set_setting(c, KEY, &serde_json::to_string(s).map_err(|e| e.to_string())?)
}

/// Run at each app start: seeds the database on the first, and brings it up to date with this version's defaults.
pub fn sync(c: &Connection) -> Result<Store, String> {
    let stored = load_store(c)?;
    let s = reconcile(&defaults(), DEFAULT_GUIDE, &default_buttons(), stored.clone());
    if stored.as_ref() != Some(&s) {
        write_store(c, &s)?;
    }
    Ok(s)
}

pub fn load(c: &Connection) -> Result<Store, String> {
    Ok(load_store(c)?.unwrap_or_else(|| reconcile(&defaults(), DEFAULT_GUIDE, &default_buttons(), None)))
}

/// Saves the user's personas, guide and buttons. `pending` names the newer defaults the user has not chosen for yet, and
/// `guide_pending` says the same of the guide; for each newer default no longer pending, the choice was made (the
/// user's copy or the new default is in `personas`), so it becomes the base.
pub fn save(c: &Connection, personas: Vec<Persona>, guide: &str, buttons: Vec<Button>, pending: &[String], guide_pending: bool) -> Result<(), String> {
    let mut s = load(c)?;
    let chosen: Vec<String> = s.newer.keys().filter(|n| !pending.contains(n)).cloned().collect();
    for name in chosen {
        if let Some(d) = s.newer.remove(&name) {
            s.bases.insert(name, d);
        }
    }
    if !guide_pending {
        if let Some(g) = s.newer_guide.take() {
            s.guide_base = g;
        }
    }
    s.personas = personas;
    s.guide = guide.into();
    s.buttons = buttons;
    write_store(c, &s)
}

/// The JSON for Claude Code's `--agents`: each persona's description, instructions, and its model and tools when set.
/// The buttons stay in Harness.
pub fn agents_json(personas: &[Persona]) -> String {
    let all: serde_json::Map<String, serde_json::Value> = personas
        .iter()
        .map(|p| {
            let mut a = serde_json::json!({ "description": p.description, "prompt": p.body });
            if !p.model.is_empty() {
                a["model"] = p.model.clone().into();
            }
            let tools: Vec<&str> = p.tools.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
            if !tools.is_empty() {
                a["tools"] = tools.into();
            }
            (p.name.clone(), a)
        })
        .collect();
    serde_json::Value::Object(all).to_string()
}

/// Checks what the settings dialog sends before it is saved.
pub fn validate(personas: &[Persona], buttons: &[Button], models: &[&str]) -> Result<(), String> {
    for (i, b) in buttons.iter().enumerate() {
        if b.id.is_empty() || b.label.trim().is_empty() || b.label.contains('\n') {
            return Err("Each button needs a label of one line.".into());
        }
        if buttons[..i].iter().any(|c| c.id == b.id || c.label.trim() == b.label.trim()) {
            return Err(format!("Two buttons are named {}.", b.label.trim()));
        }
    }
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
        if let Some(b) = p.buttons.iter().find(|b| !buttons.iter().any(|c| &c.id == *b)) {
            return Err(format!("The persona {} names an unknown button, {b}.", p.name));
        }
    }
    Ok(())
}

/// The Orchestrator's rules for starting teammates as personas with `start` (the `harness teammate` command and the
/// data folder, quoted), with the guide and the list. Empty with no personas.
pub fn rules(personas: &[Persona], guide: &str, start: &str) -> String {
    if personas.is_empty() {
        return String::new();
    }
    let list: Vec<String> = personas.iter().map(|p| format!("- `{}`: {}", p.name, p.description)).collect();
    format!(
        r#"## Personas
- Start every teammate as one of the personas below with the Bash tool, giving the persona, the task's name and the working folder the teammate works in, with its brief on standard input:
  ```
  {start} coder fix-login-timeout /path/to/working/tree <<'BRIEF'
  The brief.
  BRIEF
  ```
  The name is in lower case with hyphens. Harness opens the teammate's tmux pane beside yours, sizes and colours it, adds it to your team and prints its pane. Do not resize or colour that pane yourself. A persona sets the teammate's model, its instructions and a short list of tools, so it starts with a much smaller context. This overrides any rule above about how to start a sub-agent and which model it uses.
- Message a teammate, and shut it down, with `SendMessage` to its name, as with any teammate. It reports to you the same way.
- Use the Agent tool, with no `subagent_type`, only for a task that needs the browser, a skill, or tools from an MCP server, as a persona's tool list leaves those out.
- A research agent is still named `research-<topic>`.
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

    fn named(name: &str, body: &str) -> Persona {
        Persona { name: name.into(), description: "d".into(), model: String::new(), tools: String::new(), buttons: Vec::new(), body: body.into() }
    }

    fn reconcile_p(shipped: &[Persona], guide: &str, stored: Option<Store>) -> Store {
        reconcile(shipped, guide, &[], stored)
    }

    fn button(id: &str, label: &str) -> Button {
        Button { id: id.into(), label: label.into() }
    }

    #[test]
    fn an_added_button_is_accepted_and_an_unknown_one_refused() {
        let mut p = named("a", "x");
        p.buttons = vec!["b-1".into()];
        let mut buttons = default_buttons();
        assert_eq!(validate(&[p.clone()], &buttons, &[]).unwrap_err(), "The persona a names an unknown button, b-1.");
        buttons.push(button("b-1", "Docs"));
        validate(&[p.clone()], &buttons, &[]).unwrap();
        // Personas name a button by id, so a rename leaves them pointing at it.
        buttons[3].label = "Documentation".into();
        validate(&[p], &buttons, &[]).unwrap();
        buttons.push(button("b-2", " Documentation"));
        assert!(validate(&[], &buttons, &[]).is_err());
    }

    #[test]
    fn a_deleted_default_button_stays_deleted_and_a_renamed_one_is_kept() {
        let mut s = reconcile(&[], "g", &default_buttons(), None);
        s.buttons.remove(0);
        s.buttons[0].label = "Idea".into();
        let mut shipped = default_buttons();
        shipped[2].label = "Talk".into();
        let s = reconcile(&[], "g", &shipped, Some(s));
        assert_eq!(s.buttons, [button("feature", "Idea"), button("research", "Talk")]);
        // A store saved before buttons existed gets the shipped ones.
        let old: Store = serde_json::from_str(r#"{"personas":[],"guide":"g","bases":{},"guide_base":"g","newer":{},"newer_guide":null}"#).unwrap();
        assert_eq!(reconcile(&[], "g", &shipped, Some(old)).buttons, shipped);
    }

    #[test]
    fn defaults_parse_and_validate() {
        let all = defaults();
        assert_eq!(all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["coder", "simple-coder", "researcher"]);
        validate(&all, &default_buttons(), crate::tmux::MODELS).unwrap();
    }

    #[test]
    fn agents_json_leaves_out_empty_model_and_tools() {
        let mut p = named("a", "Do it.");
        p.tools = "Bash, Read".into();
        let v: serde_json::Value = serde_json::from_str(&agents_json(&[p, named("b", "x")])).unwrap();
        assert_eq!(v["a"], serde_json::json!({ "description": "d", "prompt": "Do it.", "tools": ["Bash", "Read"] }));
        assert_eq!(v["b"], serde_json::json!({ "description": "d", "prompt": "x" }));
    }

    #[test]
    fn first_load_seeds_the_defaults_with_their_bases() {
        let s = reconcile_p(&[named("a", "1")], "g1", None);
        assert_eq!(s.personas, [named("a", "1")]);
        assert_eq!(s.bases["a"], named("a", "1"));
        assert_eq!((s.guide.as_str(), s.guide_base.as_str()), ("g1", "g1"));
    }

    #[test]
    fn an_update_replaces_unchanged_copies_and_waits_on_changed_ones() {
        let old = reconcile_p(&[named("a", "1"), named("b", "1")], "g1", None);
        let mut mine = old.clone();
        mine.personas[1].body = "mine".into();
        mine.guide = "my guide".into();
        let s = reconcile_p(&[named("a", "2"), named("b", "2")], "g2", Some(mine));
        assert_eq!(s.personas, [named("a", "2"), named("b", "mine")]);
        assert_eq!(s.bases["a"], named("a", "2"));
        assert_eq!(s.bases["b"], named("b", "1"));
        assert_eq!(s.newer.keys().collect::<Vec<_>>(), ["b"]);
        assert_eq!((s.guide.as_str(), s.newer_guide.as_deref()), ("my guide", Some("g2")));
        // The same version again changes nothing.
        assert_eq!(reconcile_p(&[named("a", "2"), named("b", "2")], "g2", Some(s.clone())), s);
        // Unchanged guide follows the update.
        let s = reconcile_p(&[named("a", "1")], "g2", Some(old));
        assert_eq!((s.guide.as_str(), s.guide_base.as_str(), s.newer_guide.as_deref()), ("g2", "g2", None));
    }

    #[test]
    fn a_deleted_default_stays_deleted_and_a_new_one_is_added() {
        let mut s = reconcile_p(&[named("a", "1"), named("b", "1")], "g", None);
        s.personas.remove(0);
        let s = reconcile_p(&[named("a", "2"), named("b", "1"), named("c", "1")], "g", Some(s));
        assert_eq!(s.personas, [named("b", "1"), named("c", "1")]);
        assert!(s.newer.is_empty());
        assert_eq!(s.bases["c"], named("c", "1"));
    }

    #[test]
    fn a_copy_edited_to_match_the_new_default_takes_it_as_its_base() {
        let mut s = reconcile_p(&[named("a", "1")], "g", None);
        s.personas[0].body = "2".into();
        let s = reconcile_p(&[named("a", "2")], "g", Some(s));
        assert!(s.newer.is_empty());
        assert_eq!(s.bases["a"], named("a", "2"));
    }
}
