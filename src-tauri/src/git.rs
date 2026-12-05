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
}

#[derive(Serialize)]
pub struct Branch {
    name: String,
}

/// The repository's linked working trees (less the main one) and its local branches, less the default branch.
#[derive(Serialize)]
pub struct Repo {
    worktrees: Vec<Worktree>,
    branches: Vec<Branch>,
}

/// The default branch is the one `origin/HEAD` points at; without that ref (no remote, or never set),
/// `main` and `master` are both taken as default.
pub fn repo(cwd: &Path) -> Result<Repo, String> {
    let worktrees = run("git", cwd, &["worktree", "list", "--porcelain"])?
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        // The first entry is always the main working tree (or the bare directory); only linked ones are listed.
        .skip(1)
        .map(|path| Worktree { path: path.into() })
        .collect();
    let default = run("git", cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .ok()
        .and_then(|r| r.trim().strip_prefix("origin/").map(String::from));
    let is_default = |l: &str| match &default {
        Some(d) => l == d,
        None => l == "main" || l == "master",
    };
    let branches = run("git", cwd, &["branch", "--format=%(refname:short)"])?
        .lines()
        // Skips the "(HEAD detached at …)" line git adds when no branch is checked out.
        .filter(|l| !l.is_empty() && !l.starts_with('(') && !is_default(l))
        .map(|l| Branch { name: l.into() })
        .collect();
    Ok(Repo { worktrees, branches })
}

/// Open pull requests as `gh` returns them (number, title, headRefName, url), with `checks` in place
/// of gh's statusCheckRollup.
pub fn pull_requests(cwd: &Path) -> Result<Value, String> {
    let fields = "number,title,headRefName,url,statusCheckRollup";
    // shortcut: gh lists at most 30 open pull requests by default; raise `--limit` if a repository has more.
    let out = run("gh", cwd, &["pr", "list", "--state", "open", "--json", fields])?;
    let mut prs: Vec<Value> = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    for pr in &mut prs {
        let rollup = pr.as_object_mut().and_then(|o| o.remove("statusCheckRollup"));
        let author = pr.as_object_mut().and_then(|o| o.remove("author"));
    // If the login can't be read, `mine` is false and GitHub's refusal shows instead.
    pr["mine"] = viewer(cwd).is_ok_and(|me| author.is_some_and(|a| a["login"] == me.as_str())).into();
    pr["checks"] = checks(rollup.as_ref().and_then(Value::as_array).map_or(&[], |v| v));
    }
    Ok(Value::Array(prs))
}

/// Reduces a pull request's check runs and commit statuses to `{state, failing}`: state is pending,
/// passed, failed or none (no checks), failing the names of up to three failed checks. A failure
/// wins over checks still running: the build is already broken, so it is worth looking at now.
fn checks(rollup: &[Value]) -> Value {
    let (mut pending, mut failing) = (false, Vec::new());
    for c in rollup {
        let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
        // A commit status has a state; a check run has a status, then a conclusion once completed.
        let state = if c["__typename"] == "StatusContext" {
            s("state")
        } else if s("status") != "COMPLETED" {
            "PENDING".into()
        } else {
            s("conclusion")
        };
        match state.as_str() {
            "PENDING" | "EXPECTED" => pending = true,
            // Neutral, skipped and stale (abandoned by GitHub) checks neither pass nor fail.
            "SUCCESS" | "NEUTRAL" | "SKIPPED" | "STALE" => {}
            // FAILURE, ERROR, CANCELLED, TIMED_OUT, ACTION_REQUIRED, STARTUP_FAILURE, or a value
            // GitHub adds later: anything not known to be fine.
            _ => failing.push(c["name"].as_str().or(c["context"].as_str()).unwrap_or("?").to_string()),
        }
    }
    let state = match () {
        _ if rollup.is_empty() => "none",
        _ if !failing.is_empty() => "failed",
        _ if pending => "pending",
        _ => "passed",
    };
    failing.truncate(3);
    serde_json::json!({ "state": state, "failing": failing })
}

fn run(program: &str, cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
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

/// One pull request's number, title, body, headRefName, headRefOid, baseRefName, url, state, isDraft, mergeable and
/// mergeStateStatus as `gh pr view` returns them, with `reviewRequested`: whether review is asked of the `gh` user, `mine`: whether
/// the `gh` user wrote it, `checks` as `pull_requests` gives it and
/// `diff`: the unified diff `gh pr diff` prints. The diff is parsed by the front end, which draws it.
pub fn pull_request_diff(cwd: &Path, number: u32) -> Result<Value, String> {
    let n = number.to_string();
    let fields = "number,title,body,headRefName,headRefOid,baseRefName,url,state,isDraft,mergeable,mergeStateStatus,statusCheckRollup,author";
    let out = run("gh", cwd, &["pr", "view", &n, "--json", fields])?;
    let mut pr: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let rollup = pr.as_object_mut().and_then(|o| o.remove("statusCheckRollup"));
    let author = pr.as_object_mut().and_then(|o| o.remove("author"));
    // If the login can't be read, `mine` is false and GitHub's refusal shows instead.
    pr["mine"] = viewer(cwd).is_ok_and(|me| author.is_some_and(|a| a["login"] == me.as_str())).into();
    pr["checks"] = checks(rollup.as_ref().and_then(Value::as_array).map_or(&[], |v| v));
    // Fetched after headRefOid, so the diff may be newer than it; then the merge is refused, which is safe.
    pr["diff"] = run("gh", cwd, &["pr", "diff", &n, "--color", "never"])?.into();
    // review-requested also matches a team the user is on; GitHub drops the request once they review.
    let requested = run("gh", cwd, &["pr", "list", "--search", "review-requested:@me", "--state", "open", "--json", "number", "--limit", "100"]);
    pr["reviewRequested"] = requested
        .ok()
        .and_then(|out| serde_json::from_str::<Vec<Value>>(&out).ok())
        .is_some_and(|prs| prs.iter().any(|p| p["number"] == number))
        .into();
    Ok(pr)
}

/// Approves the pull request on GitHub with the body "LGTM".
pub fn approve_pull_request(cwd: &Path, number: u32) -> Result<(), String> {
    run("gh", cwd, &["pr", "review", &number.to_string(), "--approve", "--body", "LGTM"]).map(|_| ())
}

/// The login `gh` is signed in as.
fn viewer(cwd: &Path) -> Result<String, String> {
    run("gh", cwd, &["api", "user", "--jq", ".login"]).map(|s| s.trim().to_string())
}

/// Adds the `gh` user as a reviewer of the pull request, then approves it with the body "LGTM".
/// `gh pr edit --add-reviewer` takes no "@me", so the login is looked up first.
pub fn add_reviewer_and_approve(cwd: &Path, number: u32) -> Result<(), String> {
    let me = viewer(cwd)?;
    run("gh", cwd, &["pr", "edit", &number.to_string(), "--add-reviewer", &me])?;
    approve_pull_request(cwd, number)
}

/// Squash-merges the pull request on GitHub. No --delete-branch: it also switches the local checkout,
/// which would change files under a running session. `head` is the commit whose diff was shown;
/// GitHub refuses the merge if the branch has moved past it.
pub fn merge_pull_request(cwd: &Path, number: u32, head: &str) -> Result<(), String> {
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid head commit.".into());
    }
    run("gh", cwd, &["pr", "merge", &number.to_string(), "--squash", "--match-head-commit", head]).map(|_| ()).map_err(|e| {
        if e.contains("Head branch was modified") {
            "The branch has new commits. Review the updated changes, then merge again.".into()
        } else {
            e
        }
    })
}

/// The pull request's GitHub page, asked of `gh` rather than taken from the window, so only that is opened.
pub fn pull_request_url(cwd: &Path, number: u32) -> Result<String, String> {
    let url = run("gh", cwd, &["pr", "view", &number.to_string(), "--json", "url", "--jq", ".url"])?;
    let url = url.trim();
    if !url.starts_with("https://") {
        return Err("This pull request has no web address.".into());
    }
    Ok(url.into())
}

/// `owner/name` of every GitHub repository the signed-in `gh` user owns, then of each of their
/// organisations. An organisation whose list fails (SSO not authorised, say) is skipped.
///
/// shortcut: at most 200 repositories per owner, fetched one owner after another, once each time the
/// dialog opens; page through them or cache the list if someone has more or it gets slow.
pub fn repo_suggestions(home: &Path) -> Result<Vec<String>, String> {
    let list = |owner: Option<&str>| {
        let mut args = vec!["repo", "list"];
        args.extend(owner);
        args.extend(["--limit", "200", "--json", "nameWithOwner", "--jq", ".[].nameWithOwner"]);
        run("gh", home, &args)
    };
    let mut out = list(None)?;
    for org in run("gh", home, &["org", "list"])?.lines().filter(|l| !l.is_empty()) {
        out += &list(Some(org)).unwrap_or_default();
    }
    Ok(out.lines().map(String::from).collect())
}

/// The folder name a clone of `repo` gets, if `repo` is `owner/name` or an https, git@ or ssh clone
/// URL. Anything else, including text starting with `-` or holding whitespace, is refused.
pub fn repo_name(repo: &str) -> Result<&str, String> {
    let bad = || format!("Enter owner/name or a clone URL (https://, git@ or ssh://), not \"{repo}\".");
    let word = |s: &str| !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if repo.starts_with('-') || repo.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad());
    }
    let name = if ["https://", "git@", "ssh://"].iter().any(|p| repo.starts_with(p)) {
        let last = repo.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or("");
        last.strip_suffix(".git").unwrap_or(last)
    } else {
        match repo.split_once('/') {
            Some((owner, name)) if word(owner) && word(name) => name,
            _ => return Err(bad()),
        }
    };
    if word(name) { Ok(name) } else { Err(bad()) }
}

