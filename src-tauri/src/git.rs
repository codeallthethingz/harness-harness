//! Working trees, branches and open pull requests of the git repository at a folder. No Tauri.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub struct Worktree {
    pub path: String,
    /// The branch checked out there; None when the working tree is detached.
    pub branch: Option<String>,
}

#[derive(Serialize)]
pub struct Branch {
    name: String,
}

/// The repository's linked working trees (less the main one) and its local branches, less the default branch.
#[derive(Serialize)]
pub struct Repo {
    pub worktrees: Vec<Worktree>,
    branches: Vec<Branch>,
}

/// The default branch is the one `origin/HEAD` points at; without that ref (no remote, or never set),
/// `main` and `master` are both taken as default.
pub fn repo(cwd: &Path) -> Result<Repo, String> {
    // Porcelain output is one blank-line-separated block per working tree.
    let worktrees = run("git", cwd, &["worktree", "list", "--porcelain"])?
        .split("\n\n")
        .filter_map(|b| {
            let path = b.lines().find_map(|l| l.strip_prefix("worktree "))?;
            let branch = b.lines().find_map(|l| l.strip_prefix("branch refs/heads/")).map(String::from);
            Some(Worktree { path: path.into(), branch })
        })
        // The first entry is always the main working tree (or the bare directory); only linked ones are listed.
        .skip(1)
        .collect();
    let default = default_branch(cwd);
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

/// The branch `origin/HEAD` points at, if that ref is set.
pub fn default_branch(cwd: &Path) -> Option<String> {
    run("git", cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .ok()
        .and_then(|r| r.trim().strip_prefix("origin/").map(String::from))
}

/// Open pull requests as `gh` returns them (number, title, headRefName, headRefOid, baseRefName, url, isDraft, mergeable, mergeStateStatus), with `checks` in
/// place of gh's statusCheckRollup, `reviewer`: whether the `gh` user is asked to review it or has reviewed it,
/// `mine`: whether they wrote it, and `involved`: either (all false if the login can't be read).
/// At most 30 s old, for the page; see `pull_requests_within`.
pub fn pull_requests(cwd: &Path) -> Result<Value, String> {
    pull_requests_within(cwd, Duration::from_secs(30))
}

/// `pull_requests`, answered without a call if the repository's last answer is younger than `max_age`.
/// Every caller (the Mac window, the phone page, a loop on the Mac) and every folder of the repository
/// share that answer. A call costs 4 of GitHub's 5,000 GraphQL points an hour.
pub fn pull_requests_within(cwd: &Path, max_age: Duration) -> Result<Value, String> {
    cached(cwd, "prs", max_age, || fetch_pull_requests(cwd))
}

fn fetch_pull_requests(cwd: &Path) -> Result<Value, String> {
    let fields = "number,title,headRefName,headRefOid,baseRefName,url,isDraft,mergeable,mergeStateStatus,statusCheckRollup,author,reviewRequests,latestReviews";
    // shortcut: at most 200 open pull requests (35 take about 3 s and 120 KB); page if a repository has more.
    let out = run("gh", cwd, &["pr", "list", "--state", "open", "--limit", "200", "--json", fields])?;
    let mut prs: Vec<Value> = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let me = viewer(cwd).ok();
    let is_me = |v: &Value| me.is_some() && v["login"].as_str() == me.as_deref();
    for pr in &mut prs {
        let mut take = |k: &str| pr.as_object_mut().and_then(|o| o.remove(k)).unwrap_or(Value::Null);
        let (rollup, author, requests, reviews) = (take("statusCheckRollup"), take("author"), take("reviewRequests"), take("latestReviews"));
        // shortcut: a review requested from a team I am on does not count (a team has no login, and its
        // members cost an API call per team); look them up if that hides pull requests I should see.
        let reviewer = requests.as_array().is_some_and(|a| a.iter().any(is_me))
            || reviews.as_array().is_some_and(|a| a.iter().any(|r| is_me(&r["author"])));
        pr["reviewer"] = reviewer.into();
        pr["mine"] = is_me(&author).into();
        pr["involved"] = (reviewer || is_me(&author)).into();
        pr["checks"] = checks(rollup.as_array().map_or(&[], |v| v), &pr["headRefOid"]);
    }
    Ok(Value::Array(prs))
}

/// When each head commit (`headRefOid`) was first read; see `NOT_YET_REPORTED`.
static FIRST_SEEN: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);

/// How long after a commit is first read no checks still means "not reported yet": GitHub attaches a pushed
/// commit's check runs a few seconds after the push, and until then they would read as none, which counts as ready.
/// shortcut: in a repository without checks a new commit spins this long first; ask GitHub whether the repository
/// runs checks on pull requests if that delay bothers.
const NOT_YET_REPORTED: Duration = Duration::from_secs(120);

/// Reduces a pull request's check runs and commit statuses (on head commit `head`) to `{state, failing, running}`:
/// state is pending, passed, failed or none (no checks, and the commit was first read over `NOT_YET_REPORTED` ago),
/// failing the names of up to three failed checks, running the names of all checks still running. A failure wins over checks still running in
/// `state`: the build is already broken, so it is worth looking at now.
pub(crate) fn checks(rollup: &[Value], head: &Value) -> Value {
    let (mut running, mut failing) = (Vec::new(), Vec::new());
    for c in rollup {
        match run_state(c) {
            "running" => running.push(check_name(c)),
            "passed" => {}
            _ => failing.push(check_name(c)),
        }
    }
    let state = match () {
        _ if rollup.is_empty() => {
            let mut seen = FIRST_SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let first = *seen.entry(head.as_str().unwrap_or("").to_string()).or_insert_with(Instant::now);
            if first.elapsed() < NOT_YET_REPORTED { "pending" } else { "none" }
        }
        _ if !failing.is_empty() => "failed",
        _ if !running.is_empty() => "pending",
        _ => "passed",
    };
    failing.truncate(3);
    serde_json::json!({ "state": state, "failing": failing, "running": running })
}

fn check_name(c: &Value) -> String {
    c["name"].as_str().or(c["context"].as_str()).unwrap_or("?").to_string()
}

/// A check run's or commit status's state as GitHub gives it: a commit status has a state; a check run has a
/// status, then a conclusion once completed.
fn raw_state(c: &Value) -> &str {
    let s = |k: &str| c[k].as_str().unwrap_or("");
    if c["__typename"] == "StatusContext" {
        s("state")
    } else if s("status") != "COMPLETED" {
        "PENDING"
    } else {
        s("conclusion")
    }
}

/// A check run's or commit status's state: running, passed or failed.
fn run_state(c: &Value) -> &'static str {
    match raw_state(c) {
        "PENDING" | "EXPECTED" => "running",
        // Neutral, skipped and stale (abandoned by GitHub) checks neither pass nor fail.
        "SUCCESS" | "NEUTRAL" | "SKIPPED" | "STALE" => "passed",
        // FAILURE, ERROR, CANCELLED, TIMED_OUT, ACTION_REQUIRED, STARTUP_FAILURE, or a value
        // GitHub adds later: anything not known to be fine.
        _ => "failed",
    }
}

/// One `{name, state, result, step}` per check run and commit status: state is running, passed or failed; result,
/// for display, also tells skipped (skipped, neutral or stale) and cancelled apart; and step the step a running
/// GitHub Actions job is on, which `step` reads from the job id in its `detailsUrl`; else the name.
pub(crate) fn runs(rollup: &[Value], step: impl Fn(&str) -> Option<String>) -> Value {
    rollup
        .iter()
        .map(|c| {
            let (name, state) = (check_name(c), run_state(c));
            let job = c["detailsUrl"].as_str().and_then(|u| u.split("/job/").nth(1)).and_then(|j| j.split(['/', '?', '#']).next());
            let step = job.filter(|j| state == "running" && !j.is_empty() && j.bytes().all(|b| b.is_ascii_digit())).and_then(&step);
            let result = match raw_state(c) {
                "SKIPPED" | "NEUTRAL" | "STALE" => "skipped",
                "CANCELLED" => "cancelled",
                _ => state,
            };
            serde_json::json!({ "name": name, "state": state, "result": result, "step": step.unwrap_or_else(|| name.clone()), "startedAt": c["startedAt"], "completedAt": c["completedAt"] })
        })
        .collect()
}

/// The last answer of each polled `gh` read, under `"{kind} {repository}"`. Each entry has its own lock,
/// held while `gh` runs, so callers that arrive during a call wait for its answer instead of calling again.
type Slot = Arc<Mutex<Option<(Instant, Result<Value, String>)>>>;
static CACHE: LazyLock<Mutex<HashMap<String, Slot>>> = LazyLock::new(Mutex::default);

/// One name for every folder of the same GitHub repository: its remotes' URLs and the remote `gh` was told
/// to use, as git's config lists them (shared by a repository's working trees, equal in two clones of it).
/// A folder without remotes is its own repository.
fn repo_key(cwd: &Path) -> String {
    match run("git", cwd, &["config", "--get-regexp", r"^remote\..*\.(url|gh-resolved)$"]) {
        Ok(out) => {
            let mut lines: Vec<String> = out.lines().map(str::to_lowercase).collect();
            lines.sort();
            lines.join("\n")
        }
        Err(_) => cwd.to_string_lossy().into_owned(),
    }
}

fn slot(cwd: &Path, kind: &str) -> Slot {
    let key = format!("{kind} {}", repo_key(cwd));
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_default().clone()
}

/// `fetch`'s answer for the repository at `cwd`, or the last one if it is younger than `max_age`.
/// Errors are kept too (a folder that is not on GitHub stays that way), except GitHub's hourly limit:
/// while it lasts, `limit` answers and nothing is fetched.
fn cached(cwd: &Path, kind: &str, max_age: Duration, fetch: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    limited()?;
    let slot = slot(cwd, kind);
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, value)) = slot.as_ref() {
        if at.elapsed() < max_age {
            return value.clone();
        }
    }
    // A caller that waited for the lock while the limit was reached does not try again.
    limited()?;
    let value = limit(cwd, fetch());
    if limited().is_ok() {
        *slot = Some((Instant::now(), value.clone()));
    }
    value
}

/// Drops the repository's cached pull request list, after the user changed a pull request, so the next
/// poll shows the change.
fn forget(cwd: &Path) {
    let key = format!("prs {}", repo_key(cwd));
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
}

/// Calls `forget` when dropped: at the end of an action that changed a pull request, however it ended.
struct Forget<'a>(&'a Path);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        forget(self.0)
    }
}

/// Until when (seconds since 1970) GitHub refuses this login's GraphQL calls; 0 when it does not.
static LIMITED_UNTIL: Mutex<u64> = Mutex::new(0);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Err with the sentence the page shows while GitHub's hourly limit is used up.
fn limited() -> Result<(), String> {
    let until = *LIMITED_UNTIL.lock().unwrap_or_else(|e| e.into_inner());
    if now() >= until {
        return Ok(());
    }
    // `date -r` is the macOS form; the app runs only there.
    let at = run("date", Path::new("/"), &["-r", &until.to_string(), "+%H:%M"]).map(|t| t.trim().to_string());
    let at = at.unwrap_or_else(|_| format!("in {} minutes", (until - now()).div_ceil(60)));
    Err(format!("GitHub's hourly limit for this login is used up; pull requests refresh again at {at}."))
}

/// `result`, except that GitHub's rate-limit refusal stops the polled reads until the limit resets
/// (`limited` then gives the reason).
fn limit<T>(cwd: &Path, result: Result<T, String>) -> Result<T, String> {
    match result {
        Err(e) if e.to_lowercase().contains("rate limit") => {
            let until = limit_reset(cwd).filter(|&t| t > now()).unwrap_or(now() + 60);
            *LIMITED_UNTIL.lock().unwrap_or_else(|e| e.into_inner()) = until;
            Err(limited().err().unwrap_or(e))
        }
        r => r,
    }
}

