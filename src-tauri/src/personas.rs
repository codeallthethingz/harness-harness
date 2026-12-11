//! Personas: the agent types queue workers and conversations run as (queue.rs). Each is a Claude Code agent definition
//! (name, description, model, a short tool list, and instructions that replace the default system prompt), so an
//! agent starts with a much smaller context than one with every tool. The defaults are the files in
//! `prompts/personas/` in this repository, copied into the settings table at first start; the table holds the user's edits.
//! The JSON for `claude --agents` is written to the data folder, where each worker's command reads it.
//! No Tauri.

use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::db;

/// The settings key of the user's personas, with what each default came from (`Store`, as JSON).
const KEY: &str = "persona_store";

const DEFAULTS: &[&str] = &[
    include_str!("../../prompts/personas/coder.md"),
    include_str!("../../prompts/personas/simple-coder.md"),
    include_str!("../../prompts/personas/chat.md"),
];

/// Defaults no longer shipped: the conversation personas that `chat` replaced.
const RETIRED: &[&str] = &["researcher", "actor"];

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Persona {
    pub name: String,
    pub description: String,
    /// One of `tmux::MODELS`, or empty for the model of the session that starts it.
    pub model: String,
    /// Comma-separated tool names; empty for every tool.
    pub tools: String,
    pub body: String,
}

/// What the database holds. A default's base is the shipped text the user's copy was last brought up to date with;
/// a default with a base but no persona of its name was deleted by the user and stays deleted. A store saved while
/// projects had request buttons also holds `buttons` and `button_bases`, and each persona its `buttons`, and one saved
/// by older versions holds `guide`, `guide_base` and `newer_guide`: unread.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Store {
    pub personas: Vec<Persona>,
    pub bases: BTreeMap<String, Persona>,
    /// Shipped defaults newer than their base, for personas the user changed: shown in Settings until they choose.
    pub newer: BTreeMap<String, Persona>,
}

