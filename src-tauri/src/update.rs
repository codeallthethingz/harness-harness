//! Keeps an installed Harness up to date: a few seconds after start and every 10 seconds, asks GitHub for this
//! repository's latest release and, when it is newer, downloads its .dmg and puts the app inside in place of the
//! installed one. The new version runs from the next start, or at once when the user clicks Restart.
//!
//! There is no signature of our own on a release: the download is trusted because GitHub serves it over HTTPS from
//! this repository's releases, and its checksum matches the one GitHub lists for it. Anyone who can publish a release
//! here can therefore put any app on every Mac that runs Harness. The checks below catch a corrupt or wrong download,
//! not a malicious release.
//!
//! Runs only `/usr/bin` tools, by absolute path and without a shell. Never in a development build.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

const LATEST: &str = "https://api.github.com/repos/codeallthethingz/harness-harness/releases/latest";
/// The web page, not the API: it redirects to the latest release's tag and has no 60-an-hour limit.
const LATEST_PAGE: &str = "https://github.com/codeallthethingz/harness-harness/releases/latest";
const TAGS: &str = "https://github.com/codeallthethingz/harness-harness/releases/tag/";
const RELEASES: &str = "https://api.github.com/repos/codeallthethingz/harness-harness/releases?per_page=30";
/// shortcut: GitHub's largest page, so the About dialog lists only the 100 newest releases; page through once there are more.
const ALL_RELEASES: &str = "https://api.github.com/repos/codeallthethingz/harness-harness/releases?per_page=100";
/// The heading release.yml writes above each release's list of merged pull requests.
const NOTES_HEADING: &str = "## What's new";
const MAX_ITEMS: usize = 50;
const MAX_ITEM_CHARS: usize = 200;
const DOWNLOADS: &str = "https://github.com/codeallthethingz/harness-harness/releases/download/";
const IDENTIFIER: &str = "dev.harness.desktop";
const FIRST_CHECK: Duration = Duration::from_secs(5);
const RECHECK: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(10 * 60);
/// Bytes; the .dmg is about 5 MB.
const MAX_DMG: &str = "200000000";

#[derive(Clone, Default, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    #[default]
    Unchecked,
    Checking,
    UpToDate,
    Downloading { version: String },
    /// Installed; it runs from the next start. `notes` lists what is new since the running version, newest first.
    /// `busy` while a newer one is looked for or installed over it; `failed` is when that last failed.
    Ready {
        version: String,
        notes: Vec<Notes>,
        busy: bool,
        #[serde(skip_serializing)]
        failed: Option<Instant>,
    },
    Failed { reason: String },
    Dev,
}

/// One release's "What's new" items, as plain text.
#[derive(Clone, serde::Serialize)]
pub struct Notes {
    version: String,
    items: Vec<String>,
    /// When GitHub published it; only for the About dialog's list.
    #[serde(skip_serializing_if = "Option::is_none")]
    published: Option<String>,
}

#[derive(Default)]
pub struct Updates(Mutex<State>);

/// Held for the whole of each update, and by `restart` from then on, so Harness never quits in the middle of one.
static WORK: Mutex<()> = Mutex::new(());

/// What Settings and the sidebar show.
#[derive(serde::Serialize)]
pub struct Report {
    /// The running version.
    version: String,
    status: State,
}

fn lock(app: &AppHandle) -> MutexGuard<'_, State> {
    app.state::<Updates>().inner().0.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn report(app: &AppHandle) -> Report {
    Report { version: app.package_info().version.to_string(), status: lock(app).clone() }
}

/// Every `RECHECK`, for as long as the app runs, looks for a newer version without showing it, and updates when there is one.
pub fn start(app: AppHandle) {
    if cfg!(debug_assertions) {
        *lock(&app) = State::Dev;
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        let mut tried: Option<Instant> = None;
        loop {
            // After a failed update, retried at most once per RETRY, timed from this loop's own last attempt.
            let wait = match *lock(&app) {
                State::Unchecked | State::UpToDate => false,
                State::Failed { .. } => tried.is_some_and(|t| t.elapsed() < RETRY),
                State::Ready { busy, failed, .. } => busy || failed.is_some_and(|t| t.elapsed() < RETRY),
                _ => true,
            };
            if !wait && newer(&app) {
                tried = Some(Instant::now());
                check(&app);
            }
            std::thread::sleep(RECHECK);
        }
    });
}