/// Clones `repo` into `dest` with `gh repo clone`, never waiting for input: no stdin, no gh or git
/// prompts, and ssh in batch mode. A failure gives the last line gh or git printed.
pub fn clone(repo: &str, dest: &Path) -> Result<(), String> {
    let out = Command::new("gh")
        .arg("repo")
        .arg("clone")
        .arg("--")
        .arg(repo)
        .arg(dest)
        .stdin(Stdio::null())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .output()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => "`gh` is not installed or not on the app's PATH.".to_string(),
            _ => e.to_string(),
        })?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("Cloning failed.").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::repo_name;

    #[test]
    fn repo_names() {
        assert_eq!(repo_name("acme/widgets"), Ok("widgets"));
        assert_eq!(repo_name("https://github.com/acme/widgets.git"), Ok("widgets"));
        assert_eq!(repo_name("https://github.com/acme/widgets/"), Ok("widgets"));
        assert_eq!(repo_name("git@github.com:acme/widgets.git"), Ok("widgets"));
        assert_eq!(repo_name("ssh://git@github.com/acme/widgets"), Ok("widgets"));
        for bad in ["", "widgets", "-acme/widgets", "acme/../x", "acme/a b", "a/b/c", "file:///x", "ext::sh", "https://x/..", "acme/.."] {
            assert!(repo_name(bad).is_err(), "{bad}");
        }
    }
}
