//! Pseudo-terminals attached to the tmux sessions that Claude Code runs in, and the first-start setup's
//! Claude Code, which runs in one directly. No Tauri.
//!
//! Runs the `tmux` client, so Unix only.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Mutex;

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
}

/// Open terminals by the id the front end gave them.
#[derive(Default)]
pub struct Terminals(Mutex<HashMap<String, Term>>);

fn size(rows: u16, cols: u16) -> PtySize {
    PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
}

impl Terminals {
    /// Attaches a new tmux client to `session` and passes everything it prints to `on_output`
    /// until it exits. An open terminal with the same id is closed first.
    pub fn open(
        &self,
        id: &str,
        session: &str,
        rows: u16,
        cols: u16,
        on_output: impl FnMut(Vec<u8>) + Send + 'static,
    ) -> Result<(), String> {
        let mut cmd = CommandBuilder::new("tmux");
        // `=` makes tmux match the name exactly rather than as a prefix or pattern. `-T hyperlinks` has tmux pass
        // OSC 8 links on to xterm.js, which its terminal-features do not grant xterm-256color by default.
        // `-u`: an app started by macOS has no locale, and tmux then draws `_` for every non-ASCII character.
        cmd.args(["-u", "-T", "hyperlinks", "attach-session", "-t", &format!("={session}")]);
        // The app is often started from inside tmux, and tmux refuses to nest when TMUX is set.
        cmd.env_remove("TMUX");
        self.spawn(id, cmd, rows, cols, on_output)
    }

    /// Runs `cmd` in a new pseudo-terminal and passes everything it prints to `on_output`, then an empty chunk when it exits.
    /// The first-start setup's Claude Code runs this way, without tmux, which may be what is missing.
    /// An open terminal with the same id is closed first.
    pub fn spawn(
        &self,
        id: &str,
        mut cmd: CommandBuilder,
        rows: u16,
        cols: u16,
        mut on_output: impl FnMut(Vec<u8>) + Send + 'static,
    ) -> Result<(), String> {
        let pair = native_pty_system().openpty(size(rows, cols)).map_err(|e| e.to_string())?;
        cmd.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                on_output(buf[..n].to_vec());
            }
            // The end of output: the program exited (or was closed). The setup page offers to start it again.
            on_output(Vec::new());
        });
        let old = self.lock()?.insert(id.to_string(), Term { master: pair.master, writer, child });
        if let Some(t) = old {
            kill(t);
        }
        Ok(())
    }

    // An unknown id is a terminal still opening or already closed (a React remount), so there is nothing to do.
    pub fn write(&self, id: &str, data: &[u8]) -> Result<(), String> {
        match self.lock()?.get_mut(id) {
            Some(t) => t.writer.write_all(data).map_err(|e| e.to_string()),
            None => Ok(()),
        }
    }

    pub fn resize(&self, id: &str, rows: u16, cols: u16) -> Result<(), String> {
        match self.lock()?.get(id) {
            Some(t) => t.master.resize(size(rows, cols)).map_err(|e| e.to_string()),
            None => Ok(()),
        }
    }

    pub fn close(&self, id: &str) -> Result<(), String> {
        if let Some(t) = self.lock()?.remove(id) {
            kill(t);
        }
        Ok(())
    }

    pub fn close_all(&self) {
        if let Ok(mut terms) = self.0.lock() {
            terms.drain().for_each(|(_, t)| kill(t));
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, Term>>, String> {
        self.0.lock().map_err(|e| e.to_string())
    }
}

/// Ends the tmux client only; the tmux session and the Claude Code inside it keep running. For the setup
/// terminal it ends that Claude Code itself.
fn kill(mut t: Term) {
    let _ = t.child.kill();
    // Reap it off the caller's thread so a slow exit cannot block the UI.
    std::thread::spawn(move || {
        let _ = t.child.wait();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Duration;

    /// `sh -c script`, run in the temp folder.
    fn sh(script: &str) -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd.cwd(std::env::temp_dir());
        cmd
    }

    /// Spawns `cmd` as `id` and returns the chunks it prints.
    fn spawn(terms: &Terminals, id: &str, cmd: CommandBuilder) -> Receiver<Vec<u8>> {
        let (tx, rx) = channel();
        terms.spawn(id, cmd, 24, 80, move |chunk| { let _ = tx.send(chunk); }).unwrap();
        rx
    }

    /// Everything printed up to the empty chunk that marks the end, which must come within 5 seconds.
    fn until_end(rx: &Receiver<Vec<u8>>) -> String {
        let mut out = Vec::new();
        loop {
            let chunk = rx.recv_timeout(Duration::from_secs(5)).expect("the end of output");
            if chunk.is_empty() {
                return String::from_utf8_lossy(&out).into_owned();
            }
            out.extend(chunk);
        }
    }

    #[test]
    fn spawn_runs_the_command_in_a_terminal_of_the_given_size_then_sends_an_empty_chunk() {
        let terms = Terminals::default();
        let out = until_end(&spawn(&terms, "a", sh("echo \"term=$TERM\"; stty size")));
        assert!(out.contains("term=xterm-256color"), "{out:?}");
        assert!(out.contains("24 80"), "{out:?}");
        terms.close_all();
    }

    #[test]
    fn spawn_passes_long_output_on_whole() {
        let terms = Terminals::default();
        let out = until_end(&spawn(&terms, "a", sh("i=0; while [ $i -lt 4000 ]; do printf 0123456789; i=$((i+1)); done; echo")));
        assert_eq!(out.matches("0123456789").count(), 4000, "{}", out.len());
        terms.close_all();
    }

    #[test]
    fn spawn_keeps_the_terminal_for_write_and_resize() {
        let terms = Terminals::default();
        let rx = spawn(&terms, "a", sh("read line; echo \"got=$line\"; stty size"));
        terms.resize("a", 30, 100).unwrap();
        terms.write("a", b"hello\n").unwrap();
        let out = until_end(&rx);
        assert!(out.contains("got=hello"), "{out:?}");
        assert!(out.contains("30 100"), "{out:?}");
        terms.close("a").unwrap();
    }

    #[test]
    fn spawn_with_an_open_id_ends_the_old_terminal() {
        let terms = Terminals::default();
        let old = spawn(&terms, "a", sh("echo ready; exec sleep 30"));
        let first = old.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(String::from_utf8_lossy(&first).contains("ready"), "{first:?}");
        let new = spawn(&terms, "a", sh("exec sleep 30"));
        until_end(&old);
        assert_eq!(terms.lock().unwrap().len(), 1);
        terms.close("a").unwrap();
        until_end(&new);
        assert!(terms.lock().unwrap().is_empty());
    }

    #[test]
    fn spawn_reports_a_program_that_cannot_start() {
        let terms = Terminals::default();
        let mut cmd = CommandBuilder::new("/nonexistent/harness-program");
        cmd.cwd(std::env::temp_dir());
        let err = terms.spawn("a", cmd, 24, 80, |_| {}).unwrap_err();
        assert!(err.contains("/nonexistent/harness-program"), "{err}");
        assert!(terms.lock().unwrap().is_empty());
    }
}
