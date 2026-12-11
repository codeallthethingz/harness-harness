//! Lets an agent get a secret (an API key, a password) from the user without it entering any Claude session. The
//! agent runs `harness secret request <name> <reason>`; that process connects to a Unix socket the app listens on,
//! the app shows a paste box on the Mac and on the phone, writes what the user pastes to a file readable only by this
//! user, and answers with the file's path, which the command prints. `harness secret done <path>` deletes the file.
//! The value is never printed, logged, stored in the database, or sent back over the socket.
//!
//! The socket and the files are in `dir`, a folder of this user's temporary folder that only this user can open, so
//! only this user's processes can ask. Each file is deleted after `KEEP` if no one says done, and any file older than
//! that when the app starts.

use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::AppHandle;

/// How long a saved secret's file is kept when no one says done.
const KEEP: Duration = Duration::from_secs(10 * 60);
/// How long a request waits for the user. Claude Code's Bash tool stops a command after at most 10 minutes.
const WAIT: Duration = Duration::from_secs(10 * 60);
const SOCKET: &str = "request.sock";
/// How often the app checks that its socket still answers.
const CHECK: Duration = Duration::from_secs(2);

#[derive(Clone, Serialize)]
pub struct Request {
    id: String,
    name: String,
    reason: String,
}

/// Requests waiting for the user, each with where its path (or None, cancelled) goes.
static PENDING: Mutex<Vec<(Request, Sender<Option<String>>)>> = Mutex::new(Vec::new());

fn dir() -> PathBuf {
    std::env::temp_dir().join(if cfg!(debug_assertions) { "harness-secrets-dev" } else { "harness-secrets" })
}

/// The socket's path, as written and with symbolic links resolved (`/var` is one on macOS), for Claude Code's sandbox.
pub fn socket_paths() -> Vec<String> {
    let mut paths = vec![dir().join(SOCKET)];
    if let Ok(real) = dir().canonicalize() {
        paths.push(real.join(SOCKET));
    }
    paths.dedup();
    paths.iter().map(|p| p.to_string_lossy().into_owned()).collect()
}

fn make_dir() -> std::io::Result<PathBuf> {
    let dir = dir();
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    // `mode` applies only to a folder it creates.
    std::fs::set_permissions(&dir, Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Deletes secret files left from earlier runs, then listens for requests; best effort, on a thread of its own. Every
/// `CHECK` it makes sure the socket still answers: another Harness that started (a second launch, or the updater's
/// relaunch) may have replaced it and quit, and then this app binds it again.
pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let Ok(dir) = make_dir() else { return };
        remove_old(&dir);
        let mut ours = None;
        loop {
            if let Some(listener) = claim(&dir, &mut ours) {
                let app = app.clone();
                // A listener replaced on disk keeps its thread, idle; that happens only when another Harness starts.
                std::thread::spawn(move || {
                    for stream in listener.incoming().flatten() {
                        let app = app.clone();
                        std::thread::spawn(move || serve(&app, stream));
                    }
                });
            }
            std::thread::sleep(CHECK);
        }
    });
}

/// Deletes the files older than `KEEP`: newer ones may belong to another Harness that is still running.
fn remove_old(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() >= KEEP);
        if old && entry.file_name() != SOCKET {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Binds the socket in `dir`, unless it is the one this app bound (inode `ours`) or another Harness answers on it.
fn claim(dir: &Path, ours: &mut Option<u64>) -> Option<UnixListener> {
    let path = dir.join(SOCKET);
    let inode = || std::fs::metadata(&path).ok().map(|m| m.ino());
    if ours.is_some() && inode() == *ours {
        return None;
    }
    if UnixStream::connect(&path).is_ok() {
        return None;
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).ok()?;
    *ours = inode();
    Some(listener)
}

/// One request: reads the name and reason lines, waits for the user, and writes back the path or an error line.
fn serve(app: &AppHandle, mut stream: UnixStream) {
    let Ok(reader) = stream.try_clone() else { return };
    let mut lines = BufReader::new(reader).take(4096).lines();
    let (Some(Ok(name)), Some(Ok(reason))) = (lines.next(), lines.next()) else { return };
    let request = Request { id: uuid::Uuid::new_v4().to_string(), name, reason };
    let (tx, rx) = mpsc::channel();
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).push((request.clone(), tx));
    crate::notify::send(app, "Harness", &format!("An agent asks you to paste a secret: {}", request.name), serde_json::json!({}));
    let start = Instant::now();
    let answer = loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Some(path)) => break Ok(path),
            Ok(None) | Err(RecvTimeoutError::Disconnected) => break Err("The user cancelled the request."),
            Err(RecvTimeoutError::Timeout) if start.elapsed() >= WAIT => break Err("No secret was pasted within 10 minutes."),
            // The command was stopped: take the box away.
            Err(RecvTimeoutError::Timeout) if closed(&stream) => break Err(""),
            Err(RecvTimeoutError::Timeout) => {}
        }
    };
    take(&request.id);
    let line = match answer {
        Ok(path) => path,
        Err(e) => format!("Error: {e}"),
    };
    let _ = stream.write_all(format!("{line}\n").as_bytes());
}

