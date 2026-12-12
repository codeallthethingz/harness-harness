//! Gives an app opened from Finder or the Dock the PATH of the user's login shell. macOS starts such an
//! app with only /usr/bin:/bin:/usr/sbin:/sbin, so `tmux`, `gh` and `claude` from Homebrew or
//! ~/.local/bin would not be found, and a tmux server the app starts would hand that PATH on to its
//! sessions. No Tauri.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const START: &str = "__HARNESS_PATH_START__";
const END: &str = "__HARNESS_PATH_END__";

/// Sets PATH when it lacks both /opt/homebrew/bin and /usr/local/bin, as it does for an app opened
/// from Finder; a start from a terminal keeps its PATH. Call before any other thread starts:
/// it changes the process environment.
pub fn fix() {
    let current = std::env::var("PATH").unwrap_or_default();
    let has = |path: &str, dir: &str| path.split(':').any(|d| d == dir);
    if has(&current, "/opt/homebrew/bin") || has(&current, "/usr/local/bin") {
        return;
    }
    let mut path = login_shell_path().unwrap_or(current);
    for dir in install_dirs() {
        if !has(&path, &dir) && Path::new(&dir).is_dir() {
            path = if path.is_empty() { dir } else { format!("{path}:{dir}") };
        }
    }
    std::env::set_var("PATH", path);
}

/// Where Homebrew (Apple Silicon, then Intel) and Claude Code's own installer put their programs.
pub fn install_dirs() -> [String; 3] {
    let home = std::env::var("HOME").unwrap_or_default();
    ["/opt/homebrew/bin".to_string(), "/usr/local/bin".to_string(), format!("{home}/.local/bin")]
}

/// PATH as the user's login, interactive shell sets it, or None if the shell fails or takes over 3 seconds.
fn login_shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    // printenv prints PATH with colons in every shell, fish included; the markers skip whatever the profile prints.
    let script = format!("echo {START}; /usr/bin/printenv PATH; echo {END}");
    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Polled rather than waited on in a thread: no other thread may exist while PATH is set.
    // shortcut: stdout is read only after exit, so a profile printing over 64 KB times out and the fallback is used.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = String::from_utf8_lossy(&child.wait_with_output().ok()?.stdout).into_owned();
    let path = out.split_once(START)?.1.split_once(END)?.0.trim();
    (!path.is_empty()).then(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    /// SHELL is process-wide, so the tests that set it take turns.
    static SHELL_VAR: Mutex<()> = Mutex::new(());

    /// Runs `login_shell_path` with SHELL set to `shell`, or to a script with `body` when `shell` is None.
    fn with_shell(shell: Option<&str>, body: &str) -> Option<String> {
        let _turn = SHELL_VAR.lock().unwrap_or_else(|e| e.into_inner());
        let script = std::env::temp_dir().join(format!("harness-fake-shell-{}", uuid::Uuid::new_v4()));
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let saved = std::env::var_os("SHELL");
        std::env::set_var("SHELL", shell.unwrap_or(script.to_str().unwrap()));
        let path = login_shell_path();
        match saved {
            Some(s) => std::env::set_var("SHELL", s),
            None => std::env::remove_var("SHELL"),
        }
        let _ = std::fs::remove_file(&script);
        path
    }

    #[test]
    fn reads_path_between_the_markers_from_a_login_interactive_shell() {
        let body = r#"[ "$1 $2 $3" = "-l -i -c" ] || exit 1
echo "profile noise"
PATH="/x/bin:/y/bin" exec /bin/sh -c "$4""#;
        assert_eq!(with_shell(None, body).as_deref(), Some("/x/bin:/y/bin"));
    }

    #[test]
    fn an_empty_path_is_none() {
        assert_eq!(with_shell(None, &format!("echo {START}; echo '  '; echo {END}")), None);
    }

    #[test]
    fn output_without_both_markers_is_none() {
        assert_eq!(with_shell(None, "echo /usr/bin"), None);
        assert_eq!(with_shell(None, &format!("echo {START}; echo /usr/bin")), None);
    }

    #[test]
    fn a_shell_that_cannot_start_is_none() {
        assert_eq!(with_shell(Some("/nonexistent/harness-shell"), ""), None);
    }

    #[test]
    fn a_shell_slower_than_three_seconds_is_killed_and_none() {
        let started = Instant::now();
        assert_eq!(with_shell(None, &format!("echo {START}; echo /usr/bin; echo {END}; exec sleep 10")), None);
        let took = started.elapsed();
        assert!(took >= Duration::from_secs(3) && took < Duration::from_secs(6), "{took:?}");
    }

    #[test]
    fn an_empty_shell_falls_back_to_zsh() {
        let path = with_shell(Some(""), "");
        if !Path::new("/bin/zsh").exists() {
            return assert_eq!(path, None); // Linux CI has no zsh.
        }
        let path = path.expect("zsh prints a PATH");
        assert!(path.split(':').any(|d| d == "/usr/bin" || d == "/bin"), "{path}");
    }
}