/// Starts a check on its own thread, unless one is running, and returns at once. With an update already installed,
/// that one stays ready, and its button shown, whatever the check finds.
pub fn check(app: &AppHandle) {
    {
        let mut state = lock(app);
        match &mut *state {
            State::Dev | State::Checking | State::Downloading { .. } | State::Ready { busy: true, .. } => return,
            State::Ready { busy, .. } => *busy = true,
            other => *other = State::Checking,
        }
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let _work = WORK.lock().unwrap_or_else(|e| e.into_inner());
        let result = update(&app);
        if let Err(reason) = &result {
            eprintln!("Harness could not update itself: {reason}");
        }
        // Fetched before taking the lock: it asks GitHub.
        let new_notes = match &result {
            Ok(Some(version)) => notes(&app, version),
            _ => Vec::new(),
        };
        let mut state = lock(&app);
        *state = match (result, std::mem::take(&mut *state)) {
            (Ok(Some(version)), _) => State::Ready { version, notes: new_notes, busy: false, failed: None },
            (result, State::Ready { version, notes, .. }) => {
                State::Ready { version, notes, busy: false, failed: result.err().map(|_| Instant::now()) }
            }
            (Ok(None), _) => State::UpToDate,
            (Err(reason), _) => State::Failed { reason },
        };
    });
}

/// Quits and opens the installed app, which is now the new version. Through the normal exit, so the Exit hook in
/// main.rs runs first; Tauri then relaunches the bundle at the path this process started from with `open -n`.
/// Waits first for an update under way, up to its download's time limit, and restarts into whichever version is then installed.
pub fn restart(app: &AppHandle) -> Result<(), String> {
    // Never released, so no update starts before the relaunch.
    let work = WORK.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(*lock(app), State::Ready { .. }) {
        return Err("No new version is installed yet.".into());
    }
    std::mem::forget(work);
    app.request_restart();
    Ok(())
}

/// Whether the release page redirects to a newer version than the installed one; no on any failure or unexpected answer.
fn newer(app: &AppHandle) -> bool {
    let args = ["--no-location", "--max-time", "5", "--output", "/dev/null", "--write-out", "%{redirect_url}", LATEST_PAGE];
    let Ok(target) = curl(&args) else { return false };
    let installed = installed_version(app);
    std::str::from_utf8(&target)
        .ok()
        .and_then(|t| t.strip_prefix(TAGS))
        .and_then(|tag| parse(tag.strip_prefix('v').unwrap_or(tag)))
        .is_some_and(|latest| latest > installed)
}

/// The version waiting for a restart, if there is one, else the running version.
fn installed_version(app: &AppHandle) -> [u64; 3] {
    let running = &app.package_info().version;
    let running = [running.major, running.minor, running.patch];
    match &*lock(app) {
        State::Ready { version, .. } => parse(version).unwrap_or(running),
        _ => running,
    }
}

