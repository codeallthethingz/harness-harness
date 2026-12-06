//! The first-start check of what Harness needs on the Mac, the temporary Claude Code session that installs what is
//! missing, and the GitHub sign-in after it. No Tauri.
//!
//! Nothing here installs a program or signs in: the user, or that session with the user's approval, does. The one
//! thing written without asking is the `/deklonk` skill the Production rules name (install_skill).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;

/// The programs the app runs that macOS does not ship, in the order the setup page lists them. gh is
/// required as well: the pull request views run it, and every Orchestrator is told to open pull requests with it.
const PROGRAMS: &[&str] = &["claude", "tmux", "git", "gh"];
/// The checklist's item for Claude Code being signed in (the main login, which a new project starts on).
const CLAUDE_SIGN_IN: &str = "claude auth login";
/// The checklist's item for gh being signed in to GitHub.
const GH_SIGN_IN: &str = "gh auth login";

/// Set once a check finds everything, and never cleared, as the Mac window's setup page only shows at start:
/// a program removed later does not lock the app again until the next start.
static DONE: AtomicBool = AtomicBool::new(false);

/// Whether a check since the app started found everything. The phone is kept out until then (remote.rs).
pub fn done() -> bool {
    DONE.load(Ordering::Relaxed)
}

#[derive(serde::Serialize)]
pub struct Item {
    name: &'static str,
    found: bool,
}

#[derive(serde::Serialize)]
pub struct Check {
    items: Vec<Item>,
    /// Something was found only in a folder the app's PATH lacks, as when Homebrew or Claude Code was
    /// installed after the app started; the app can run it after a restart, when shell_path::fix adds the folder.
    restart: bool,
}

/// The app's PATH plus the folders installers put programs in, which may not have existed when the app started,
/// and the folder of Claude Code's older local install, which the shell reaches through an alias.
fn search_path() -> String {
    let mut path = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    for dir in crate::shell_path::install_dirs().into_iter().chain([format!("{home}/.claude/local")]) {
        if !path.split(':').any(|d| d == dir) {
            path = if path.is_empty() { dir } else { format!("{path}:{dir}") };
        }
    }
    path
}

/// The `/deklonk` skill, from skills/deklonk in this repository.
const DEKLONK: &str = include_str!("../../skills/deklonk/SKILL.md");

