//! The first-start check of what Harness needs on the Mac, and the temporary Claude Code session that
//! installs what is missing. No Tauri.
//!
//! Nothing here installs anything: the user, or that session with the user's approval, does.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use portable_pty::CommandBuilder;

/// The programs the app runs that macOS does not ship, in the order the setup page lists them. gh is
/// required as well: the pull request views run it, and every Orchestrator is told to open pull requests with it.
const PROGRAMS: &[&str] = &["claude", "tmux", "git", "gh"];
/// The checklist's item for gh being signed in to GitHub.
const GH_SIGN_IN: &str = "gh auth login";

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

/// The app's PATH plus the folders installers put programs in, which may not have existed when the app started.
fn search_path() -> String {
    let mut path = std::env::var("PATH").unwrap_or_default();
    for dir in crate::shell_path::install_dirs() {
        if !path.split(':').any(|d| d == dir) {
            path = if path.is_empty() { dir } else { format!("{path}:{dir}") };
        }
    }
    path
}

/// The first executable file named `name` in the folders of `path`.
fn find(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(name)).find(|p| {
        // fs::metadata follows symlinks, as Claude Code's own `claude` is one.
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

fn succeeds(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// What is found now. Reads only this Mac (no network), but runs programs, so call it off the main thread.
pub fn check() -> Check {
    let app_path = std::env::var("PATH").unwrap_or_default();
    let path = search_path();
    let mut items = Vec::new();
    let mut restart = false;
    let mut gh = None;
    for &name in PROGRAMS {
        // macOS ships /usr/bin/git as a stub that asks to install the Command Line Tools; `xcode-select -p`
        // fails while they are missing, and unlike the stub it opens no dialog.
        let at = find(name, &path).filter(|p| {
            name != "git" || p != Path::new("/usr/bin/git") || succeeds(Command::new("/usr/bin/xcode-select").arg("-p"))
        });
        restart |= at.is_some() && find(name, &app_path).is_none();
        items.push(Item { name, found: at.is_some() });
        if name == "gh" {
            gh = at;
        }
    }
    // `gh auth token` fails when no token is stored, and asks GitHub nothing, unlike `gh auth status`. Its output, the
    // token, goes to Stdio::null.
    let signed_in = gh.is_some_and(|gh| succeeds(Command::new(gh).args(["auth", "token"]).env("GH_PROMPT_DISABLED", "1")));
    items.push(Item { name: GH_SIGN_IN, found: signed_in });
    Check { items, restart }
}

/// `claude` on the highest model, in `folder`, with the first prompt for the items of `missing` that are on the
/// checklist; any other text in `missing` is dropped, so only the app's own words reach the prompt.
pub fn command(folder: &Path, missing: &[String]) -> Result<CommandBuilder, String> {
    let path = search_path();
    let claude = find("claude", &path).ok_or("Claude Code is not installed yet.")?;
    let missing: Vec<&str> =
        PROGRAMS.iter().chain([&GH_SIGN_IN]).copied().filter(|p| missing.iter().any(|m| m == p)).collect();
    let mut cmd = CommandBuilder::new(claude);
    // MODELS lists the highest model first.
    cmd.args(["--model", crate::tmux::MODELS[0]]);
    cmd.arg(prompt(&missing));
    cmd.cwd(folder);
    // So what Homebrew installs now is found by Claude Code's commands, though the app's PATH predates it.
    cmd.env("PATH", path);
    Ok(cmd)
}

fn prompt(missing: &[&str]) -> String {
    let programs: Vec<&str> = missing.iter().copied().filter(|m| *m != GH_SIGN_IN).collect();
    let mut text = String::from(
        "You are running inside Harness, a Mac app that runs Claude Code sessions. This is a temporary session to set up this Mac. \
         Do only what is listed here, nothing else.\n",
    );
    if !programs.is_empty() {
        let list = programs.iter().map(|p| format!("`{p}`")).collect::<Vec<_>>().join(", ");
        text += &format!(
            "\nHarness cannot find these programs: {list}. Install them the standard way for macOS, with Homebrew: \
             `brew install <name>` for each, after asking the user.\n\
             If `brew` is not installed, do not try to install it yourself: its installer needs the user's password. Tell the user \
             to open the Terminal app, run the official command from https://brew.sh:\n\
             /bin/bash -c \"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\"\n\
             enter their Mac password when it asks, and tell you when it has finished. Brew is then at /opt/homebrew/bin/brew.\n",
        );
    }
    if missing.contains(&GH_SIGN_IN) {
        text += "\n`gh` must be signed in to GitHub. Signing in is interactive, so the user does it, not you: tell them to run \
                 `gh auth login` in the Terminal app, answer its questions and finish in the browser it opens, then tell you.\n";
    }
    text += "\nWhen done, check each program with `<name> --version`";
    if missing.contains(&GH_SIGN_IN) {
        text += " and the sign-in with `gh auth status`";
    }
    text += ", and tell the user the result. Harness checks by itself and closes this session once everything is found.";
    text
}