/// The installed version, if a newer one was installed; None when this one is the latest.
fn update(app: &AppHandle) -> Result<Option<String>, String> {
    let installed = bundle()?;
    let answer = curl(&["--max-time", "30", "--header", "Accept: application/vnd.github+json", LATEST])?;
    let release: serde_json::Value =
        serde_json::from_slice(&answer).map_err(|e| format!("GitHub's answer about the latest version could not be read: {e}"))?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let latest = parse(version).ok_or_else(|| format!("The latest release, \"{tag}\", is not named as a version."))?;
    if latest <= installed_version(app) {
        return Ok(None);
    }
    let parent = installed.parent().ok_or("Harness is not in a folder.")?;
    if !writable(parent) || !writable(&installed) {
        return Err(format!(
            "Harness cannot update itself because it is not in a folder you can change ({}). Move it to Applications.",
            parent.display()
        ));
    }
    let asset = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"].as_str().is_some_and(|n| n.ends_with("_aarch64.dmg")))
        .ok_or_else(|| format!("Version {version} has no download for this Mac."))?;
    let url = asset["browser_download_url"]
        .as_str()
        .filter(|u| u.starts_with(DOWNLOADS))
        .ok_or_else(|| format!("Version {version}'s download is not on this project's release page."))?;

    {
        let mut state = lock(app);
        if !matches!(*state, State::Ready { .. }) {
            *state = State::Downloading { version: version.into() };
        }
    }
    let mut scratch = Scratch::new()?;
    let dmg = scratch.dir.join("Harness.dmg");
    let dmg_arg = dmg.to_str().ok_or("The temporary folder's name is not text.")?;
    curl(&["--max-time", "600", "--max-filesize", MAX_DMG, "--output", dmg_arg, url])?;
    // shortcut: a release without a listed checksum is installed unchecked; GitHub lists one for every asset uploaded
    // since mid-2025, so make it required if that ever changes.
    if let Some(digest) = asset["digest"].as_str() {
        let expected = digest.strip_prefix("sha256:").ok_or_else(|| format!("Unknown kind of checksum: {digest}"))?;
        let sum = run(Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(&dmg))?;
        if !sum.split_whitespace().next().is_some_and(|s| s.eq_ignore_ascii_case(expected)) {
            return Err(format!("The download of version {version} was damaged: its checksum does not match."));
        }
    }

    let mount = scratch.dir.join("mount");
    std::fs::create_dir(&mount).map_err(|e| e.to_string())?;
    run(Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
        .arg(&mount)
        .arg(&dmg))
    .map_err(|e| format!("The download of version {version} could not be opened: {e}"))?;
    scratch.mounted = true;
    let new = mount.join("Harness.app");
    if !std::fs::symlink_metadata(&new).is_ok_and(|m| m.is_dir()) {
        return Err(format!("The download of version {version} does not contain Harness."));
    }
    let plist = new.join("Contents/Info.plist");
    let key = |key: &str| run(Command::new("/usr/bin/plutil").args(["-extract", key, "raw", "-o", "-"]).arg(&plist));
    if key("CFBundleIdentifier")?.trim() != IDENTIFIER || key("CFBundleShortVersionString")?.trim() != version {
        return Err(format!("The download of version {version} contains a different app or version."));
    }
    run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(&new))
        .map_err(|e| format!("The app in the download of version {version} is damaged: {e}"))?;

    // Copied next to the installed app first, so the swap below is two renames within one folder.
    let name = installed.file_name().ok_or("Harness is not in a folder.")?.to_string_lossy().into_owned();
    let pid = std::process::id();
    let staged = parent.join(format!("{name}.new-{pid}"));
    let old = parent.join(format!("{name}.old-{pid}"));
    let _ = std::fs::remove_dir_all(&staged);
    scratch.staged = Some(staged.clone());
    run(Command::new("/usr/bin/ditto").arg(&new).arg(&staged)).map_err(|e| format!("Could not copy version {version}: {e}"))?;
    // A copy an earlier update in this process could not remove would make the first rename fail.
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(&installed, &old).map_err(|e| format!("Could not move the installed Harness aside: {e}"))?;
    if let Err(e) = std::fs::rename(&staged, &installed) {
        let _ = std::fs::rename(&old, &installed);
        return Err(format!("Could not put version {version} in place: {e}"));
    }
    scratch.staged = None;
    // Removed now: this process keeps running from its open files, and anything it loads later from its bundle it
    // looks up by the installed path, which is the new version's from here on, not this folder.
    if let Err(e) = std::fs::remove_dir_all(&old) {
        eprintln!("Harness could not remove the previous version at {}: {e}", old.display());
    }
    Ok(Some(version.into()))
}

/// The "What's new" items of each release after the running version up to `new`, newest first. Empty when GitHub
/// cannot be reached or no release has the section: the notes are never a reason for an update to fail.
fn notes(app: &AppHandle, new: &str) -> Vec<Notes> {
    let running = &app.package_info().version;
    let (running, Some(new)) = ([running.major, running.minor, running.patch], parse(new)) else { return Vec::new() };
    let Ok(answer) = curl(&["--max-time", "30", "--header", "Accept: application/vnd.github+json", RELEASES]) else {
        return Vec::new();
    };
    let releases: Vec<serde_json::Value> = serde_json::from_slice(&answer).unwrap_or_default();
    let mut found: Vec<([u64; 3], Notes)> = releases
        .iter()
        .filter(|r| r["draft"] != true && r["prerelease"] != true)
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            let version = tag.strip_prefix('v').unwrap_or(tag);
            let v = parse(version).filter(|v| *v > running && *v <= new)?;
            let items = whats_new(r["body"].as_str()?);
            (!items.is_empty()).then(|| (v, Notes { version: version.into(), items, published: None }))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut left = MAX_ITEMS;
    found
        .into_iter()
        .filter_map(|(_, mut n)| {
            n.items.truncate(left);
            left -= n.items.len();
            (!n.items.is_empty()).then_some(n)
        })
        .collect()
}