/// Reads a persona file: `key: value` frontmatter lines between `---` lines, then the body. A value in double quotes
/// is read as a JSON string.
pub fn parse(text: &str) -> Option<Persona> {
    let (head, body) = text.strip_prefix("---\n")?.split_once("\n---\n")?;
    let mut p = Persona { name: String::new(), description: String::new(), model: String::new(), tools: String::new(), body: body.trim().to_string() };
    for line in head.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let value = if value.starts_with('"') { serde_json::from_str(value).ok()? } else { value.to_string() };
        match key.trim() {
            "name" => p.name = value,
            "description" => p.description = value,
            "model" => p.model = value,
            "tools" => p.tools = value,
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
/// `newer` for the user to choose. A deleted default stays deleted; a default new in this version is added. A retired
/// default goes while the user's copy still equals its base; a changed copy stays as one of the user's own.
pub fn reconcile(shipped: &[Persona], stored: Option<Store>) -> Store {
    let Some(mut s) = stored else {
        return Store {
            personas: shipped.to_vec(),
            bases: shipped.iter().map(|d| (d.name.clone(), d.clone())).collect(),
            ..Store::default()
        };
    };
    for name in RETIRED {
        if let Some(b) = s.bases.remove(*name) {
            s.personas.retain(|p| *p != b);
        }
        s.newer.remove(*name);
    }
    update(shipped, |p| &p.name, &mut s.personas, &mut s.bases, &mut s.newer);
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
    let s = reconcile(&defaults(), stored.clone());
    if stored.as_ref() != Some(&s) {
        write_store(c, &s)?;
    }
    Ok(s)
}

pub fn load(c: &Connection) -> Result<Store, String> {
    Ok(load_store(c)?.unwrap_or_else(|| reconcile(&defaults(), None)))
}

/// Saves the user's personas. `pending` names the newer defaults the user has not chosen for yet; for each newer
/// default no longer pending, the choice was made (the user's copy or the new default is in `personas`), so it
/// becomes the base.
pub fn save(c: &Connection, personas: Vec<Persona>, pending: &[String]) -> Result<(), String> {
    let mut s = load(c)?;
    let chosen: Vec<String> = s.newer.keys().filter(|n| !pending.contains(n)).cloned().collect();
    for name in chosen {
        if let Some(d) = s.newer.remove(&name) {
            s.bases.insert(name, d);
        }
    }
    s.personas = personas;
    write_store(c, &s)
}

/// The JSON for Claude Code's `--agents`: each persona's description, instructions, and its model and tools when set.
pub fn agents_json(personas: &[Persona]) -> String {
    let all: serde_json::Map<String, serde_json::Value> = personas
        .iter()
        .map(|p| {
            let mut a = serde_json::json!({ "description": p.description, "prompt": p.body });
            if !p.model.is_empty() {
                a["model"] = p.model.clone().into();
            }
            let mut tools: Vec<&str> = p.tools.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
            if !tools.is_empty() {
                // A tools list is the agent's whole tool set; question blocks and skills are always available.
                for t in ["AskUserQuestion", "Skill"] {
                    if !tools.contains(&t) {
                        tools.push(t);
                    }
                }
                a["tools"] = tools.into();
            }
            (p.name.clone(), a)
        })
        .collect();
    serde_json::Value::Object(all).to_string()
}

/// Checks what the settings dialog sends before it is saved.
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
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, body: &str) -> Persona {
        Persona { name: name.into(), description: "d".into(), model: String::new(), tools: String::new(), body: body.into() }
    }

    #[test]
    fn defaults_parse_and_validate() {
        let all = defaults();
        assert_eq!(all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["coder", "simple-coder", "chat"]);
        validate(&all, crate::tmux::MODELS).unwrap();
    }

    #[test]
    fn agents_json_leaves_out_empty_model_and_tools() {
        let mut p = named("a", "Do it.");
        p.tools = "Bash, Read".into();
        let v: serde_json::Value = serde_json::from_str(&agents_json(&[p, named("b", "x")])).unwrap();
        assert_eq!(v["a"], serde_json::json!({ "description": "d", "prompt": "Do it.", "tools": ["Bash", "Read", "AskUserQuestion", "Skill"] }));
        assert_eq!(v["b"], serde_json::json!({ "description": "d", "prompt": "x" }));
    }

    #[test]
    fn agents_json_does_not_add_ask_user_question_twice() {
        let mut p = named("a", "x");
        p.tools = "Bash, AskUserQuestion".into();
        let v: serde_json::Value = serde_json::from_str(&agents_json(&[p])).unwrap();
        assert_eq!(v["a"]["tools"], serde_json::json!(["Bash", "AskUserQuestion", "Skill"]));
    }

    #[test]
    fn agents_json_does_not_add_skill_twice() {
        let mut p = named("a", "x");
        p.tools = "Bash, Skill".into();
        let v: serde_json::Value = serde_json::from_str(&agents_json(&[p])).unwrap();
        assert_eq!(v["a"]["tools"], serde_json::json!(["Bash", "Skill", "AskUserQuestion"]));
    }

    #[test]
    fn first_load_seeds_the_defaults_with_their_bases() {
        let s = reconcile(&[named("a", "1")], None);
        assert_eq!(s.personas, [named("a", "1")]);
        assert_eq!(s.bases["a"], named("a", "1"));
    }

    #[test]
    fn an_update_replaces_unchanged_copies_and_waits_on_changed_ones() {
        let old = reconcile(&[named("a", "1"), named("b", "1")], None);
        let mut mine = old.clone();
        mine.personas[1].body = "mine".into();
        let s = reconcile(&[named("a", "2"), named("b", "2")], Some(mine));
        assert_eq!(s.personas, [named("a", "2"), named("b", "mine")]);
        assert_eq!(s.bases["a"], named("a", "2"));
        assert_eq!(s.bases["b"], named("b", "1"));
        assert_eq!(s.newer.keys().collect::<Vec<_>>(), ["b"]);
        // The same version again changes nothing.
        assert_eq!(reconcile(&[named("a", "2"), named("b", "2")], Some(s.clone())), s);
    }

    #[test]
    fn a_deleted_default_stays_deleted_and_a_new_one_is_added() {
        let mut s = reconcile(&[named("a", "1"), named("b", "1")], None);
        s.personas.remove(0);
        let s = reconcile(&[named("a", "2"), named("b", "1"), named("c", "1")], Some(s));
        assert_eq!(s.personas, [named("b", "1"), named("c", "1")]);
        assert!(s.newer.is_empty());
        assert_eq!(s.bases["c"], named("c", "1"));
    }

    #[test]
    fn a_copy_edited_to_match_the_new_default_takes_it_as_its_base() {
        let mut s = reconcile(&[named("a", "1")], None);
        s.personas[0].body = "2".into();
        let s = reconcile(&[named("a", "2")], Some(s));
        assert!(s.newer.is_empty());
        assert_eq!(s.bases["a"], named("a", "2"));
    }

    #[test]
    fn retired_defaults_go_unless_the_user_changed_them() {
        let mut s = reconcile(&[named("researcher", "1"), named("actor", "1"), named("chat", "1")], None);
        s.personas[1].body = "mine".into();
        s.newer.insert("actor".into(), named("actor", "2"));
        let s = reconcile(&[named("chat", "1")], Some(s));
        assert_eq!(s.personas, [named("actor", "mine"), named("chat", "1")]);
        assert_eq!(s.bases.keys().collect::<Vec<_>>(), ["chat"]);
        assert!(s.newer.is_empty());
    }
}