/// Writes the `/deklonk` skill to ~/.claude/skills when it is not there, at every start.
// shortcut: a Mac keeps the copy it first got, upgrade when the skill changes and installed copies must follow.
pub fn install_skill() -> std::io::Result<()> {
    // No HOME is an error rather than a path relative to the app's folder.
    let home = std::env::var("HOME").map_err(|e| std::io::Error::new(std::io::ErrorKind::NotFound, e))?;
    let dir = Path::new(&home).join(".claude/skills/deklonk");
    std::fs::create_dir_all(&dir)?;
    match std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join("SKILL.md")) {
        Ok(mut f) => std::io::Write::write_all(&mut f, DEKLONK.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// The first executable file named `name` in the folders of `path`.
fn find(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(name)).find(|p| {
        // fs::metadata follows symlinks, as Claude Code's own `claude` is one.
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Whether `cmd` exits 0 within 10 seconds; its output goes nowhere. A hang counts as failure, so one stuck
/// program cannot stop the page's checks.
fn succeeds(cmd: &mut Command) -> bool {
    let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// What is found now. Reads only this Mac (no network), but runs programs, so call it off the main thread.
/// `saved_accounts`: Harness has Claude accounts of its own (accounts.rs), which count as signed in.
pub fn check(saved_accounts: bool) -> Check {
    let app_path = std::env::var("PATH").unwrap_or_default();
    let path = search_path();
    let mut items = Vec::new();
    let mut restart = false;
    let mut found = |name: &'static str, at: Option<PathBuf>| {
        restart |= at.is_some() && find(name, &app_path).is_none();
        items.push(Item { name, found: at.is_some() });
        at
    };
    let claude = found("claude", find("claude", &path));
    // `claude auth status` exits 1 when signed out and reads only this Mac; its output (the account) goes nowhere.
    let signed_in = saved_accounts || claude.is_some_and(|c| succeeds(Command::new(c).args(["auth", "status"])));
    // macOS ships /usr/bin/git as a stub that asks to install the Command Line Tools; `xcode-select -p`
    // fails while they are missing (and finds Xcode.app when that is selected), and unlike the stub it opens no dialog.
    let tmux = find("tmux", &path);
    let git = find("git", &path)
        .filter(|p| p != Path::new("/usr/bin/git") || succeeds(Command::new("/usr/bin/xcode-select").arg("-p")));
    let gh = find("gh", &path);
    found("tmux", tmux);
    found("git", git);
    let gh = found("gh", gh);
    // `gh auth token` fails when no token is stored, and asks GitHub nothing, unlike `gh auth status`. Its output, the
    // token, goes nowhere.
    let gh_signed_in = gh.is_some_and(|gh| succeeds(Command::new(gh).args(["auth", "token"]).env("GH_PROMPT_DISABLED", "1")));
    items.insert(1, Item { name: CLAUDE_SIGN_IN, found: signed_in });
    items.push(Item { name: GH_SIGN_IN, found: gh_signed_in });
    if items.iter().all(|i| i.found) {
        DONE.store(true, Ordering::Relaxed);
    }
    Check { items, restart }
}

/// `claude` on the highest model, in `folder`, with the first prompt for the programs of `missing` that are on the
/// checklist; any other text in `missing` is dropped, so only the app's own words reach the prompt.
pub fn command(folder: &Path, missing: &[String]) -> Result<CommandBuilder, String> {
    let path = search_path();
    let claude = find("claude", &path).ok_or("Claude Code is not installed yet.")?;
    let programs: Vec<&str> = PROGRAMS.iter().copied().filter(|p| missing.iter().any(|m| m == p)).collect();
    let mut cmd = CommandBuilder::new(claude);
    // MODELS lists the highest model first.
    cmd.args(["--model", crate::tmux::MODELS[0]]);
    cmd.arg(prompt(&programs));
    cmd.cwd(folder);
    // So what Homebrew installs now is found by Claude Code's commands, though the app's PATH predates it.
    cmd.env("PATH", path);
    Ok(cmd)
}

/// `gh auth login` as it is, interactive: the user answers its questions and finishes in the browser.
pub fn gh_login(folder: &Path) -> Result<CommandBuilder, String> {
    let path = search_path();
    let gh = find("gh", &path).ok_or("The GitHub CLI is not installed yet.")?;
    let mut cmd = CommandBuilder::new(gh);
    cmd.args(["auth", "login"]);
    cmd.cwd(folder);
    cmd.env("PATH", path);
    Ok(cmd)
}

fn prompt(programs: &[&str]) -> String {
    let mut text = String::from(
        "You are running inside Harness, a Mac app that runs Claude Code sessions. This is a temporary session to set up this Mac. \
         Do only what is listed here, nothing else.\n",
    );
    if programs.is_empty() {
        text += "\nThere is nothing to install: Harness only needed Claude Code signed in, which the user has just done. \
                 Tell the user so, and that Harness moves on by itself.\n";
        return text;
    }
    let list = programs.iter().map(|p| format!("`{p}`")).collect::<Vec<_>>().join(", ");
    text += &format!(
        "\nHarness cannot find these programs: {list}. Install them the standard way for macOS, with Homebrew: \
         `brew install <name>` for each, after asking the user.\n\
         If `brew` is not installed, do not try to install it yourself: its installer needs the user's password. Tell the user \
         to open the Terminal app, run the official command from https://brew.sh:\n\
         /bin/bash -c \"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\"\n\
         enter their Mac password when it asks, and tell you when it has finished. Brew is then at /opt/homebrew/bin/brew.\n",
    );
    if programs.contains(&"gh") {
        text += "\nDo not sign in to GitHub: Harness runs `gh auth login` for the user itself after this session.\n";
    }
    text += "\nWhen done, check each program with `<name> --version` and tell the user the result. \
             Harness checks by itself and closes this session once everything is found.";
    text
}