/// Every release, newest first, with its date and "What's new" items, for the About dialog. Releases before v0.4.0
/// have no such section, so their list is empty.
pub fn history() -> Result<Vec<Notes>, String> {
    let answer = curl(&["--max-time", "30", "--header", "Accept: application/vnd.github+json", ALL_RELEASES])?;
    let releases: Vec<serde_json::Value> = serde_json::from_slice(&answer).map_err(|e| format!("Could not read GitHub's answer: {e}"))?;
    let mut found: Vec<([u64; 3], Notes)> = releases
        .iter()
        .filter(|r| r["draft"] != true && r["prerelease"] != true)
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            let version = tag.strip_prefix('v').unwrap_or(tag);
            let items = r["body"].as_str().map(whats_new).unwrap_or_default();
            let published = r["published_at"].as_str().map(String::from);
            Some((parse(version)?, Notes { version: version.into(), items, published }))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(found.into_iter().map(|(_, n)| n).collect())
}

/// The "- " items under `NOTES_HEADING` in a release's text, as plain text: a Markdown link keeps only its text and
/// release.yml's trailing " (#123)" goes. The text is anyone's who can publish a release, so it is capped and the app
/// shows it only as text.
fn whats_new(body: &str) -> Vec<String> {
    body.lines()
        .map(str::trim_end)
        .skip_while(|l| *l != NOTES_HEADING)
        .skip(1)
        .take_while(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("- "))
        .map(|l| {
            let text = unlink(l);
            let number = |n: &str| n.strip_suffix(')').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            let text = match text.rsplit_once(" (#") {
                Some((title, n)) if number(n) => title,
                _ => text.as_str(),
            };
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            let text = text.trim();
            match text.char_indices().nth(MAX_ITEM_CHARS) {
                Some((i, _)) => format!("{}…", &text[..i]),
                None => text.to_string(),
            }
        })
        .filter(|t| !t.is_empty())
        .take(MAX_ITEMS)
        .collect()
}

/// `[text](url)` becomes `text`; anything else is left as it is.
fn unlink(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some((text, tail)) = after.split_once("](") else { break };
        let Some(close) = tail.find(')') else { break };
        if text.contains('[') {
            out.push_str(&rest[..=open]);
            rest = after;
            continue;
        }
        out.push_str(&rest[..open]);
        out.push_str(text);
        rest = &tail[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The .app folder this process runs from.
fn bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.ancestors()
        .nth(3)
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
        .ok_or_else(|| "Harness is not running from an app, so it does not update itself.".into())
}

fn writable(path: &Path) -> bool {
    std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0)
}

/// `[major, minor, patch]` of "1.2.3".
fn parse(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    let v = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(v)
}

/// HTTPS only, redirects included unless `--no-location` follows; `--disable` (first) skips the user's ~/.curlrc. The User-Agent names only the app.
fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("/usr/bin/curl")
        .args(["--disable", "--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "15", "--user-agent", "Harness"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("Could not reach GitHub: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// Its output, or its error output when it fails.
fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A private temporary folder for one update; on drop, on success and on every failure, detaches the disk image and
/// removes the folder and any half-installed copy.
struct Scratch {
    dir: PathBuf,
    mounted: bool,
    staged: Option<PathBuf>,
}

impl Scratch {
    fn new() -> Result<Self, String> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("harness-update-{}-{nanos}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("Could not make a temporary folder: {e}"))?;
        Ok(Scratch { dir, mounted: false, staged: None })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(staged) = &self.staged {
            let _ = std::fs::remove_dir_all(staged);
        }
        let mount = self.dir.join("mount");
        let detach = |force: bool| {
            run(Command::new("/usr/bin/hdiutil").arg("detach").args(force.then_some("-force")).arg(&mount)).is_ok()
        };
        if self.mounted && !detach(false) && !detach(true) {
            // Left in place rather than deleting through a disk image that is still attached.
            eprintln!("Harness could not detach {}", mount.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