/// Whether the requesting command hung up.
fn closed(stream: &UnixStream) -> bool {
    let mut byte = 0u8;
    // SAFETY: reads at most one byte into `byte`, which outlives the call; MSG_PEEK leaves it in the socket.
    let n = unsafe { libc::recv(stream.as_raw_fd(), (&mut byte as *mut u8).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
    n == 0
}

fn take(id: &str) -> Option<Sender<Option<String>>> {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let i = pending.iter().position(|(r, _)| r.id == id)?;
    Some(pending.remove(i).1)
}

/// The requests waiting for the user, oldest first.
pub fn requests() -> Vec<Request> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(r, _)| r.clone()).collect()
}

/// Writes `value` to a new file only this user can read, hands its path to the waiting command, and deletes the file
/// after `KEEP`. Errors never contain the value.
pub fn save(id: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("Paste the secret first.".into());
    }
    let tx = take(id).ok_or("This request is no longer waiting: the agent stopped or it timed out.")?;
    let fail = |e: std::io::Error| format!("Could not save the secret on the Mac: {e}");
    let path = make_dir().map_err(fail)?.join(uuid::Uuid::new_v4().simple().to_string());
    let written = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).and_then(|mut f| f.write_all(value.as_bytes()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(fail(e));
    }
    let kept = path.clone();
    std::thread::spawn(move || {
        std::thread::sleep(KEEP);
        let _ = std::fs::remove_file(kept);
    });
    let path = path.to_string_lossy().into_owned();
    if tx.send(Some(path.clone())).is_err() {
        let _ = std::fs::remove_file(&path);
        return Err("The agent stopped waiting, so the secret was not saved.".into());
    }
    Ok(())
}

pub fn cancel(id: &str) {
    if let Some(tx) = take(id) {
        let _ = tx.send(None);
    }
}

/// `harness secret request <name> <reason>` and `harness secret done <path>`, run by an agent; returns the exit code.
pub fn run(args: &[String]) -> i32 {
    match args {
        [what, name, reason] if what == "request" => {
            let asked = UnixStream::connect(dir().join(SOCKET)).and_then(|mut s| {
                let flat = |t: &str| t.replace(['\n', '\r'], " ");
                s.write_all(format!("{}\n{}\n", flat(name), flat(reason)).as_bytes())?;
                let mut line = String::new();
                BufReader::new(s).read_line(&mut line)?;
                Ok(line)
            });
            match asked {
                Ok(line) if line.starts_with('/') => {
                    print!("{line}");
                    0
                }
                Ok(line) if !line.trim().is_empty() => {
                    eprint!("{line}");
                    1
                }
                Ok(_) => {
                    eprintln!("Error: Harness closed the request.");
                    1
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound) => {
                    eprintln!("Error: the Harness app is not answering. Ask the user to quit Harness and open it again, then run this command again. ({e})");
                    1
                }
                Err(e) => {
                    eprintln!("Error: could not reach the Harness app. Is it open? ({e})");
                    1
                }
            }
        }
        [what, path] if what == "done" => {
            let p = Path::new(path);
            // `parent` is lexical, so a path with `..` in it never counts.
            if p.parent() != Some(dir().as_path()) || p.file_name().is_some_and(|f| f == SOCKET) {
                eprintln!("Error: {path} is not a secret file from Harness.");
                return 1;
            }
            match std::fs::remove_file(p) {
                Ok(()) => 0,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                Err(e) => {
                    eprintln!("Error: could not delete {path}: {e}");
                    1
                }
            }
        }
        _ => {
            eprintln!("Usage: harness secret request <name> \"<reason>\"\n       harness secret done <path>");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new folder of its own, never the app's real one (a running Harness uses that).
    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("hs-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir(&d).unwrap();
            TempDir(d)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn answer(listener: UnixListener) {
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let _ = s.write_all(b"first\n");
            }
        });
    }

    fn reply(dir: &Path) -> std::io::Result<String> {
        let mut line = String::new();
        BufReader::new(UnixStream::connect(dir.join(SOCKET))?).read_line(&mut line)?;
        Ok(line)
    }

    #[test]
    fn a_second_app_that_starts_and_quits_leaves_the_first_reachable() {
        let dir = TempDir::new();
        answer(claim(dir.path(), &mut None).unwrap());
        let file = dir.path().join("abc");
        std::fs::write(&file, "secret").unwrap();
        remove_old(dir.path());
        drop(claim(dir.path(), &mut None));
        assert_eq!(reply(dir.path()).unwrap(), "first\n");
        assert!(file.exists(), "the first app's secret file was deleted");
    }

    #[test]
    fn the_app_binds_again_when_its_socket_is_replaced_by_one_no_one_answers() {
        let dir = TempDir::new();
        let mut ours = None;
        answer(claim(dir.path(), &mut ours).unwrap());
        assert!(claim(dir.path(), &mut ours).is_none(), "bound again while its own socket was in place");
        // Another app replaced the socket, then quit.
        std::fs::remove_file(dir.path().join(SOCKET)).unwrap();
        drop(UnixListener::bind(dir.path().join(SOCKET)).unwrap());
        assert!(reply(dir.path()).is_err());
        answer(claim(dir.path(), &mut ours).unwrap());
        assert_eq!(reply(dir.path()).unwrap(), "first\n");
    }
}
