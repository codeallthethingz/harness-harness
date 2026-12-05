//! Working trees, branches and open pull requests of the git repository at a folder. No Tauri.
//!
//! shortcut: runs `git` and `gh` by name, so a bundled app started from Finder may not find a
//! Homebrew install on its PATH; look them up in known locations if that bites.

use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub struct Worktree {
    path: String,
    /// None when the working tree has a detached HEAD.
    branch: Option<String>,
}

#[derive(Serialize)]
pub struct Branch {
    name: String,
    current: bool,
}

#[derive(Serialize)]
pub struct Repo {
    worktrees: Vec<Worktree>,
    branches: Vec<Branch>,
}

pub fn repo(cwd: &Path) -> Result<Repo, String> {
    let mut worktrees: Vec<Worktree> = Vec::new();
    for line in run("git", cwd, &["worktree", "list", "--porcelain"])?.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            worktrees.push(Worktree { path: path.into(), branch: None });
        } else if let (Some(b), Some(w)) = (line.strip_prefix("branch "), worktrees.last_mut()) {
            w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).into());
        }
    }
    let branches = run("git", cwd, &["branch", "--format=%(HEAD)%(refname:short)"])?
        .lines()
        // Skips the "(HEAD detached at …)" line git adds when no branch is checked out.
        .filter(|l| l.len() > 1 && !l[1..].starts_with('('))
        .map(|l| Branch { name: l[1..].into(), current: l.starts_with('*') })
        .collect();
    Ok(Repo { worktrees, branches })
}

/// Open pull requests as `gh` returns them: number, title, headRefName and url.
pub fn pull_requests(cwd: &Path) -> Result<Value, String> {
    let out = run("gh", cwd, &["pr", "list", "--state", "open", "--json", "number,title,headRefName,url"])?;
    serde_json::from_str(&out).map_err(|e| e.to_string())
}

fn run(program: &str, cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .env("GH_PROMPT_DISABLED", "1")
        .output()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound if !cwd.is_dir() => "This folder no longer exists.".to_string(),
            ErrorKind::NotFound => format!("`{program}` is not installed or not on the app's PATH."),
            _ => e.to_string(),
        })?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(if err.contains("not a git repository") {
        "Not a git repository.".into()
    } else if err.contains("gh auth login") {
        "`gh` is not signed in to GitHub.".into()
    } else if err.contains("remote") {
        "No GitHub remote.".into()
    } else {
        err.lines().next().unwrap_or("Failed.").trim().to_string()
    })
}
