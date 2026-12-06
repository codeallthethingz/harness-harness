//! Keeps an installed Harness up to date: a few seconds after start and every few hours, asks GitHub for this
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
use std::time::Duration;

use tauri::{AppHandle, Manager};

const LATEST: &str = "https://api.github.com/repos/codeallthethingz/harness-harness/releases/latest";
const DOWNLOADS: &str = "https://github.com/codeallthethingz/harness-harness/releases/download/";
const IDENTIFIER: &str = "dev.harness.desktop";
const FIRST_CHECK: Duration = Duration::from_secs(5);
const RECHECK: Duration = Duration::from_secs(6 * 60 * 60);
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
    /// Installed; it runs from the next start.
    Ready { version: String },
    Failed { reason: String },
    Dev,
}

#[derive(Default)]
pub struct Updates(Mutex<State>);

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

/// Checks now and then every `RECHECK`, for as long as the app runs.
pub fn start(app: AppHandle) {
    if cfg!(debug_assertions) {
        *lock(&app) = State::Dev;
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        loop {
            check(&app);
            std::thread::sleep(RECHECK);
        }
    });
}

/// Starts a check on its own thread, unless one is running or an update is already installed, and returns at once.
pub fn check(app: &AppHandle) {
    {
        let mut state = lock(app);
        if matches!(*state, State::Dev | State::Checking | State::Downloading { .. } | State::Ready { .. }) {
            return;
        }
        *state = State::Checking;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let state = match update(&app) {
            Ok(None) => State::UpToDate,
            Ok(Some(version)) => State::Ready { version },
            Err(reason) => {
                eprintln!("Harness could not update itself: {reason}");
                State::Failed { reason }
            }
        };
        *lock(&app) = state;
    });
}

/// Quits and opens the installed app, which is now the new version. Through the normal exit, so the Exit hook in
/// main.rs runs first; Tauri then relaunches the bundle at the path this process started from with `open -n`.
pub fn restart(app: &AppHandle) -> Result<(), String> {
    if !matches!(*lock(app), State::Ready { .. }) {
        return Err("No new version is installed yet.".into());
    }
    app.request_restart();
    Ok(())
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
    let running = &app.package_info().version;
    if latest <= [running.major, running.minor, running.patch] {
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

    *lock(app) = State::Downloading { version: version.into() };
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

/// HTTPS only, redirects included; `--disable` (first) skips the user's ~/.curlrc. The User-Agent names only the app.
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
