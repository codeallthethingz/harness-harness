//! Extra Claude accounts. Their names live in the settings table; their tokens (from `claude setup-token`) live
//! only in the macOS Keychain, written and read through `/usr/bin/security` with the token on its stdin or stdout,
//! never on a command line, where other processes could read it. No Tauri.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use rusqlite::Connection;

use crate::db;

const SERVICE: &str = "dev.harness.desktop.claude-token";
const SECURITY: &str = "/usr/bin/security";
/// Settings key of the saved names, a JSON array in the order they were added.
const NAMES: &str = "claude_accounts";
/// Settings key of the paused names, a JSON array: saved accounts Automatic skips.
const PAUSED: &str = "claude_accounts_paused";
/// The main login where an account name is expected (`tmux::start_worker`, usage.rs); a name cannot hold `@`.
pub const MAIN: &str = "@main";
/// The choice that means: the first account in `order` with usage left (see `pick`).
pub const AUTO: &str = "@auto";

impl db::Project {
    /// What `pick` starts its sessions on: Automatic when it is on for the project, else its saved account.
    pub fn choice(&self) -> Option<&str> {
        if self.automatic { Some(AUTO) } else { self.account.as_deref() }
    }
}

/// Automatic's order: the main login, then the saved accounts not paused, as Settings lists them.
pub fn order(c: &Connection) -> Result<Vec<String>, String> {
    let paused = paused(c)?;
    Ok(all_order(c)?.into_iter().filter(|n| !paused.contains(n)).collect())
}

/// The main login, then every saved account, paused or not.
pub fn all_order(c: &Connection) -> Result<Vec<String>, String> {
    Ok(std::iter::once(MAIN.to_string()).chain(names(c)?).collect())
}

/// The account a project's session starts on for its saved choice (`None` or "" for the main login): for Automatic,
/// the first in `order` not at a limit, or when all are, the one whose usage comes back first.
pub fn pick(c: &Connection, choice: Option<&str>, usage: &Path) -> Result<String, String> {
    Ok(match choice.filter(|a| !a.is_empty()) {
        None => MAIN.into(),
        Some(AUTO) => {
            let now = crate::usage::now();
            let order = order(c)?;
            let until = |a: &String| crate::usage::limited_until(usage, a, now);
            match order.iter().find(|a| until(*a).is_none()) {
                Some(a) => a.clone(),
                None => order.iter().min_by_key(|a| until(*a)).cloned().unwrap_or_else(|| MAIN.into()),
            }
        }
        Some(name) => name.into(),
    })
}

/// The token for `account`, None for the main login.
pub fn token_for(account: &str) -> Result<Option<String>, String> {
    (account != MAIN).then(|| token(account)).transpose()
}

pub fn names(c: &Connection) -> Result<Vec<String>, String> {
    let saved = db::get_setting(c, NAMES)?;
    Ok(saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()?.unwrap_or_default())
}

fn save_names(c: &Connection, names: &[String]) -> Result<(), String> {
    db::set_setting(c, NAMES, &serde_json::to_string(names).map_err(|e| e.to_string())?)
}

/// Names of the saved accounts that Automatic skips.
pub fn paused(c: &Connection) -> Result<Vec<String>, String> {
    let saved = db::get_setting(c, PAUSED)?;
    Ok(saved.map(|v| serde_json::from_str(&v).map_err(|e| e.to_string())).transpose()?.unwrap_or_default())
}

/// Pauses or resumes a saved account. The main login cannot be paused, so Automatic always has an account.
pub fn set_paused(c: &Connection, name: &str, on: bool) -> Result<(), String> {
    if !names(c)?.iter().any(|n| n == name) {
        return Err(format!("There is no saved account named {name}."));
    }
    let mut list: Vec<String> = paused(c)?.into_iter().filter(|n| n != name).collect();
    if on {
        list.push(name.to_string());
    }
    db::set_setting(c, PAUSED, &serde_json::to_string(&list).map_err(|e| e.to_string())?)
}