/// When GitHub's GraphQL limit for this login resets, from the headers of a refused request (free while
/// refused); None if the limit is not used up (another limit, such as too many requests a minute).
fn limit_reset(cwd: &Path) -> Option<u64> {
    let out = Command::new("gh")
        .args(["api", "-i", "graphql", "-f", "query={viewer{login}}"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .env("GH_PROMPT_DISABLED", "1")
        .output()
        .ok()?;
    let head = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let header = |name: &str| head.lines().find_map(|l| l.strip_prefix(name)).and_then(|v| v.trim().parse::<u64>().ok());
    (header("x-ratelimit-remaining:")? == 0).then(|| header("x-ratelimit-reset:")).flatten()
}

pub(crate) fn run(program: &str, cwd: &Path, args: &[&str]) -> Result<String, String> {
    run_bytes(program, cwd, args).map(|out| String::from_utf8_lossy(&out).into_owned())
}

/// `run`, keeping stdout as bytes, for output that is not text.
fn run_bytes(program: &str, cwd: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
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
        return Ok(out.stdout);
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(if err.contains("not a git repository") {
        "Not a git repository.".into()
    } else if err.contains("gh auth login") {
        "`gh` is not signed in to GitHub.".into()
    } else if err.contains("no git remotes") {
        "No GitHub remote.".into()
    } else {
        err.lines().next().unwrap_or("Failed.").trim().to_string()
    })
}

/// One pull request's number, title, body, headRefName, headRefOid, baseRefName, url, state, isDraft, mergeable, autoMergeRequest,
/// mergeStateStatus, createdAt and author (`{login, name}`) as `gh pr view` returns them, with `autoMergeAllowed`: whether the
/// repository allows auto-merge, `reviewRequested`: whether review is
/// asked of the `gh` user, `mine`: whether the `gh` user wrote it, `reviewers` as `reviewers` gives it (null if that call failed),
/// `checks` as `pull_requests` gives it, plus `runs` as `runs` gives it, and
/// `diff`: the unified diff `gh pr diff` prints. The diff is parsed by the front end, which draws it.
pub fn pull_request_diff(cwd: &Path, number: u32) -> Result<Value, String> {
    let n = number.to_string();
    let fields = "number,title,body,headRefName,headRefOid,baseRefName,url,state,isDraft,mergeable,mergeStateStatus,statusCheckRollup,author,autoMergeRequest,createdAt";
    limited()?;
    let out = limit(cwd, run("gh", cwd, &["pr", "view", &n, "--json", fields]))?;
    let mut pr: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let rollup = pr.as_object_mut().and_then(|o| o.remove("statusCheckRollup"));
    // If the login can't be read, `mine` is false and GitHub's refusal shows instead.
    pr["mine"] = viewer(cwd).is_ok_and(|me| pr["author"]["login"] == me.as_str()).into();
    pr["reviewers"] = reviewers(cwd, &n).unwrap_or(Value::Null);
    let rollup = rollup.as_ref().and_then(Value::as_array).map_or(&[][..], |v| v);
    pr["checks"] = checks(rollup, &pr["headRefOid"]);
    // One REST call per running Actions job, for its current step; only here, not in the list poll.
    pr["checks"]["runs"] = runs(rollup, |job| {
        let path = format!("repos/{{owner}}/{{repo}}/actions/jobs/{job}");
        let out = run("gh", cwd, &["api", &path, "--jq", r#"[.steps[]? | select(.status == "in_progress") | .name][0] // """#]).ok()?;
        Some(out.trim().to_string()).filter(|s| !s.is_empty())
    });
    // Fetched after headRefOid, so the diff may be newer than it; then the merge is refused, which is safe.
    // The REST form of `gh pr diff`, which first looks the pull request up with a GraphQL call.
    pr["diff"] = run("gh", cwd, &["api", "-H", "Accept: application/vnd.github.diff", &format!("repos/{{owner}}/{{repo}}/pulls/{n}")])?.into();
    // review-requested also matches a team the user is on; GitHub drops the request once they review.
    // A search for the repository, not this pull request, so a minute's answer serves every one opened.
    let requested = cached(cwd, "requested", Duration::from_secs(60), || {
        let out = run("gh", cwd, &["pr", "list", "--search", "review-requested:@me", "--state", "open", "--json", "number", "--limit", "100"])?;
        serde_json::from_str(&out).map_err(|e| e.to_string())
    });
    // Whether the repository allows auto-merge; a repository setting, so asked once an hour, not per pull request.
    let allowed = cached(cwd, "auto-merge", Duration::from_secs(3600), || {
        // GraphQL, not `gh repo view` (older gh lacks the field) or REST (it leaves allow_auto_merge out for non-admins).
        let query = "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){autoMergeAllowed}}";
        let out = run("gh", cwd, &["api", "graphql", "-F", "owner={owner}", "-F", "name={repo}", "-f", &format!("query={query}"), "--jq", ".data.repository.autoMergeAllowed"])?;
        serde_json::from_str(out.trim()).map_err(|e| e.to_string())
    });
    pr["autoMergeAllowed"] = (allowed.ok() == Some(Value::Bool(true))).into();
    pr["reviewRequested"] = requested.ok().and_then(|v| v.as_array().map(|prs| prs.iter().any(|p| p["number"] == number))).unwrap_or(false).into();
    Ok(pr)
}

/// Largest image `pull_request_image` returns.
const IMAGE_MAX: usize = 10 << 20;

/// The `(owner, repo, ref, path)` of a file a GitHub image link points at, or None for any other link:
/// `https://github.com/OWNER/REPO/blob/REF/PATH`, `.../raw/REF/PATH` or `https://raw.githubusercontent.com/OWNER/REPO/REF/PATH`,
/// with a query or fragment ignored. REF is one segment (a commit or a branch without `/`); every segment is letters, digits,
/// `-`, `_`, `.` or `%20`, and none is `.` or `..`, so the path can only name a file in that repository.
fn image_link(url: &str) -> Option<(&str, &str, &str, String)> {
    let url = url.split(['?', '#']).next()?;
    let (host, rest) = url.strip_prefix("https://")?.split_once('/')?;
    let seg: Vec<&str> = rest.split('/').collect();
    let ok = |s: &str| {
        !s.is_empty() && s != "." && s != ".." && s.replace("%20", "").chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    if !seg.iter().copied().all(ok) {
        return None;
    }
    let (owner, repo, reference, path) = match (host, seg.as_slice()) {
        ("github.com", [o, r, "blob" | "raw", f, path @ ..]) if !path.is_empty() => (*o, *r, *f, path),
        ("raw.githubusercontent.com", [o, r, f, path @ ..]) if !path.is_empty() => (*o, *r, *f, path),
        _ => return None,
    };
    Some((owner, repo, reference, path.join("/")))
}

/// A PNG, JPEG, GIF or WebP image in the GitHub repository of `cwd`, as a `data:` URL, fetched with `gh` and so with the user's
/// GitHub sign-in, for a pull request description's image links. Any link `image_link` refuses, or one into another repository,
/// is refused before `gh` runs. SVG is not shown.
pub fn pull_request_image(cwd: &Path, url: &str) -> Result<String, String> {
    let refused = || "Only PNG, JPEG, GIF and WebP files stored in this repository are shown.".to_string();
    let (owner, repo, reference, path) = image_link(url).ok_or_else(refused)?;
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "gif", "webp"].contains(&ext.as_str()) {
        return Err(refused());
    }
    let this = run("gh", cwd, &["repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"])?;
    if !this.trim().eq_ignore_ascii_case(&format!("{owner}/{repo}")) {
        return Err(refused());
    }
    let endpoint = format!("repos/{owner}/{repo}/contents/{path}?ref={reference}");
    let bytes = run_bytes("gh", cwd, &["api", "-H", "Accept: application/vnd.github.raw", &endpoint])?;
    if bytes.len() > IMAGE_MAX {
        return Err(format!("The image is larger than {} MB.", IMAGE_MAX >> 20));
    }
    data_url(&bytes)
}

/// An image's bytes as a `data:` URL, its type read from the bytes, not the name.
pub fn data_url(bytes: &[u8]) -> Result<String, String> {
    let mime = match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        _ => return Err("The file is not a PNG, JPEG, GIF or WebP image.".into()),
    };
    Ok(format!("data:{mime};base64,{}", base64(bytes)))
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = ((c[0] as u32) << 16) | ((*c.get(1).unwrap_or(&0) as u32) << 8) | (*c.get(2).unwrap_or(&0) as u32);
        for i in 0..4 {
            out.push(if i <= c.len() { A[((n >> (18 - 6 * i)) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Everyone who has reviewed the pull request, with their latest review's state (APPROVED, CHANGES_REQUESTED, COMMENTED or
/// DISMISSED), then everyone asked to review who has not, with a null state: `[{login, name, state}]`; a team has only a name.
/// One GraphQL call, about 0.5 s: `gh pr view` gives reviewers' logins but not their names.
fn reviewers(cwd: &Path, n: &str) -> Result<Value, String> {
    const QUERY: &str = "query=query($owner: String!, $repo: String!, $n: Int!) { repository(owner: $owner, name: $repo) { pullRequest(number: $n) { \
        latestReviews(first: 100) { nodes { state author { login ... on User { name } } } } \
        reviewRequests(first: 100) { nodes { requestedReviewer { ... on User { login name } ... on Bot { login } ... on Mannequin { login } ... on Team { name } } } } } } }";
    let out = run("gh", cwd, &["api", "graphql", "-F", "owner={owner}", "-F", "repo={repo}", "-F", &format!("n={n}"), "-f", QUERY])?;
    let data: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let pr = &data["data"]["repository"]["pullRequest"];
    let nodes = |k: &str| pr[k]["nodes"].as_array().cloned().unwrap_or_default();
    let person = |p: &Value, state: &Value| serde_json::json!({ "login": p["login"], "name": p["name"], "state": state });
    let mut people: Vec<Value> = nodes("latestReviews").iter().map(|r| person(&r["author"], &r["state"])).collect();
    for r in nodes("reviewRequests") {
        let p = &r["requestedReviewer"];
        // Asked again after reviewing: listed once, with the review. A team has no login, so it is never a duplicate.
        if p["login"].is_null() || !people.iter().any(|q| q["login"] == p["login"]) {
            people.push(person(p, &Value::Null));
        }
    }
    Ok(people.into())
}

/// Merges the base branch into the pull request's branch on GitHub, for a base branch whose rules
/// require pull requests to be up to date before they merge.
pub fn update_pull_request_branch(cwd: &Path, number: u32) -> Result<(), String> {
    let _forget = Forget(cwd);
    run("gh", cwd, &["pr", "update-branch", &number.to_string()]).map(|_| ())
}

/// `update_pull_request_branch`, then asks GitHub to squash-merge it with auto-merge, which merges at once if nothing is pending
/// and otherwise when the requirements are met, so the merge happens even if the app is closed.
/// `head` is the head commit the view showed. Returns "merged" with the clean-up note (see
/// `merge_pull_request`) and conflicts, "scheduled" if GitHub will merge it later, or "wait" if the repository
/// does not allow auto-merge, so the view waits and merges itself.
pub fn update_and_merge(cwd: &Path, number: u32, head: &str) -> Result<Value, String> {
    let n = number.to_string();
    update_pull_request_branch(cwd, number)?;
    let _forget = Forget(cwd);
    let not_scheduled = |e: String| format!("The branch was updated but the merge was not scheduled: {e}");
    // GitHub may take a moment to show the commit the update made.
    let mut new_head = String::new();
    for _ in 0..10 {
        new_head = run("gh", cwd, &["pr", "view", &n, "--json", "headRefOid", "--jq", ".headRefOid"]).map_err(not_scheduled)?.trim().to_string();
        if new_head != head {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    if new_head == head {
        return Err(not_scheduled("GitHub still shows the old head commit.".into()));
    }
    if let Err(e) = run("gh", cwd, &["pr", "merge", &n, "--squash", "--auto", "--match-head-commit", &new_head]) {
        // GraphQL: "Auto merge is not allowed for this repository".
        let l = e.to_lowercase();
        return if l.contains("auto") && l.contains("not allowed") { Ok(serde_json::json!({ "state": "wait" })) } else { Err(not_scheduled(e)) };
    }
    let pr = run("gh", cwd, &["pr", "view", &n, "--json", "state,headRefName,baseRefName,isCrossRepository"])
        .ok()
        .and_then(|out| serde_json::from_str::<Value>(&out).ok());
    Ok(match pr {
        Some(pr) if pr["state"] == "MERGED" => {
            let (note, conflicts) = clean_up_pull_request(cwd, number, &pr, &new_head);
            serde_json::json!({ "state": "merged", "note": note, "conflicts": conflicts })
        }
        // Not merged yet (or unknown): the pull request list tidies up once GitHub has merged it.
        _ => serde_json::json!({ "state": "scheduled" }),
    })
}

/// Marks a draft pull request as ready for review.
pub fn ready_pull_request(cwd: &Path, number: u32) -> Result<(), String> {
    let _forget = Forget(cwd);
    run("gh", cwd, &["pr", "ready", &number.to_string()]).map(|_| ())
}

/// Turns on GitHub's auto-merge, squashing: GitHub merges the pull request once its checks pass and the base branch's
/// other requirements are met. `head` is the commit whose diff was shown; GitHub refuses if the branch has moved past it.
pub fn enable_auto_merge(cwd: &Path, number: u32, head: &str) -> Result<(), String> {
    check_head(head)?;
    let _forget = Forget(cwd);
    run("gh", cwd, &["pr", "merge", &number.to_string(), "--squash", "--auto", "--match-head-commit", head]).map(|_| ()).map_err(moved)
}

/// Refuses anything but a full commit hash, before `gh` sees it.
fn check_head(head: &str) -> Result<(), String> {
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid head commit.".into());
    }
    Ok(())
}

/// GitHub's refusal of a merge whose `--match-head-commit` is no longer the branch's tip, in plain words.
fn moved(e: String) -> String {
    if e.contains("Head branch was modified") {
        "The branch has new commits. Review the updated changes, then merge again.".to_string()
    } else {
        e
    }
}

/// Turns off GitHub's auto-merge for the pull request.
pub fn disable_auto_merge(cwd: &Path, number: u32) -> Result<(), String> {
    let _forget = Forget(cwd);
    run("gh", cwd, &["pr", "merge", &number.to_string(), "--disable-auto"]).map(|_| ())
}

/// Approves the pull request on GitHub with the body "LGTM".
pub fn approve_pull_request(cwd: &Path, number: u32) -> Result<(), String> {
    let _forget = Forget(cwd);
    run("gh", cwd, &["pr", "review", &number.to_string(), "--approve", "--body", "LGTM"]).map(|_| ())
}

/// Numbers of the open pull requests the `gh` user has commented on, in the conversation or in a submitted review.
/// One GraphQL search (1 point of the 5,000 an hour; not the REST search API's 30 a minute), about 1 s,
/// shared by every caller for a minute.
pub fn commented_pull_requests(cwd: &Path) -> Result<Vec<u64>, String> {
    let numbers = cached(cwd, "commented", Duration::from_secs(60), || {
        let out = run("gh", cwd, &["pr", "list", "--state", "open", "--search", "commenter:@me", "--limit", "200", "--json", "number", "--jq", "[.[].number]"])?;
        serde_json::from_str(&out).map_err(|e| e.to_string())
    })?;
    serde_json::from_value(numbers).map_err(|e| e.to_string())
}

/// The login `gh` is signed in as, looked up once per app run (again after a failure).
/// shortcut: signing in as another user with `gh auth` takes effect after an app restart.
fn viewer(cwd: &Path) -> Result<String, String> {
    static LOGIN: OnceLock<String> = OnceLock::new();
    if let Some(me) = LOGIN.get() {
        return Ok(me.clone());
    }
    let me = run("gh", cwd, &["api", "user", "--jq", ".login"])?.trim().to_string();
    Ok(LOGIN.get_or_init(|| me).clone())
}

/// Adds the `gh` user as a reviewer of the pull request, then approves it with the body "LGTM".
/// `gh pr edit --add-reviewer` takes no "@me", so the login is looked up first.
pub fn add_reviewer_and_approve(cwd: &Path, number: u32) -> Result<(), String> {
    add_reviewer(cwd, &number.to_string(), &viewer(cwd)?)?;
    approve_pull_request(cwd, number)
}

fn add_reviewer(cwd: &Path, n: &str, login: &str) -> Result<(), String> {
    run("gh", cwd, &["pr", "edit", n, "--add-reviewer", login]).map(|_| ())
}

/// Adds the `gh` user as a reviewer of the pull request unless they wrote it (GitHub refuses that)
/// or have already reviewed it or been asked to. Returns why it failed, empty if it did not.
fn add_me_as_reviewer(cwd: &Path, n: &str) -> String {
    let added = viewer(cwd).and_then(|me| {
        let out = run("gh", cwd, &["pr", "view", n, "--json", "author,reviewRequests,latestReviews"])?;
        let pr: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
        let logins = |k: &str, login: fn(&Value) -> &Value| pr[k].as_array().into_iter().flatten().any(|v| login(v).as_str() == Some(me.as_str()));
        if pr["author"]["login"] == me.as_str() || logins("reviewRequests", |v| &v["login"]) || logins("latestReviews", |v| &v["author"]["login"]) {
            return Ok(());
        }
        add_reviewer(cwd, n, &me)
    });
    match added {
        Ok(()) => String::new(),
        Err(e) => format!("You were not added as a reviewer: {}", e.trim_end_matches('.')) + ".",
    }
}

/// Adds the `gh` user as a reviewer (see `add_me_as_reviewer`), squash-merges the pull request on
/// GitHub, then tidies the local repository (see `clean_up`) and updates the other open pull requests (see
/// `update_open`). Returns `reviewer`, why the user was not added, `note`, whatever clean-up was left undone, each
/// empty if none, and `conflicts`, the open pull requests that conflict with the base branch. `head` is the commit whose
/// diff was shown; GitHub refuses the merge if the branch has moved past it.
///
/// Not `gh pr merge --delete-branch`: it deletes the local branch with `git branch -D` even when that
/// branch has commits the pull request lacks.
pub fn merge_pull_request(cwd: &Path, number: u32, head: &str) -> Result<Value, String> {
    check_head(head)?;
    let n = number.to_string();
    let _forget = Forget(cwd);
    // A failure here does not stop the merge; it is reported beside it.
    let reviewer = add_me_as_reviewer(cwd, &n);
    run("gh", cwd, &["pr", "merge", &n, "--squash", "--match-head-commit", head]).map_err(moved)?;
    // The merge is done; from here on a failure only adds to the note.
    let pr = run("gh", cwd, &["pr", "view", &n, "--json", "headRefName,baseRefName,isCrossRepository"])
        .ok()
        .and_then(|out| serde_json::from_str::<Value>(&out).ok());
    let (note, conflicts) = match pr {
        Some(pr) => clean_up_pull_request(cwd, number, &pr, head),
        None => ("The branch was not cleaned up: GitHub did not say which branch it was.".into(), Vec::new()),
    };
    Ok(serde_json::json!({ "reviewer": reviewer, "note": note, "conflicts": conflicts }))
}

/// For a pull request merged anywhere (GitHub's website, `gh`, someone else): if `gh` says it is merged,
/// tidies the local repository as `merge_pull_request` does, with its last head commit as the merged
/// one. Returns `{note, conflicts}` as `merge_pull_request` does, or None if it is not merged
/// (a closed pull request keeps its branch).
pub fn clean_up_merged(cwd: &Path, number: u32) -> Result<Option<Value>, String> {
    let fields = "state,headRefOid,headRefName,baseRefName,isCrossRepository";
    let out = run("gh", cwd, &["pr", "view", &number.to_string(), "--json", fields])?;
    let pr: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    if pr["state"] != "MERGED" {
        return Ok(None);
    }
    let (note, conflicts) = clean_up_pull_request(cwd, number, &pr, pr["headRefOid"].as_str().unwrap_or(""));
    Ok(Some(serde_json::json!({ "note": note, "conflicts": conflicts })))
}

/// Clean-ups run one at a time: the Merge button and the pull request list both start one for the same
/// merge, and two at once both see the branch, so the slower one reports git's "not found".
static CLEAN_UP: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The merged pull requests whose `update_open` has run (repository and number), so the Merge button and the pull
/// request list, which both clean up after the same merge, update the others once.
static UPDATED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

/// `clean_up` for pull request `number` as `gh pr view` gives headRefName, baseRefName and isCrossRepository, then
/// `update_open` for its base branch, once per merge. Returns the note and the conflicting pull requests.
fn clean_up_pull_request(cwd: &Path, number: u32, pr: &Value, head: &str) -> (String, Vec<Value>) {
    let _one_at_a_time = CLEAN_UP.lock().unwrap_or_else(|e| e.into_inner());
    let s = |k: &str| pr[k].as_str().unwrap_or("").to_string();
    // Without origin/HEAD, the branch the pull request went into stands in for the default branch.
    let default = default_branch(cwd).unwrap_or_else(|| s("baseRefName"));
    // A pull request into another pull request's branch merged into that branch, not the default one.
    let into = Some(s("baseRefName")).filter(|b| !b.is_empty()).unwrap_or_else(|| default.clone());
    let mut notes = clean_up(cwd, &s("headRefName"), &default, &into, head, pr["isCrossRepository"] == true);
    let mut conflicts = Vec::new();
    let first = UPDATED.lock().unwrap_or_else(|e| e.into_inner()).insert(format!("{}\n{number}", repo_key(cwd)));
    if first && !s("baseRefName").is_empty() {
        conflicts = update_open(cwd, &s("baseRefName"), &mut notes);
    }
    (notes.join(" "), conflicts)
}

/// The open pull requests `prs` (as `pull_requests` gives them) that the `gh` user wrote on branch `base`, sorted by
/// GitHub's `mergeable`: (to update, conflicting, not worked out yet). Others are left out.
fn sort_open<'a>(prs: &'a [Value], base: &str) -> (Vec<&'a Value>, Vec<&'a Value>, Vec<&'a Value>) {
    let mut sorted = (Vec::new(), Vec::new(), Vec::new());
    for pr in prs.iter().filter(|p| p["mine"] == true && p["baseRefName"] == base) {
        match pr["mergeable"].as_str() {
            Some("MERGEABLE") => sorted.0.push(pr),
            Some("CONFLICTING") => sorted.1.push(pr),
            _ => sorted.2.push(pr),
        }
    }
    sorted
}

/// The open pull requests the `gh` user wrote that conflict with their base branch, whatever it is, as `pull_requests`
/// gives them (an answer up to `max_age` old will do); none when `gh` cannot say. Updates nothing.
pub fn conflicting_open(cwd: &Path, max_age: Duration) -> Vec<Value> {
    let prs = pull_requests_within(cwd, max_age).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
    prs.into_iter().filter(|p| p["mine"] == true && p["mergeable"] == "CONFLICTING").collect()
}

/// After a merge into `base`: merges `base` into each other open pull request on it that the `gh` user wrote, on GitHub
/// (`update_pull_request_branch`), then fast-forwards a clean local working tree that has its branch checked out. One
/// GitHub has not worked out yet is read again once after a few seconds, then left for the next merge. Returns the
/// conflicting ones (`{number, title, headRefName, baseRefName}`), untouched; a failure on one adds to `notes`.
fn update_open(cwd: &Path, base: &str, notes: &mut Vec<String>) -> Vec<Value> {
    let read = || pull_requests_within(cwd, Duration::ZERO).map(|v| v.as_array().cloned().unwrap_or_default());
    let mut prs = match read() {
        Ok(prs) => prs,
        Err(e) => {
            notes.push(format!("The other open pull requests were not updated: {e}"));
            return Vec::new();
        }
    };
    let mut conflicts = Vec::new();
    for again in [false, true] {
        let (update, conflicting, unknown) = sort_open(&prs, base);
        for pr in update {
            let Some(n) = pr["number"].as_u64().and_then(|n| u32::try_from(n).ok()) else { continue };
            if let Err(e) = update_pull_request_branch(cwd, n) {
                notes.push(format!("Pull request #{n} was not updated: {e}"));
                continue;
            }
            if let Some(note) = fast_forward_worktree(cwd, pr["headRefName"].as_str().unwrap_or("")) {
                notes.push(note);
            }
        }
        conflicts.extend(conflicting.into_iter().map(|p| {
            serde_json::json!({ "number": p["number"], "title": p["title"], "headRefName": p["headRefName"], "baseRefName": p["baseRefName"] })
        }));
        let waiting: Vec<Value> = unknown.into_iter().cloned().collect();
        if again || waiting.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_secs(5));
        match read() {
            Ok(fresh) => prs = fresh.into_iter().filter(|p| waiting.iter().any(|w| w["number"] == p["number"])).collect(),
            Err(_) => break,
        }
    }
    conflicts
}

/// Fast-forwards the clean local working tree that has `branch` checked out to GitHub's tip of it. None if there is
/// no such tree or it moved; else a note on why it did not (uncommitted changes, or the branch diverged).
fn fast_forward_worktree(cwd: &Path, branch: &str) -> Option<String> {
    let list = run("git", cwd, &["worktree", "list", "--porcelain"]).ok()?;
    let target = format!("branch refs/heads/{branch}");
    let entry = list.split("\n\n").find(|e| e.lines().any(|l| l == target))?;
    let dir = Path::new(entry.lines().find_map(|l| l.strip_prefix("worktree "))?);
    if !run("git", dir, &["status", "--porcelain", "--untracked-files=no"]).is_ok_and(|s| s.is_empty()) {
        return Some(format!("The working tree at {} was not updated: it has uncommitted changes.", dir.display()));
    }
    fast_forward(dir, branch).err().map(|e| format!("The working tree at {} was not updated: {e}", dir.display()))
}

/// `git fetch origin <branch>`, then `git merge --ff-only origin/<branch>` in `dir`: never a merge commit.
fn fast_forward(dir: &Path, branch: &str) -> Result<String, String> {
    run("git", dir, &["fetch", "origin", branch]).and_then(|_| run("git", dir, &["merge", "--ff-only", &format!("origin/{branch}")]))
}

/// After the merge of `branch` at `head` into `into` (the default branch, or another pull request's branch): fast-forwards
/// the local default branch, deletes `branch` on
/// GitHub if its tip there is still `head`, removes a clean working tree that has it checked out, and deletes the local branch if its
/// tip is `head` or an ancestor of it (no commits of its own). A tip, here or on GitHub, whose merge into `into`
/// would change nothing counts as merged too. A folder on `branch` is switched to the default branch only then. Never forces anything, so uncommitted or unmerged work stays. Returns a note
/// for each step left undone.
fn clean_up(cwd: &Path, branch: &str, default: &str, into: &str, head: &str, from_fork: bool) -> Vec<String> {
    if branch.is_empty() || default.is_empty() || branch == default {
        return vec!["The branch was not cleaned up: its name or the default branch's is unknown.".into()];
    }
    // None if there is no local branch. Checked before anything else, so a branch with commits made
    // after the merge is never switched away from.
    let tip = run("git", cwd, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).ok();
    let tip_merged = tip.as_deref().is_some_and(|t| tip_is_merged(cwd, into, head, t.trim()));
    let mut notes = Vec::new();
    notes.extend(update_default_branch(cwd, branch, default, tip_merged));
    if !from_fork {
        notes.extend(delete_merged_branch_on_github(cwd, branch, into, head));
    }
    if tip.is_some() {
        notes.extend(delete_merged_local_branch(cwd, branch, default, tip_merged));
    }
    notes
}

/// Whether commit `sha` is in `cwd`, fetching it from origin by id (so a fork's works too) when it is not.
fn has_commit(cwd: &Path, sha: &str) -> bool {
    run("git", cwd, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok() || run("git", cwd, &["fetch", "--quiet", "origin", sha]).is_ok()
}

/// Whether merging commit `sha` into GitHub's `default` would change nothing (such as a merge of the default branch
/// into the pull request's branch, made after the merge).
fn adds_nothing_to_default(cwd: &Path, default: &str, sha: &str) -> bool {
    let _ = run("git", cwd, &["fetch", "--quiet", "origin", default]);
    has_commit(cwd, sha) && adds_nothing(cwd, &format!("origin/{default}"), sha)
}

/// Whether the local branch's `tip` is the merged commit `head`, an ancestor of it, or adds nothing to `default`.
/// After "Update and merge" the tip is behind `head`, a commit GitHub made, so `head` is fetched; if that fails, only
/// an equal tip counts.
fn tip_is_merged(cwd: &Path, default: &str, head: &str, tip: &str) -> bool {
    !head.is_empty()
        && (tip.eq_ignore_ascii_case(head)
            || has_commit(cwd, head) && run("git", cwd, &["merge-base", "--is-ancestor", tip, head]).is_ok()
            || adds_nothing_to_default(cwd, default, tip))
}

/// Step 1 of `clean_up`: fast-forwards the local `default` (never a merge commit), switching to it first from a clean
/// `branch` whose tip is merged. A note if it could not.
fn update_default_branch(cwd: &Path, branch: &str, default: &str, tip_merged: bool) -> Option<String> {
    let git = |args: &[&str]| run("git", cwd, args);
    let current = git(&["branch", "--show-current"]).unwrap_or_default().trim().to_string();
    let clean = git(&["status", "--porcelain", "--untracked-files=no"]).is_ok_and(|s| s.is_empty());
    let updated = if current == default {
        fast_forward(cwd, default)
    } else if current == branch && clean && tip_merged {
        git(&["fetch", "origin", default])
            .and_then(|_| git(&["checkout", default]))
            .and_then(|_| git(&["merge", "--ff-only", &format!("origin/{default}")]))
    } else {
        // Refused by git if the default branch is checked out in another working tree or has diverged.
        git(&["fetch", "origin", &format!("{default}:{default}")])
    };
    updated.err().map(|e| format!("The local `{default}` was not updated (it may have diverged from GitHub's or be checked out elsewhere): {e}"))
}

/// Step 2 of `clean_up`: deletes `branch` on GitHub, only if its tip there is the merged commit `head` or adds nothing
/// to `default`, so commits pushed after the merge stay. GitHub may already have deleted it (404). A note if it is kept.
fn delete_merged_branch_on_github(cwd: &Path, branch: &str, default: &str, head: &str) -> Option<String> {
    let encoded = url_path(branch);
    match run("gh", cwd, &["api", &format!("repos/{{owner}}/{{repo}}/git/ref/heads/{encoded}"), "--jq", ".object.sha"]) {
        Err(e) if e.contains("Not Found") => None,
        Err(e) => Some(format!("The branch `{branch}` was not deleted on GitHub: {e}")),
        Ok(sha) if head.is_empty() || !sha.trim().eq_ignore_ascii_case(head) && !adds_nothing_to_default(cwd, default, sha.trim()) => {
            Some(format!("The branch `{branch}` was kept on GitHub: it has commits pushed after the merge."))
        }
        Ok(_) => delete_branch_on_github(cwd, branch, &encoded),
    }
}

/// Deletes `branch` (`encoded` for a URL) on GitHub; one already gone counts as deleted. A note if it failed.
fn delete_branch_on_github(cwd: &Path, branch: &str, encoded: &str) -> Option<String> {
    let path = format!("repos/{{owner}}/{{repo}}/git/refs/heads/{encoded}");
    let e = run("gh", cwd, &["api", "-X", "DELETE", &path]).err()?;
    (!e.contains("Reference does not exist")).then(|| format!("The branch `{branch}` was not deleted on GitHub: {e}"))
}

/// Steps 3 and 4 of `clean_up`: deletes the local `branch` once its tip is merged and no folder has it checked out,
/// first freeing each linked working tree on it. A note on why it was kept.
fn delete_merged_local_branch(cwd: &Path, branch: &str, default: &str, tip_merged: bool) -> Option<String> {
    let git = |args: &[&str]| run("git", cwd, args);
    if !tip_merged {
        return Some(format!("The local branch `{branch}` was kept: it has commits that are not in the pull request."));
    }
    if git(&["branch", "--show-current"]).unwrap_or_default().trim() == branch {
        return Some(format!("The local branch `{branch}` was kept: it is still checked out in this folder."));
    }
    if let Some(note) = free_worktrees_on(cwd, branch, default) {
        return Some(note);
    }
    let e = git(&["branch", "-D", branch]).err()?;
    // Another git process may have deleted it since the check above; that is not a failure.
    git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
        .is_ok()
        .then(|| format!("The local branch `{branch}` was not deleted: {e}"))
}

/// Frees each linked working tree with `branch` checked out (the first entry, the main working tree, never), stopping
/// at the first that is kept, with a note on why.
fn free_worktrees_on(cwd: &Path, branch: &str, default: &str) -> Option<String> {
    let list = run("git", cwd, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let target = format!("branch refs/heads/{branch}");
    list.split("

")
        .skip(1)
        .filter(|e| e.lines().any(|l| l == target))
        .filter_map(|e| e.lines().find_map(|l| l.strip_prefix("worktree ")))
        .find_map(|path| clear_or_remove_worktree(cwd, path, default).err())
        .map(|note| format!("{note} Its branch `{branch}` was kept."))
}

/// Frees the working tree at `path`: a slot is cleared to `origin/<default>` for the next session; any other is removed.
/// Either is kept if it has uncommitted or untracked files.
fn clear_or_remove_worktree(cwd: &Path, path: &str, default: &str) -> Result<(), String> {
    let dir = Path::new(path);
    if !is_slot(dir) {
        return remove_worktree(cwd, path);
    }
    if dirty(dir) {
        return Err(format!("The working tree at {path} was kept on the branch: it has uncommitted changes or untracked files."));
    }
    clear_slot(dir, &format!("origin/{default}"))
}

/// Removes the linked working tree at `path`, never forcing. Untracked `.DS_Store` files (Finder writes them into any
/// folder it shows) are deleted first if they are all that is not committed. Err is a note on why it was kept.
fn remove_worktree(cwd: &Path, path: &str) -> Result<(), String> {
    let status = run("git", Path::new(path), &["status", "--porcelain", "-z", "--untracked-files=all"]).unwrap_or_default();
    let entries: Vec<&str> = status.split('\0').filter(|e| !e.is_empty()).collect();
    if !entries.is_empty() && entries.iter().all(|e| is_ds_store(e)) {
        for e in &entries {
            let _ = std::fs::remove_file(Path::new(path).join(&e[3..]));
        }
    }
    let removed = run("git", cwd, &["worktree", "remove", path]);
    if removed.is_ok() || !Path::new(path).exists() {
        return Ok(()); // Gone anyway (another git process removed it first) counts as removed.
    }
    // git checks the tree is clean, deregisters it, then deletes the folder; a file Finder writes meanwhile makes that
    // last step fail. A folder git no longer lists held only committed files, so it goes.
    let listed = run("git", cwd, &["worktree", "list", "--porcelain"]);
    if listed.is_ok_and(|l| !l.lines().filter_map(|l| l.strip_prefix("worktree ")).any(|w| real(Path::new(w)) == real(Path::new(path)))) {
        return std::fs::remove_dir_all(path).map_err(|e| format!("The folder {path} was left behind: {e}."));
    }
    Err(format!("The working tree at {path} was not removed: {}.", removed.err().unwrap_or_default().trim().trim_end_matches('.')))
}

/// Whether a `git status --porcelain` entry is an untracked `.DS_Store` file, which Finder writes into any folder it shows.
fn is_ds_store(entry: &str) -> bool {
    entry.strip_prefix("?? ").is_some_and(|f| Path::new(f).ends_with(".DS_Store"))
}

/// Whether the working tree at `path` has uncommitted changes or untracked files other than `.DS_Store`; true if git
/// cannot tell.
fn dirty(path: &Path) -> bool {
    run("git", path, &["status", "--porcelain", "-z", "--untracked-files=all"]).map_or(true, |s| s.split('\0').any(|e| !e.is_empty() && !is_ds_store(e)))
}

/// Whether the working tree `path` exists, has `branch` checked out and nothing uncommitted.
pub fn on_branch(path: &Path, branch: &str) -> bool {
    path.is_dir() && run("git", path, &["branch", "--show-current"]).is_ok_and(|b| b.trim() == branch) && !dirty(path)
}

/// The main checkout of the repository that holds `path`, also when `path` is a linked working tree.
pub fn main_checkout(path: &Path) -> Option<String> {
    let common = run("git", path, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).ok()?;
    Some(Path::new(common.trim()).parent()?.to_string_lossy().into_owned())
}

/// Whether `path` is a slot of the pool (`take_slot`): its folder is named `wt-<n>`, or `agent-<n>` as before (`old_slot`).
pub fn is_slot(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    ["wt-", "agent-"].iter().filter_map(|p| name.strip_prefix(p)).any(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether the slot at `path` still has the pool's old name, `agent-<n>`, and is to be renamed `wt-<m>` once free.
fn old_slot(path: &Path) -> bool {
    is_slot(path) && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("agent-"))
}

/// The lowest `wt-<n>` in `root` that is neither on disk nor a slot git lists.
fn next_slot(root: &Path, slots: &[(PathBuf, Option<String>)]) -> PathBuf {
    (1..).map(|n| root.join(format!("wt-{n}"))).find(|p| !p.exists() && !slots.iter().any(|(s, _)| s == p)).unwrap_or_default()
}

/// Renames the slot at `slot` in `root` to the lowest free `wt-<n>` with `git worktree move`, which keeps its build
/// folders. Call it holding the pool's lock.
fn rename_slot(cwd: &Path, root: &Path, slot: &Path) -> Result<PathBuf, String> {
    let to = next_slot(root, &slots(cwd, root)?);
    run("git", cwd, &["worktree", "move", &slot.to_string_lossy(), &to.to_string_lossy()])?;
    Ok(to)
}

/// Renames every free slot of the pool in `root` still named `agent-<n>` (`old_slot`) to `wt-<m>`; `in_use` as in
/// `take_slot`. Call it holding the pool's lock.
fn rename_free_slots(cwd: &Path, root: &Path, in_use: &dyn Fn(&Path) -> Result<bool, String>) {
    for (path, _) in slots(cwd, root).unwrap_or_default() {
        if old_slot(&path) && path.is_dir() && in_use(&path) == Ok(false) {
            if let Err(e) = rename_slot(cwd, root, &path) {
                eprintln!("Could not rename the working tree {}: {e}", path.display());
            }
        }
    }
}

/// `rename_free_slots` for the pool of the repository at `cwd` in `root`, if it has one; for the app's start.
pub fn rename_old_slots(cwd: &Path, root: &Path, in_use: &dyn Fn(&Path) -> Result<bool, String>) {
    if root.is_dir() {
        if let Ok(_pool) = lock_pool(root) {
            rename_free_slots(cwd, root, in_use);
        }
    }
}

/// The slots of the repository at `cwd` in `root` (`~/harness-harness/worktrees/<repository>`), with the branch each
/// has checked out, in the order git lists them.
fn slots(cwd: &Path, root: &Path) -> Result<Vec<(PathBuf, Option<String>)>, String> {
    let root = real(root);
    Ok(run("git", cwd, &["worktree", "list", "--porcelain"])?
        .split("\n\n")
        .filter_map(|e| {
            let path = PathBuf::from(e.lines().find_map(|l| l.strip_prefix("worktree "))?);
            let branch = e.lines().find_map(|l| l.strip_prefix("branch refs/heads/")).map(String::from);
            (is_slot(&path) && path.parent().is_some_and(|p| real(p) == root)).then_some((path, branch))
        })
        .collect())
}

/// Holds the pool of `root` for one take or release at a time, across processes (the app and `harness` commands);
/// let go when the file is dropped.
fn lock_pool(root: &Path) -> Result<std::fs::File, String> {
    use std::os::fd::AsRawFd;
    std::fs::create_dir_all(root).map_err(|e| format!("Could not make {}: {e}", root.display()))?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(root.join(".slots.lock")).map_err(|e| e.to_string())?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("Could not lock the working trees in {}.", root.display()));
    }
    Ok(file)
}

/// The current folder of every process of this user, from one `lsof`.
pub fn process_folders() -> Result<Vec<PathBuf>, String> {
    run("lsof", Path::new("/"), &["-a", "-d", "cwd", "-Fn"]).map(|o| o.lines().filter_map(|l| l.strip_prefix('n')).map(PathBuf::from).collect())
}

/// Whether any of `folders` (as `process_folders` gives them) is `path` or inside it.
pub fn runs_in(folders: &[PathBuf], path: &Path) -> bool {
    let path = real(path);
    folders.iter().any(|f| f.starts_with(&path))
}

/// Detaches the slot at `slot` onto `base` and removes its untracked files, keeping ignored ones (build folders such as
/// `src-tauri/target` and `node_modules`) for the next session. Uncommitted work is stashed first, under a message that
/// names the branch; commits stay on their branch.
fn clear_slot(slot: &Path, base: &str) -> Result<(), String> {
    let git = |args: &[&str]| run("git", slot, args);
    if dirty(slot) {
        let on = git(&["branch", "--show-current"]).ok().map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
        let on = on.map_or_else(|| "a detached HEAD".to_string(), |b| format!("branch {b}"));
        git(&["stash", "push", "-u", "-m", &format!("harness: left in {} on {on}", slot.display())])?;
    }
    git(&["checkout", "--quiet", "--detach", base])?;
    git(&["clean", "-fdq"]).map(|_| ())
}

/// What a slot is taken for: a branch checked out there (made from the default branch if it does not exist), or a
/// branch on GitHub checked out detached, for a session working on a pull request whose branch may be checked out in
/// another working tree.
#[derive(Clone, Copy)]
pub enum Checkout<'a> {
    Branch(&'a str),
    Detached(&'a str),
}

/// Takes a slot of the pool in `root` (`wt-<n>`) for the repository at `cwd` and checks `checkout` out there; returns
/// its path. A slot is free when `in_use` says no session holds it and no process runs in it (an Err counts as in
/// use); among free ones, the one with the branch already checked out goes first. A free slot is cleared
/// (`clear_slot`) before use. With none free, the pool grows by one. `hold` records who holds the slot while the pool
/// is still locked, so that `in_use` in the next take sees it.
pub fn take_slot(
    cwd: &Path,
    root: &Path,
    in_use: &dyn Fn(&Path) -> Result<bool, String>,
    checkout: Checkout,
    hold: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let _pool = lock_pool(root)?;
    let default = default_branch(cwd).ok_or("The repository has no `origin/HEAD`, so its default branch is unknown.")?;
    let _ = run("git", cwd, &["fetch", "--quiet", "origin", &default]);
    let base = format!("origin/{default}");
    rename_free_slots(cwd, root, in_use);
    let slots = slots(cwd, root)?;
    let wanted = match checkout {
        Checkout::Branch(b) => Some(b),
        Checkout::Detached(_) => None,
    };
    let free = slots.iter().filter(|(p, _)| p.is_dir() && in_use(p) == Ok(false)).min_by_key(|(_, b)| b.as_deref() != wanted);
    let slot = match free {
        Some((path, _)) => {
            clear_slot(path, &base)?;
            path.clone()
        }
        None => {
            let path = next_slot(root, &slots);
            run("git", cwd, &["worktree", "add", "--quiet", "--detach", &path.to_string_lossy(), &base])?;
            path
        }
    };
    let git = |args: &[&str]| run("git", &slot, args);
    match checkout {
        Checkout::Detached(b) => {
            let _ = git(&["fetch", "--quiet", "origin", b]);
            git(&["checkout", "--quiet", "--detach", &format!("origin/{b}")])?;
        }
        Checkout::Branch(b) if git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_ok() => {
            git(&["checkout", "--quiet", b])?;
        }
        Checkout::Branch(b) => {
            let _ = git(&["fetch", "--quiet", "origin", b]);
            let remote = format!("refs/remotes/origin/{b}");
            let from = if git(&["rev-parse", "--verify", "--quiet", &remote]).is_ok() { remote } else { base };
            git(&["checkout", "--quiet", "--no-track", "-b", b, &from])?;
        }
    }
    hold(&slot)?;
    Ok(slot)
}

/// Gives back the slot at `slot` once its work is safe: `has_pr` (its branch `branch` has a pull request, open or
/// merged), its commit is `origin/<branch>`, nothing but `.DS_Store` is uncommitted, and `in_use` says no process runs
/// in it. With more than `limit` slots in the pool, it is removed, build folders and all; otherwise cleared for the next
/// session (`clear_slot`). Err says why it was kept.
pub fn release_slot(cwd: &Path, slot: &Path, branch: &str, limit: usize, has_pr: bool, in_use: &dyn Fn(&Path) -> Result<bool, String>) -> Result<(), String> {
    let root = slot.parent().ok_or("A slot has a parent folder.")?;
    let _pool = lock_pool(root)?;
    let git = |args: &[&str]| run("git", slot, args);
    if !has_pr {
        return Err(format!("its branch `{branch}` has no pull request"));
    }
    let _ = git(&["fetch", "--quiet", "origin", branch]);
    let head = git(&["rev-parse", "HEAD"])?.trim().to_string();
    if git(&["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{branch}")]).ok().as_deref().map(str::trim) != Some(head.as_str()) {
        return Err(format!("its commit is not the tip of `{branch}` on GitHub"));
    }
    if dirty(slot) {
        return Err("it has uncommitted changes or untracked files".into());
    }
    if in_use(slot) != Ok(false) {
        return Err("a program is running in it, or Harness could not tell".into());
    }
    let default = default_branch(cwd).ok_or("The repository has no `origin/HEAD`, so its default branch is unknown.")?;
    if slots(cwd, root)?.len() > limit {
        // Ignored files (build folders) do not stop `git worktree remove`.
        return remove_worktree(cwd, &slot.to_string_lossy());
    }
    clear_slot(slot, &format!("origin/{default}"))?;
    // Given back, it is free: an old `agent-<n>` slot takes its new name now. Best effort; the next take tries again.
    if old_slot(slot) {
        let _ = rename_slot(cwd, root, slot);
    }
    Ok(())
}

/// Whether merging `tip` into `base` would change nothing: everything on `tip` is already in `base`.
fn adds_nothing(cwd: &Path, base: &str, tip: &str) -> bool {
    let git = |args: &[&str]| run("git", cwd, args);
    let (Ok(merged), Ok(tree)) = (git(&["merge-tree", "--write-tree", base, tip]), git(&["rev-parse", &format!("{base}^{{tree}}")])) else {
        return false; // Conflicts exit non-zero.
    };
    merged.lines().next() == Some(tree.trim())
}

/// Removes every linked working tree of the git repositories at `folders` that loses nothing, is merged into the default
/// branch, has not changed for a day, is not in use and has no open pull request; and its local branch. Local only:
/// nothing on GitHub changes. A working tree that is one of `folders` stays. Returns a line for each tree removed and for
/// each merged one kept.
pub fn sweep(folders: &[String]) -> Vec<String> {
    let _one_at_a_time = CLEAN_UP.lock().unwrap_or_else(|e| e.into_inner());
    let keep: Vec<PathBuf> = folders.iter().map(PathBuf::from).collect();
    // One lsof for the whole sweep.
    let cwds = process_folders();
    let in_use = |p: &Path| cwds.as_ref().map(|c| runs_in(c, p)).map_err(Clone::clone);
    let mut repos = Vec::new();
    let mut notes = Vec::new();
    for folder in folders {
        let cwd = Path::new(folder);
        // Each repository once, however many of its folders are listed.
        let Ok(common) = run("git", cwd, &["rev-parse", "--path-format=absolute", "--git-common-dir"]) else { continue };
        if repos.contains(&common) {
            continue;
        }
        repos.push(common);
        let prs = std::cell::OnceCell::new();
        let open_pr = |branch: &str| {
            prs.get_or_init(|| run("gh", cwd, &["pr", "list", "--state", "open", "--limit", "1000", "--json", "headRefName", "--jq", ".[].headRefName"]))
                .clone()
                .map(|o| o.lines().any(|l| l == branch))
        };
        notes.extend(sweep_repo(cwd, &keep, SystemTime::now(), &in_use, &open_pr));
    }
    notes
}

/// One repository's part of `sweep`. `keep`: folders never removed. `in_use(path)` and `open_pr(branch)`: an Err keeps the tree.
fn sweep_repo(
    cwd: &Path,
    keep: &[PathBuf],
    now: SystemTime,
    in_use: &dyn Fn(&Path) -> Result<bool, String>,
    open_pr: &dyn Fn(&str) -> Result<bool, String>,
) -> Vec<String> {
    let git = |args: &[&str]| run("git", cwd, args);
    let Some(default) = default_branch(cwd) else { return Vec::new() };
    let _ = git(&["fetch", "--quiet", "origin", &default]);
    let base = format!("origin/{default}");
    let mut notes = Vec::new();
    // The first entry is the main working tree, never removed.
    for entry in git(&["worktree", "list", "--porcelain"]).unwrap_or_default().split("\n\n").skip(1) {
        let field = |k: &str| entry.lines().find_map(|l| l.strip_prefix(k));
        let (Some(path), Some(sha)) = (field("worktree "), field("HEAD ")) else { continue };
        let branch = field("branch refs/heads/");
        let p = Path::new(path);
        // Slots are reused, not swept: see `take_slot` and `release_slot`.
        if !p.is_dir() || field("locked").is_some() || is_slot(p) || keep.iter().any(|k| real(k) == real(p)) {
            continue;
        }
        // A detached working tree counts by its commit.
        if git(&["merge-base", "--is-ancestor", sha, &base]).is_err() && !adds_nothing(cwd, &base, sha) {
            continue; // Work not yet merged: no note.
        }
        let name = branch.map_or_else(|| format!("The working tree at {path}"), |b| format!("The working tree at {path} (branch `{b}`)"));
        let kept = if !quiet_for_a_day(p, now) {
            Some("it changed in the last 24 hours".to_string())
        } else if in_use(p) != Ok(false) {
            Some("a program has it open, or Harness could not tell".into())
        } else if branch.is_some_and(|b| open_pr(b) != Ok(false)) {
            Some("its branch has an open pull request, or Harness could not tell".into())
        } else {
            remove_worktree(cwd, path).err()
        };
        match kept {
            Some(why) => notes.push(format!("{name} is merged into `{default}` but was kept: {why}")),
            None => {
                let _ = branch.map(|b| git(&["branch", "-D", b]));
                notes.push(format!("{name} was removed: it was merged into `{default}` and unused for a day."));
            }
        }
    }
    notes
}

/// Whether the working tree at `path` has not changed for 24 hours before `now`, by its git files: HEAD, index and the
/// log of HEAD. False if that cannot be read.
fn quiet_for_a_day(path: &Path, now: SystemTime) -> bool {
    let Ok(dir) = run("git", path, &["rev-parse", "--absolute-git-dir"]) else { return false };
    let newest = ["HEAD", "index", "logs/HEAD"].iter().filter_map(|f| std::fs::metadata(Path::new(dir.trim()).join(f)).and_then(|m| m.modified()).ok()).max();
    newest.is_some_and(|t| now.duration_since(t).is_ok_and(|d| d >= Duration::from_secs(24 * 3600)))
}

/// `p` with symbolic links resolved (on macOS /var is /private/var), or as given if it does not exist.
fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// `text` for a URL path: `/` kept between segments, every other byte outside the unreserved set percent-encoded,
/// since git allows `#`, `%` and `?` in a branch name.
fn url_path(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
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

/// Whether the `origin` remote of the repository at `cwd` is GitHub's `repo` (`owner/name`, any case),
/// in https, git@ or ssh form, with or without `.git`.
pub fn origin_is(cwd: &Path, repo: &str) -> bool {
    origin_owner_name(cwd).is_some_and(|o| o.eq_ignore_ascii_case(repo))
}

/// `owner/name` of the `origin` remote of the repository at `cwd`; `None` when there is no such remote.
pub fn origin_owner_name(cwd: &Path) -> Option<String> {
    let url = run("git", cwd, &["remote", "get-url", "origin"]).ok()?;
    let o = owner_name(&url);
    o.split_once('/').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty()).then_some(o)
}

/// `owner/name` of a GitHub remote URL in https, git@ or ssh form, with or without `.git`.
pub fn owner_name(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let mut parts = url.rsplit(['/', ':']);
    let (name, owner) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    format!("{owner}/{name}")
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
    use super::{
        adds_nothing, origin_is, origin_owner_name, release_slot, remove_worktree, repo_name, runs, sort_open, sweep_repo, take_slot, Checkout,
    };
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A fresh repository with one commit on `main`, in a folder of its own under the temp dir.
    fn repo(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("harness-git-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "a"]);
        dir
    }

    #[test]
    fn origin_owner_name_reads_the_remote() {
        let dir = repo("origin-owner-name");
        assert_eq!(origin_owner_name(&dir), None);
        git(&dir, &["remote", "add", "origin", "git@github.com:Acme/widgets.git"]);
        assert_eq!(origin_owner_name(&dir).as_deref(), Some("Acme/widgets"));
        assert!(origin_is(&dir, "acme/WIDGETS"));
        assert_eq!(origin_owner_name(&dir.join("..")), None);
    }

    fn commit(dir: &Path, file: &str, text: &str) -> String {
        std::fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-qm", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// A linked working tree on a new branch `b`, with `.DS_Store` files where Finder leaves them.
    fn worktree_with_ds_store(dir: &Path) -> PathBuf {
        let wt = dir.parent().unwrap().join("wt");
        git(dir, &["worktree", "add", "-q", "-b", "b", wt.to_str().unwrap()]);
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        std::fs::write(wt.join(".DS_Store"), "x").unwrap();
        std::fs::write(wt.join("sub/.DS_Store"), "x").unwrap();
        wt
    }

    /// A repository whose `origin/main` is its `main`, with a working tree on branch `b` at `main` that has `.DS_Store` files.
    fn sweep_repo_setup(name: &str) -> (PathBuf, PathBuf) {
        let dir = repo(name);
        git(&dir, &["update-ref", "refs/remotes/origin/main", "main"]);
        git(&dir, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
        let wt = worktree_with_ds_store(&dir);
        (dir, wt)
    }

    /// Sweeps `dir` as if a day had passed, with nothing in use and no open pull requests unless `in_use`/`open_pr` say so.
    fn sweep_after(dir: &Path, later: Duration, in_use: bool, open_pr: bool) -> Vec<String> {
        sweep_repo(dir, &[dir.to_path_buf()], SystemTime::now() + later, &|_| Ok(in_use), &|_| Ok(open_pr))
    }

    const DAY: Duration = Duration::from_secs(25 * 3600);

    fn branch_exists(dir: &Path, branch: &str) -> bool {
        Command::new("git").args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).current_dir(dir).output().unwrap().status.success()
    }

    #[test]
    fn sweep_removes_a_merged_clean_old_worktree() {
        let (dir, wt) = sweep_repo_setup("sweep-merged");
        let notes = sweep_after(&dir, DAY, false, false);
        assert!(!wt.exists(), "{notes:?}");
        assert!(!branch_exists(&dir, "b"));
        assert!(notes.iter().any(|n| n.contains("removed")), "{notes:?}");
    }

    #[test]
    fn sweep_keeps_a_worktree_with_a_commit_not_in_main() {
        let (dir, wt) = sweep_repo_setup("sweep-unmerged");
        commit(&wt, "b.txt", "work\n");
        sweep_after(&dir, DAY, false, false);
        assert!(wt.exists() && branch_exists(&dir, "b"));
    }

    #[test]
    fn sweep_keeps_a_worktree_with_another_untracked_file() {
        let (dir, wt) = sweep_repo_setup("sweep-untracked");
        std::fs::write(wt.join("notes.txt"), "mine").unwrap();
        sweep_after(&dir, DAY, false, false);
        assert!(wt.join("notes.txt").exists() && branch_exists(&dir, "b"));
    }

    #[test]
    fn sweep_keeps_a_worktree_changed_in_the_last_day() {
        let (dir, wt) = sweep_repo_setup("sweep-recent");
        sweep_after(&dir, Duration::ZERO, false, false);
        assert!(wt.exists() && branch_exists(&dir, "b"));
    }

    #[test]
    fn sweep_keeps_a_worktree_in_use_or_with_an_open_pull_request() {
        let (dir, wt) = sweep_repo_setup("sweep-in-use");
        sweep_after(&dir, DAY, true, false);
        assert!(wt.exists());
        sweep_after(&dir, DAY, false, true);
        assert!(wt.exists() && branch_exists(&dir, "b"));
        // An error from either check keeps it too.
        sweep_repo(&dir, &[], SystemTime::now() + DAY, &|_| Err("lsof failed".into()), &|_| Ok(false));
        sweep_repo(&dir, &[], SystemTime::now() + DAY, &|_| Ok(false), &|_| Err("gh failed".into()));
        assert!(wt.exists());
    }

    #[test]
    fn sweep_keeps_a_worktree_that_is_a_project_folder() {
        let (dir, wt) = sweep_repo_setup("sweep-project-folder");
        sweep_repo(&dir, &[wt.clone()], SystemTime::now() + DAY, &|_| Ok(false), &|_| Ok(false));
        assert!(wt.exists());
    }

    /// A repository as `sweep_repo_setup` makes it, and the folder its slots go in.
    fn slot_setup(name: &str) -> (PathBuf, PathBuf) {
        let (dir, _) = sweep_repo_setup(name);
        let root = dir.parent().unwrap().join("slots");
        (dir, root)
    }

    const FREE: &dyn Fn(&Path) -> Result<bool, String> = &|_| Ok(false);

    /// A slot on branch `branch` with one commit pushed (`origin/<branch>` at its tip), as after a worker opened its pull request.
    fn pushed_slot(dir: &Path, root: &Path, branch: &str) -> PathBuf {
        let slot = take_slot(dir, root, &|_| Ok(true), Checkout::Branch(branch), &|_| Ok(())).unwrap();
        commit(&slot, &format!("{branch}.txt"), "work\n");
        git(&slot, &["update-ref", &format!("refs/remotes/origin/{branch}"), "HEAD"]);
        slot
    }

    #[test]
    fn on_branch_needs_the_branch_checked_out_and_nothing_uncommitted() {
        let (dir, root) = slot_setup("on-branch");
        let slot = pushed_slot(&dir, &root, "one");
        assert!(super::on_branch(&slot, "one"));
        assert!(!super::on_branch(&slot, "two"));
        std::fs::write(slot.join("loose.txt"), "x").unwrap();
        assert!(!super::on_branch(&slot, "one"));
        assert!(!super::on_branch(&root.join("gone"), "one"));
    }

    #[test]
    fn main_checkout_of_a_slot_is_its_repository() {
        let (dir, root) = slot_setup("main-checkout");
        let slot = take_slot(&dir, &root, FREE, Checkout::Branch("one"), &|_| Ok(())).unwrap();
        assert_eq!(super::main_checkout(&slot).map(|p| super::real(Path::new(&p))), Some(super::real(&dir)));
        assert_eq!(super::main_checkout(&dir).map(|p| super::real(Path::new(&p))), Some(super::real(&dir)));
        assert_eq!(super::main_checkout(&root.join("gone")), None);
    }

    #[test]
    fn take_slot_grows_the_pool_then_reuses_a_free_slot() {
        let (dir, root) = slot_setup("slot-take");
        let one = super::real(&take_slot(&dir, &root, FREE, Checkout::Branch("one"), &|_| Ok(())).unwrap());
        assert!(one.ends_with("wt-1"));
        assert_eq!(git(&one, &["branch", "--show-current"]), "one");
        // Held by a session: the pool grows.
        let held = one.clone();
        let two = super::real(&take_slot(&dir, &root, &|p| Ok(super::real(p) == held), Checkout::Branch("two"), &|_| Ok(())).unwrap());
        assert!(two.ends_with("wt-2"));
        // Both free: the first is reused, and its branch keeps its commit.
        commit(&one, "one.txt", "one\n");
        let again = take_slot(&dir, &root, FREE, Checkout::Branch("three"), &|_| Ok(())).unwrap();
        assert_eq!(super::real(&again), one);
        assert_eq!(git(&again, &["branch", "--show-current"]), "three");
        assert!(branch_exists(&dir, "one"));
        // A branch already in a free slot gets that slot.
        assert_eq!(super::real(&take_slot(&dir, &root, FREE, Checkout::Branch("two"), &|_| Ok(())).unwrap()), two);
    }

    #[test]
    fn old_agent_slots_are_renamed_when_free_or_given_back() {
        let (dir, root) = slot_setup("slot-rename");
        std::fs::create_dir_all(&root).unwrap();
        let (free, held) = (root.join("agent-1"), root.join("agent-2"));
        git(&dir, &["worktree", "add", "-q", "--detach", free.to_str().unwrap(), "main"]);
        git(&dir, &["worktree", "add", "-q", "-b", "b2", held.to_str().unwrap(), "main"]);
        git(&held, &["update-ref", "refs/remotes/origin/b2", "HEAD"]);
        let held_real = super::real(&held);
        // A take renames the free one and may then use it; the held one keeps its name.
        let one = take_slot(&dir, &root, &|p| Ok(super::real(p) == held_real), Checkout::Branch("one"), &|_| Ok(())).unwrap();
        assert!(one.ends_with("wt-1") && !free.exists(), "{one:?}");
        assert!(held.exists());
        // Given back, the held one takes the next free name.
        assert_eq!(release_slot(&dir, &held, "b2", 5, true, FREE), Ok(()));
        assert!(!held.exists() && root.join("wt-2").is_dir());
    }

    #[test]
    fn take_slot_records_the_hold_so_the_next_take_skips_the_slot() {
        let (dir, root) = slot_setup("slot-hold");
        let holds = std::cell::RefCell::new(Vec::new());
        let in_use = |p: &Path| Ok(holds.borrow().contains(&super::real(p)));
        let hold = |p: &Path| {
            holds.borrow_mut().push(super::real(p));
            Ok(())
        };
        let one = take_slot(&dir, &root, &in_use, Checkout::Branch("one"), &hold).unwrap();
        let two = take_slot(&dir, &root, &in_use, Checkout::Branch("two"), &hold).unwrap();
        assert_ne!(super::real(&one), super::real(&two));
        assert_eq!(*holds.borrow(), [super::real(&one), super::real(&two)]);
    }

    #[test]
    fn take_slot_checks_out_a_pull_request_branch_detached() {
        let (dir, root) = slot_setup("slot-detached");
        git(&dir, &["update-ref", "refs/remotes/origin/pr", "main"]);
        let slot = take_slot(&dir, &root, FREE, Checkout::Detached("pr"), &|_| Ok(())).unwrap();
        assert_eq!(git(&slot, &["branch", "--show-current"]), "");
        assert!(!branch_exists(&dir, "pr"));
    }

    #[test]
    fn take_slot_stashes_a_dirty_slot_then_clears_it() {
        let (dir, root) = slot_setup("slot-dirty");
        commit(&dir, ".gitignore", "target\n");
        git(&dir, &["update-ref", "refs/remotes/origin/main", "main"]);
        let slot = take_slot(&dir, &root, FREE, Checkout::Branch("left"), &|_| Ok(())).unwrap();
        std::fs::write(slot.join("a.txt"), "changed\n").unwrap();
        std::fs::write(slot.join("new.txt"), "new\n").unwrap();
        std::fs::create_dir_all(slot.join("target")).unwrap();
        std::fs::write(slot.join("target/build"), "x").unwrap();
        assert_eq!(super::real(&take_slot(&dir, &root, FREE, Checkout::Branch("next"), &|_| Ok(())).unwrap()), super::real(&slot));
        assert_eq!(git(&slot, &["status", "--porcelain"]), "");
        assert_eq!(std::fs::read_to_string(slot.join("a.txt")).unwrap(), "a\n");
        assert!(!slot.join("new.txt").exists());
        assert!(slot.join("target/build").exists(), "ignored files stay");
        assert!(git(&dir, &["stash", "list"]).contains("on branch left"));
        assert!(branch_exists(&dir, "left"));
    }

    #[test]
    fn release_slot_is_refused_until_the_work_is_safe() {
        let (dir, root) = slot_setup("slot-refused");
        let slot = pushed_slot(&dir, &root, "b1");
        assert!(release_slot(&dir, &slot, "b1", 5, false, FREE).unwrap_err().contains("no pull request"));
        commit(&slot, "unpushed.txt", "x\n");
        assert!(release_slot(&dir, &slot, "b1", 5, true, FREE).unwrap_err().contains("not the tip"));
        git(&slot, &["update-ref", "refs/remotes/origin/b1", "HEAD"]);
        std::fs::write(slot.join("notes.txt"), "mine").unwrap();
        assert!(release_slot(&dir, &slot, "b1", 5, true, FREE).unwrap_err().contains("uncommitted"));
        std::fs::remove_file(slot.join("notes.txt")).unwrap();
        std::fs::write(slot.join(".DS_Store"), "x").unwrap();
        assert!(release_slot(&dir, &slot, "b1", 5, true, &|_| Ok(true)).unwrap_err().contains("running"));
        assert!(release_slot(&dir, &slot, "b1", 5, true, &|_| Err("lsof failed".into())).is_err());
        assert_eq!(git(&slot, &["branch", "--show-current"]), "b1");
        assert_eq!(release_slot(&dir, &slot, "b1", 5, true, FREE), Ok(()));
        assert_eq!(git(&slot, &["branch", "--show-current"]), "");
    }

    #[test]
    fn release_slot_removes_above_the_limit_and_keeps_build_folders_at_it() {
        let (dir, root) = slot_setup("slot-limit");
        commit(&dir, ".gitignore", "target\n");
        git(&dir, &["update-ref", "refs/remotes/origin/main", "main"]);
        let one = pushed_slot(&dir, &root, "b1");
        let two = pushed_slot(&dir, &root, "b2");
        assert!(two.ends_with("wt-2"));
        for s in [&one, &two] {
            std::fs::create_dir_all(s.join("target")).unwrap();
            std::fs::write(s.join("target/build"), "x").unwrap();
        }
        // Two slots, limit 1: the first released goes, the second stays with its build folder.
        assert_eq!(release_slot(&dir, &one, "b1", 1, true, FREE), Ok(()));
        assert!(!one.exists());
        assert!(branch_exists(&dir, "b1"));
        assert_eq!(release_slot(&dir, &two, "b2", 1, true, FREE), Ok(()));
        assert!(two.join("target/build").exists());
        assert_eq!(git(&two, &["branch", "--show-current"]), "");
    }

    #[test]
    fn sweep_skips_a_slot() {
        let (dir, root) = slot_setup("sweep-slot");
        let slot = take_slot(&dir, &root, FREE, Checkout::Branch("s"), &|_| Ok(())).unwrap();
        let notes = sweep_after(&dir, DAY, false, false);
        assert!(slot.exists() && branch_exists(&dir, "s"), "{notes:?}");
        assert!(!notes.iter().any(|n| n.contains("wt-1")), "{notes:?}");
    }

    #[test]
    fn worktree_with_only_ds_store_is_removed() {
        let dir = repo("ds-only");
        let wt = worktree_with_ds_store(&dir);
        assert_eq!(remove_worktree(&dir, wt.to_str().unwrap()), Ok(()));
        assert!(!wt.exists());
    }

    #[test]
    fn worktree_with_other_untracked_file_is_kept() {
        let dir = repo("ds-and-other");
        let wt = worktree_with_ds_store(&dir);
        std::fs::write(wt.join("notes.txt"), "mine").unwrap();
        assert!(remove_worktree(&dir, wt.to_str().unwrap()).is_err());
        assert!(wt.join("notes.txt").exists() && wt.join(".DS_Store").exists());
    }

    #[test]
    fn deregistered_leftover_folder_is_removed() {
        let dir = repo("leftover");
        let wt = worktree_with_ds_store(&dir);
        std::fs::remove_file(wt.join(".DS_Store")).unwrap();
        std::fs::remove_file(wt.join("sub/.DS_Store")).unwrap();
        // As after git deregistered it and failed to delete the folder: a plain folder of committed files.
        git(&dir, &["worktree", "remove", wt.to_str().unwrap()]);
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        std::fs::write(wt.join("sub/a.txt"), "a").unwrap();
        assert_eq!(remove_worktree(&dir, wt.to_str().unwrap()), Ok(()));
        assert!(!wt.exists());
    }

    #[test]
    fn branch_whose_extra_commit_is_an_empty_merge_adds_nothing() {
        let dir = repo("empty-merge");
        git(&dir, &["checkout", "-qb", "b"]);
        commit(&dir, "b.txt", "b\n");
        // The pull request is squash-merged into main, then main moves on and is merged into the branch.
        git(&dir, &["checkout", "-q", "main"]);
        git(&dir, &["merge", "-q", "--squash", "b"]);
        git(&dir, &["commit", "-qm", "squash"]);
        commit(&dir, "c.txt", "c\n");
        git(&dir, &["checkout", "-q", "b"]);
        git(&dir, &["merge", "-q", "--no-edit", "main"]);
        assert!(adds_nothing(&dir, "main", "b"));
        commit(&dir, "d.txt", "new work\n");
        assert!(!adds_nothing(&dir, "main", "b"));
    }

    #[test]
    fn sorts_open_pull_requests_after_a_merge() {
        let pr = |n: u32, base: &str, mergeable: &str, mine: bool| serde_json::json!({ "number": n, "baseRefName": base, "mergeable": mergeable, "mine": mine });
        let prs = [
            pr(1, "main", "MERGEABLE", true),
            pr(2, "main", "CONFLICTING", true),
            pr(3, "other", "MERGEABLE", true),
            pr(4, "main", "UNKNOWN", true),
            pr(5, "main", "MERGEABLE", false),
        ];
        let (update, conflicting, unknown) = sort_open(&prs, "main");
        let numbers = |v: Vec<&Value>| v.iter().map(|p| p["number"].as_u64().unwrap()).collect::<Vec<_>>();
        assert_eq!(numbers(update), [1]);
        assert_eq!(numbers(conflicting), [2]);
        assert_eq!(numbers(unknown), [4]);
    }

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

    #[test]
    fn runs_give_each_check_its_state_and_step() {
        let rollup: Vec<Value> = serde_json::from_str(
            r#"[
                {"__typename": "CheckRun", "name": "build", "status": "IN_PROGRESS", "detailsUrl": "https://github.com/o/r/actions/runs/1/job/42"},
                {"__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://github.com/o/r/actions/runs/1/job/43"},
                {"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://github.com/o/r/actions/runs/1/job/44"},
                {"__typename": "StatusContext", "context": "ci/legacy", "state": "PENDING", "targetUrl": "https://ci.example/1"},
                {"__typename": "CheckRun", "name": "deploy", "status": "QUEUED", "detailsUrl": "https://github.com/o/r/actions/runs/1/job/45"},
                {"__typename": "CheckRun", "name": "docs", "status": "COMPLETED", "conclusion": "SKIPPED"},
                {"__typename": "CheckRun", "name": "e2e", "status": "COMPLETED", "conclusion": "CANCELLED"},
                {"__typename": "StatusContext", "context": "ci/old", "state": "ERROR"}
            ]"#,
        )
        .unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let got = runs(&rollup, |job| {
            asked.borrow_mut().push(job.to_string());
            (job == "42").then(|| "Run tests".to_string())
        });
        let want = serde_json::json!([
            {"name": "build", "state": "running", "result": "running", "step": "Run tests", "startedAt": null, "completedAt": null},
            {"name": "lint", "state": "passed", "result": "passed", "step": "lint", "startedAt": null, "completedAt": null},
            {"name": "test", "state": "failed", "result": "failed", "step": "test", "startedAt": null, "completedAt": null},
            {"name": "ci/legacy", "state": "running", "result": "running", "step": "ci/legacy", "startedAt": null, "completedAt": null},
            {"name": "deploy", "state": "running", "result": "running", "step": "deploy", "startedAt": null, "completedAt": null},
            {"name": "docs", "state": "passed", "result": "skipped", "step": "docs", "startedAt": null, "completedAt": null},
            {"name": "e2e", "state": "failed", "result": "cancelled", "step": "e2e", "startedAt": null, "completedAt": null},
            {"name": "ci/old", "state": "failed", "result": "failed", "step": "ci/old", "startedAt": null, "completedAt": null},
        ]);
        assert_eq!(got, want);
        // Only running jobs are looked up; a finished one or a commit status costs no call.
        assert_eq!(*asked.borrow(), ["42", "45"]);
    }

    // `clean_up` pinned from outside: real repositories with a bare `origin`, and a fake `gh` on PATH that answers from
    // `.git/gh-ref` (the branch's tip on GitHub) and `.git/gh-delete` (its deletion), shell lines each, and logs every call.

    /// Puts the fake `gh` first on PATH, once for the test process.
    fn fake_gh_on_path() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let bin = std::env::temp_dir().join(format!("harness-fake-gh-{}", std::process::id()));
            std::fs::create_dir_all(&bin).unwrap();
            let script = "#!/bin/sh\nd=$(git rev-parse --git-common-dir)\necho \"$*\" >> \"$d/gh-calls\"\n\
case \"$2\" in -X) f=gh-delete ;; *) f=gh-ref ;; esac\n[ -f \"$d/$f\" ] || { echo \"fake gh: no $f\" >&2; exit 1; }\n. \"$d/$f\"\n";
            std::fs::write(bin.join("gh"), script).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
            let path = std::env::var("PATH").unwrap_or_default();
            std::env::set_var("PATH", format!("{}:{path}", bin.display()));
        });
    }

    /// What the fake `gh` answers in `dir`: `tip` for the branch's tip on GitHub, `delete` for deleting it.
    fn gh_answers(dir: &Path, tip: &str, delete: &str) {
        std::fs::write(dir.join(".git/gh-ref"), tip).unwrap();
        std::fs::write(dir.join(".git/gh-delete"), delete).unwrap();
    }

    fn gh_calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join(".git/gh-calls")).unwrap_or_default().lines().map(String::from).collect()
    }

    const GH_REF: &str = "api repos/{owner}/{repo}/git/ref/heads/b --jq .object.sha";
    const GH_DELETE: &str = "api -X DELETE repos/{owner}/{repo}/git/refs/heads/b";

    /// A clone `repo` of a bare `origin` where branch `b` (one commit, pushed) was squash-merged into `main` on origin;
    /// the clone's own `main` is one commit behind, with `main` checked out. Returns the clone and `b`'s tip.
    fn merged(name: &str) -> (PathBuf, String) {
        fake_gh_on_path();
        let root = std::env::temp_dir().join(format!("harness-clean-up-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare"]);
        git(&root, &["clone", "-q", origin.to_str().unwrap(), "repo"]);
        let dir = root.join("repo");
        git(&dir, &["checkout", "-q", "-b", "main"]);
        commit(&dir, "a.txt", "a\n");
        git(&dir, &["push", "-q", "-u", "origin", "main"]);
        git(&dir, &["remote", "set-head", "origin", "main"]);
        git(&dir, &["checkout", "-q", "-b", "b"]);
        let head = commit(&dir, "b.txt", "b\n");
        git(&dir, &["push", "-q", "origin", "b"]);
        git(&dir, &["checkout", "-q", "main"]);
        git(&dir, &["merge", "-q", "--squash", "b"]);
        git(&dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "squash b"]);
        git(&dir, &["push", "-q", "origin", "main"]);
        git(&dir, &["reset", "-q", "--hard", "HEAD~1"]);
        (dir, head)
    }

    fn has_branch(dir: &Path, branch: &str) -> bool {
        Command::new("git").args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).current_dir(dir).output().unwrap().status.success()
    }

    fn up_to_date(dir: &Path) -> bool {
        git(dir, &["rev-parse", "main"]) == git(dir, &["rev-parse", "origin/main"])
    }

    #[test]
    fn clean_up_refuses_an_unknown_or_default_branch() {
        let (dir, head) = merged("refuses");
        let note = ["The branch was not cleaned up: its name or the default branch's is unknown."];
        for (branch, default) in [("", "main"), ("b", ""), ("main", "main")] {
            assert_eq!(super::clean_up(&dir, branch, default, default, &head, false), note, "{branch:?} {default:?}");
        }
        assert!(has_branch(&dir, "b"));
        assert!(gh_calls(&dir).is_empty());
        assert!(!up_to_date(&dir));
    }

    #[test]
    fn clean_up_from_the_default_branch_updates_it_and_deletes_both_branches() {
        let (dir, head) = merged("from-default");
        gh_answers(&dir, &format!("echo {head}"), "true");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, false), Vec::<String>::new());
        assert!(up_to_date(&dir));
        assert!(!has_branch(&dir, "b"));
        assert_eq!(git(&dir, &["branch", "--show-current"]), "main");
        assert_eq!(gh_calls(&dir), [GH_REF, GH_DELETE]);
    }

    #[test]
    fn clean_up_on_the_merged_branch_switches_to_the_default_branch() {
        let (dir, head) = merged("on-branch");
        git(&dir, &["checkout", "-q", "b"]);
        gh_answers(&dir, &format!("echo {}", head.to_uppercase()), "true");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head.to_uppercase(), false), Vec::<String>::new());
        assert_eq!(git(&dir, &["branch", "--show-current"]), "main");
        assert!(up_to_date(&dir));
        assert!(!has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_keeps_the_merged_branch_checked_out_with_changes() {
        let (dir, head) = merged("on-branch-dirty");
        git(&dir, &["checkout", "-q", "b"]);
        std::fs::write(dir.join("b.txt"), "changed\n").unwrap();
        gh_answers(&dir, &format!("echo {head}"), "true");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, false), ["The local branch `b` was kept: it is still checked out in this folder."]);
        assert_eq!(git(&dir, &["branch", "--show-current"]), "b");
        assert!(up_to_date(&dir), "main is fetched into place while b is checked out");
        assert_eq!(gh_calls(&dir), [GH_REF, GH_DELETE]);
    }

    #[test]
    fn clean_up_notes_a_default_branch_that_cannot_fast_forward() {
        let (dir, head) = merged("diverged-current");
        commit(&dir, "local.txt", "local\n");
        gh_answers(&dir, &format!("echo {head}"), "true");
        let notes = super::clean_up(&dir, "b", "main", "main", &head, false);
        assert!(notes.len() == 1 && notes[0].starts_with("The local `main` was not updated (it may have diverged from GitHub's or be checked out elsewhere): "), "{notes:?}");
        assert!(!has_branch(&dir, "b"));

        let (dir, head) = merged("diverged-other");
        commit(&dir, "local.txt", "local\n");
        git(&dir, &["checkout", "-q", "--detach"]);
        gh_answers(&dir, &format!("echo {head}"), "true");
        let notes = super::clean_up(&dir, "b", "main", "main", &head, false);
        assert!(notes.len() == 1 && notes[0].starts_with("The local `main` was not updated (it may have diverged from GitHub's or be checked out elsewhere): "), "{notes:?}");
        assert!(!has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_leaves_a_forks_branch_on_github_alone() {
        let (dir, head) = merged("fork");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, true), Vec::<String>::new());
        assert!(gh_calls(&dir).is_empty());
        assert!(!has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_reports_what_github_says_about_the_branch() {
        let fail = |msg: &str| format!("echo '{msg}' >&2; exit 1");
        let cases = [
            ("not-found", fail("gh: Not Found (HTTP 404)"), "true".to_string(), vec![GH_REF], vec![]),
            ("ref-error", fail("gh: Server Error (HTTP 500)"), "true".to_string(), vec![GH_REF], vec!["The branch `b` was not deleted on GitHub: gh: Server Error (HTTP 500)"]),
            ("gone", "echo HEAD".to_string(), fail("gh: Reference does not exist (HTTP 422)"), vec![GH_REF, GH_DELETE], vec![]),
            ("delete-error", "echo HEAD".to_string(), fail("gh: Forbidden (HTTP 403)"), vec![GH_REF, GH_DELETE], vec!["The branch `b` was not deleted on GitHub: gh: Forbidden (HTTP 403)"]),
        ];
        for (name, tip, delete, calls, notes) in cases {
            let (dir, head) = merged(name);
            gh_answers(&dir, &tip.replace("HEAD", &head), &delete);
            assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, false), notes, "{name}");
            assert_eq!(gh_calls(&dir), calls, "{name}");
            assert!(!has_branch(&dir, "b"), "{name}");
        }
    }

    #[test]
    fn clean_up_keeps_both_branches_when_the_merged_commit_is_unknown() {
        let (dir, head) = merged("no-head");
        gh_answers(&dir, &format!("echo {head}"), "true");
        assert_eq!(
            super::clean_up(&dir, "b", "main", "main", "", false),
            [
                "The branch `b` was kept on GitHub: it has commits pushed after the merge.",
                "The local branch `b` was kept: it has commits that are not in the pull request."
            ]
        );
        assert_eq!(gh_calls(&dir), [GH_REF]);
        assert!(has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_keeps_branches_with_commits_after_the_merge() {
        let (dir, head) = merged("later-commits");
        git(&dir, &["checkout", "-q", "b"]);
        let later = commit(&dir, "c.txt", "c\n");
        git(&dir, &["checkout", "-q", "main"]);
        gh_answers(&dir, &format!("echo {later}"), "true");
        assert_eq!(
            super::clean_up(&dir, "b", "main", "main", &head, false),
            [
                "The branch `b` was kept on GitHub: it has commits pushed after the merge.",
                "The local branch `b` was kept: it has commits that are not in the pull request."
            ]
        );
        assert_eq!(gh_calls(&dir), [GH_REF]);
        assert!(has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_counts_a_tip_that_adds_nothing_to_the_default_branch_as_merged() {
        let (dir, head) = merged("adds-nothing");
        git(&dir, &["checkout", "-q", "b"]);
        git(&dir, &["-c", "user.name=t", "-c", "user.email=t@t", "merge", "-q", "--no-edit", "origin/main"]);
        let tip = git(&dir, &["rev-parse", "HEAD"]);
        git(&dir, &["push", "-q", "origin", "b"]);
        git(&dir, &["checkout", "-q", "main"]);
        gh_answers(&dir, &format!("echo {tip}"), "true");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, false), Vec::<String>::new());
        assert_eq!(gh_calls(&dir), [GH_REF, GH_DELETE]);
        assert!(!has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_counts_a_local_tip_behind_the_merged_commit_as_merged() {
        let (dir, _) = merged("behind");
        // The merged commit is on GitHub only, as after "Update and merge": fetched by its id.
        git(&dir, &["checkout", "-q", "b"]);
        let head = commit(&dir, "later.txt", "later\n");
        git(&dir, &["push", "-q", "origin", "b"]);
        git(&dir, &["checkout", "-q", "main"]);
        git(&dir, &["reset", "-q", "--hard", "HEAD"]);
        git(&dir, &["branch", "-f", "b", "b~1"]);
        git(&dir, &["update-ref", "-d", "refs/remotes/origin/b"]);
        git(&dir, &["reflog", "expire", "--expire=now", "--all"]);
        git(&dir, &["gc", "-q", "--prune=now"]);
        assert!(!Command::new("git").args(["cat-file", "-e", &format!("{head}^{{commit}}")]).current_dir(&dir).output().unwrap().status.success());
        gh_answers(&dir, &format!("echo {head}"), "true");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, false), Vec::<String>::new());
        assert!(!has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_without_a_local_branch_stops_after_github() {
        let (dir, head) = merged("no-local");
        git(&dir, &["branch", "-D", "b"]);
        gh_answers(&dir, &format!("echo {head}"), "true");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, false), Vec::<String>::new());
        assert_eq!(gh_calls(&dir), [GH_REF, GH_DELETE]);
        assert!(up_to_date(&dir));
    }

    #[test]
    fn clean_up_removes_a_clean_working_tree_on_the_branch_and_keeps_a_dirty_one() {
        let (dir, head) = merged("worktree");
        let wt = dir.parent().unwrap().join("wt");
        git(&dir, &["worktree", "add", "-q", wt.to_str().unwrap(), "b"]);
        gh_answers(&dir, &format!("echo {head}"), "true");
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, true), Vec::<String>::new());
        assert!(!wt.exists());
        assert!(!has_branch(&dir, "b"));

        let (dir, head) = merged("worktree-dirty");
        let wt = dir.parent().unwrap().join("wt");
        git(&dir, &["worktree", "add", "-q", wt.to_str().unwrap(), "b"]);
        std::fs::write(wt.join("new.txt"), "new\n").unwrap();
        let path = super::real(&wt).display().to_string();
        let notes = super::clean_up(&dir, "b", "main", "main", &head, true);
        assert!(notes.len() == 1 && notes[0].starts_with(&format!("The working tree at {path} was not removed: ")) && notes[0].ends_with("Its branch `b` was kept."), "{notes:?}");
        assert!(wt.join("new.txt").exists());
        assert!(has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_clears_a_clean_slot_on_the_branch_and_keeps_a_dirty_one() {
        let (dir, head) = merged("slot");
        let slot = dir.parent().unwrap().join("wt-1");
        git(&dir, &["worktree", "add", "-q", slot.to_str().unwrap(), "b"]);
        assert_eq!(super::clean_up(&dir, "b", "main", "main", &head, true), Vec::<String>::new());
        assert_eq!(git(&slot, &["rev-parse", "HEAD"]), git(&dir, &["rev-parse", "origin/main"]));
        assert_eq!(git(&slot, &["branch", "--show-current"]), "");
        assert!(!has_branch(&dir, "b"));

        let (dir, head) = merged("slot-dirty");
        let slot = dir.parent().unwrap().join("agent-1");
        git(&dir, &["worktree", "add", "-q", slot.to_str().unwrap(), "b"]);
        std::fs::write(slot.join("new.txt"), "new\n").unwrap();
        let path = super::real(&slot).display().to_string();
        assert_eq!(
            super::clean_up(&dir, "b", "main", "main", &head, true),
            [format!("The working tree at {path} was kept on the branch: it has uncommitted changes or untracked files. Its branch `b` was kept.")]
        );
        assert_eq!(git(&slot, &["branch", "--show-current"]), "b");
        assert!(has_branch(&dir, "b"));
    }

    #[test]
    fn clean_up_names_the_reason_a_locked_working_tree_was_not_removed() {
        let (dir, head) = merged("worktree-locked");
        let wt = dir.parent().unwrap().join("wt");
        git(&dir, &["worktree", "add", "-q", wt.to_str().unwrap(), "b"]);
        git(&dir, &["worktree", "lock", "--reason", "held by test", wt.to_str().unwrap()]);
        let path = super::real(&wt).display().to_string();
        let notes = super::clean_up(&dir, "b", "main", "main", &head, true);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with(&format!("The working tree at {path} was not removed: ")) && notes[0].contains("locked"), "{notes:?}");
        assert!(wt.exists());
    }

    #[test]
    fn clean_up_notes_a_local_branch_git_will_not_delete() {
        let (dir, head) = merged("locked");
        std::fs::write(dir.join(".git/refs/heads/b.lock"), "").unwrap();
        let notes = super::clean_up(&dir, "b", "main", "main", &head, true);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("The local branch `b` was not deleted: "), "{notes:?}");
        assert!(has_branch(&dir, "b"));
    }
}