/// Trims `name` and checks it is 1 to 32 letters, digits, `-`, `_` or `.`, so it needs no quoting in the
/// `security` command it is written into.
fn validate_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 32 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return Err("Give the account a name of 1 to 32 letters, digits, \"-\", \"_\" or \".\", with no spaces.".into());
    }
    Ok(name)
}

/// Trims `token` and checks it looks like one: 20 to 500 of the characters tokens are made of. The error never
/// contains the token.
fn validate_token(token: &str) -> Result<&str, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("Paste the token.".into());
    }
    if !(20..=500).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~+/=".contains(&b)) {
        return Err("That does not look like a token. Copy the whole token `claude setup-token` prints, and nothing else.".into());
    }
    Ok(token)
}

/// Saves the token in the Keychain under `name`, then adds `name` to the list.
pub fn add(c: &Connection, name: &str, token: &str) -> Result<(), String> {
    let name = validate_name(name)?;
    let token = validate_token(token)?;
    let mut list = names(c)?;
    if list.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        return Err(format!("There is already an account named {name}."));
    }
    // `-i` reads commands from stdin. Output is dropped: an error from `security` could quote the line.
    let mut child = Command::new(SECURITY)
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run {SECURITY}: {e}"))?;
    // -U replaces an item a removal left behind.
    let line = format!("add-generic-password -U -s \"{SERVICE}\" -a \"{name}\" -w \"{token}\"\n");
    let written = child.stdin.take().map(|mut s| s.write_all(line.as_bytes()));
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    if !ok || !matches!(written, Some(Ok(()))) {
        return Err("The Keychain did not save the token.".into());
    }
    list.push(name.to_string());
    save_names(c, &list)
}

/// Deletes the token from the Keychain and the name from the list. Refused while a project uses the account.
pub fn remove(c: &Connection, name: &str) -> Result<(), String> {
    let users: Vec<String> = db::list_projects(c, true)?
        .into_iter()
        .filter(|p| p.account.as_deref() == Some(name))
        .map(|p| p.name)
        .collect();
    if !users.is_empty() {
        return Err(format!(
            "{} use{} this account. Switch {} to another account in the project's settings first.",
            users.join(", "),
            if users.len() == 1 { "s" } else { "" },
            if users.len() == 1 { "it" } else { "them" },
        ));
    }
    let out = Command::new(SECURITY)
        .args(["delete-generic-password", "-s", SERVICE, "-a", name])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not run {SECURITY}: {e}"))?;
    // 44: no such item, which is the state wanted.
    if !out.status.success() && out.status.code() != Some(44) {
        return Err("The Keychain did not delete the token.".into());
    }
    if paused(c)?.iter().any(|n| n == name) {
        set_paused(c, name, false)?;
    }
    let list: Vec<String> = names(c)?.into_iter().filter(|n| n != name).collect();
    save_names(c, &list)
}

/// The account's token, read from the Keychain; an error naming the account if it is not there.
pub fn token(name: &str) -> Result<String, String> {
    let missing = || {
        format!(
            "The token of the Claude account {name} is not in the Keychain, so the session was not started. \
             Switch the project to another account in its settings, or remove the account in Settings and add it again."
        )
    };
    let out = Command::new(SECURITY)
        .args(["find-generic-password", "-s", SERVICE, "-a", name, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| missing())?;
    let token = String::from_utf8(out.stdout).map_err(|_| missing())?;
    // Checked again because it goes into a tmux command (see `tmux::set_account`) and the item may have been edited.
    if !out.status.success() {
        return Err(missing());
    }
    validate_token(&token).map(String::from).map_err(|_| missing())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_account_leaves_the_order_but_not_the_full_list() {
        let c = db::open(":memory:").unwrap();
        save_names(&c, &["a".into(), "b".into()]).unwrap();
        set_paused(&c, "a", true).unwrap();
        assert_eq!(order(&c).unwrap(), [MAIN, "b"]);
        assert_eq!(all_order(&c).unwrap(), [MAIN, "a", "b"]);
        assert!(set_paused(&c, MAIN, true).is_err());
        set_paused(&c, "a", false).unwrap();
        assert_eq!(order(&c).unwrap(), [MAIN, "a", "b"]);
    }
}
