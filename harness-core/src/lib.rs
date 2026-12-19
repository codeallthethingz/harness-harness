//! What the `harness` commands an agent or Claude Code runs need, without the app's window: the database, git, tmux,
//! the agents' accounts and sessions, and the commands themselves (`HARNESS_COMMANDS`, `HOOK_COMMANDS`, `dispatch`).
//! Both the app (`harness`) and the small `harness-command` binary that Claude Code's status line and hooks run link
//! it; it links no Tauri, WebKit or AppKit, so a command starts in a few milliseconds.

#[cfg(windows)]
compile_error!("Harness does not support Windows.");

pub mod accounts;
pub mod agent;
pub mod check;
pub mod cli;
pub mod code;
pub mod db;
pub mod git;
pub mod global_metrics;
pub mod kache;
pub mod names;
pub mod pr;
pub mod prompts;
pub mod proxy;
pub mod queue;
pub mod search_path;
pub mod secrets;
pub mod servers;
pub mod sessions;
pub mod tmux;
pub mod usage;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;

pub type Db = Mutex<Connection>;

pub fn with_db<T>(db: &Db, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
    f(&*db.lock().map_err(|e| e.to_string())?)
}

/// The app's identifier, naming its data folder; a debug build's differs, so `cargo tauri dev` never opens the
/// installed app's database and queue.
pub fn identifier() -> &'static str {
    if cfg!(debug_assertions) { "dev.harness.desktop.dev" } else { "dev.harness.desktop" }
}

/// The binary that runs the `harness` commands and hooks: `harness-command` next to the running binary `exe`, which
/// starts without loading the app's window libraries; `exe` itself when it is missing, as in a build without it.
pub fn command_binary(exe: PathBuf) -> PathBuf {
    let command = exe.with_file_name("harness-command");
    if command.is_file() { command } else { exe }
}

/// A `harness` command an agent runs: its words (`name`), its usage line, what it does, and what runs it, which prints
/// its output and returns the exit code. The CLI's dispatch, its usage text and usage errors (`usage`), and the message
/// that tells running agents about a command an update added (queue.rs `announce_commands`) all read from this table.
pub struct HarnessCommand {
    pub name: &'static str,
    pub usage: &'static str,
    pub about: &'static str,
    pub run: fn(&[String]) -> i32,
}

/// Every `harness` command an agent may run. Each name is unique, and no name is the start of another.
pub const HARNESS_COMMANDS: &[HarnessCommand] = &[
    HarnessCommand {
        name: "secret request",
        usage: "secret request <name> \"<why it is needed>\"",
        about: "Ask the user for a secret; prints the path of a file that holds it.",
        run: secrets::request,
    },
    HarnessCommand { name: "secret done", usage: "secret done <path>", about: "Delete that file.", run: secrets::done },
    HarnessCommand {
        name: "queue add",
        usage: "queue add <file>",
        about: "Propose the file's text as a queue item of this conversation's project.",
        run: |a| print(cli::queue_add(a).map(|id| id.to_string())),
    },
    HarnessCommand {
        name: "queue cleanup",
        usage: "queue cleanup <file>",
        about: "Add the file's text to this project's queue as a chore.",
        run: |a| print(cli::queue_cleanup(a).map(|id| id.to_string())),
    },
    HarnessCommand {
        name: "queue move",
        usage: "queue move <number> <project name or id>",
        about: "Move queue item <number> to another project's queue.",
        run: |a| print(cli::queue_move(a)),
    },
    HarnessCommand {
        name: "queue projects",
        usage: "queue projects",
        about: "List the projects that are not archived: id, name and the paths of their project contexts.",
        run: |a| print(cli::queue_projects(a)),
    },
    HarnessCommand {
        name: "item tick",
        usage: "item tick <number> \"<box text>\"",
        about: "Tick the one box in queue item <number>'s brief whose text matches.",
        run: |a| print(cli::item_tick(a).map(|()| String::new())),
    },
    HarnessCommand {
        name: "message",
        usage: "message <number> \"<text>\"",
        about: "Post <text> into conversation <number> as if the user had typed it.",
        run: |a| print(cli::message_cli(a)),
    },
    HarnessCommand {
        name: "server",
        usage: "server [--user-facing] <name> <url> \"<command>\"",
        about: "Copy this working tree and run <command> on the copy as a server at <url>, and print its process id. With --user-facing it is for the user to look at: listed on the project's row until the user deletes it. Without, it is yours for tests and builds: hidden, and stopped when you end. Run it again with the same <name> to restart the server: the old one stops and is deleted, and a fresh copy of this working tree runs the new command.",
        run: |a| print(servers::server_cli(a)),
    },
    HarnessCommand {
        name: "check",
        usage: "check [--rust | --ui]",
        about: "Run this working tree's checks from .github/workflows/check.yml at once, plus cargo clippy, after npm ci when node_modules is out of date. Prints one line per step and the error lines of each failed one; --rust or --ui runs one side only.",
        run: check::run_cli,
    },
    HarnessCommand {
        name: "worktree",
        usage: "worktree <branch>",
        about: "Take a working tree of this repository with <branch> checked out and print its path, trying every 10 seconds for 2 minutes while every tree is in use. A queue worker leaves out <branch> and gets its folder, branch and report file.",
        run: |a| print(cli::worktree_cli(a)),
    },
    HarnessCommand {
        name: "pr",
        usage: "pr [--wait]",
        about: "Show this working tree's branch: its pull request's number, state and merge state, how far it is ahead of and behind origin/<base> (fetching first), each check's result, and the failing lines of each failed job's log. With --wait, first wait quietly until no check is running (at most 30 minutes).",
        run: |a| print(pr::pr_cli(a)),
    },
    HarnessCommand {
        name: "code def",
        usage: "code def <name>",
        about: "Print each definition of <name> (a function, method, type, impl block's method or component; Foo::bar for bar in Foo) in the Rust, TypeScript and TSX files under this folder: its path and line range, then its doc comments and whole body with line numbers.",
        run: code::def_cli,
    },
    HarnessCommand {
        name: "code refs",
        usage: "code refs <name>",
        about: "List each line under this folder that uses <name>, other than its definitions: path:line, the definition it is in, and the line.",
        run: code::refs_cli,
    },
    HarnessCommand {
        name: "code outline",
        usage: "code outline <file>",
        about: "List the definitions in <file>, nested, with their line ranges.",
        run: code::outline_cli,
    },
];

/// Prints what a command gave: its output on stdout (nothing when it is empty) for 0, or its error on stderr for 1.
fn print(result: Result<String, String>) -> i32 {
    match result {
        Ok(out) if out.is_empty() => 0,
        Ok(out) => {
            println!("{out}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// The command in `HARNESS_COMMANDS` whose words start `args`, with the arguments after them.
fn find_command(args: &[String]) -> Option<(&'static HarnessCommand, &[String])> {
    HARNESS_COMMANDS.iter().find_map(|c| {
        let words: Vec<&str> = c.name.split(' ').collect();
        let matches = args.len() >= words.len() && args.iter().zip(&words).all(|(a, w)| a == w);
        matches.then(|| (c, &args[words.len()..]))
    })
}

/// The usage error of command `name`: `Usage: harness-command <its usage line>`.
pub fn usage(name: &str) -> String {
    let line = HARNESS_COMMANDS.iter().find(|c| c.name == name).map_or(name, |c| c.usage);
    format!("Usage: harness-command {line}")
}

/// What `--help` prints: every command in `HARNESS_COMMANDS` with what it does. `opens_app` says whether the binary
/// opens the Harness app when given no command, as the app does and `harness-command` does not.
pub fn help(opens_app: bool) -> String {
    let commands: Vec<(String, &str)> =
        HARNESS_COMMANDS.iter().map(|c| (c.usage.to_string(), c.about)).chain([("-h, --help".to_string(), "Show this text.")]).collect();
    let hooks: Vec<(String, &str)> = HOOK_COMMANDS.iter().map(|(name, about)| (format!("{name} <dir>"), *about)).collect();
    let width = commands.iter().chain(&hooks).map(|(u, _)| u.chars().count()).max().unwrap_or(0) + 3;
    let lines = |rows: &[(String, &str)]| -> String { rows.iter().map(|(u, a)| format!("  {u:<width$}{a}\n")).collect() };
    format!(
        "Usage: harness [command]\n\n{}Commands:\n{}\nRun by Claude Code as a session's status line and hooks, not by hand:\n{}",
        if opens_app { "With no command, opens the Harness app. " } else { "" },
        lines(&commands),
        lines(&hooks)
    )
}

/// The hook commands Claude Code runs with a session's folder (usage.rs `run`), each with what it does.
pub const HOOK_COMMANDS: &[(&str, &str)] = &[
    ("statusline", "The session's status line: records its usage and context window for <dir>."),
    ("limit-hit", "Hook for a refused request: marks the session's account as at its limit."),
    ("stop-failure", "Hook for a turn that ended in an error: records the failed turn."),
    ("turn-end", "Hook for a finished turn: records the turn's end."),
    ("compact-start", "Hook for a compaction's start: records when it started."),
];

/// Runs the hook or command `args` (the words after the program's name) names, and gives its exit code; None when
/// they name neither, for the caller to open the window or print the help.
pub fn dispatch(args: &[String]) -> Option<i32> {
    // Claude Code runs a hook with a session's folder (usage.rs `run`).
    if let [what, dir] = args {
        if HOOK_COMMANDS.iter().any(|(name, _)| name == what) {
            return Some(usage::run(what, Path::new(dir)));
        }
    }
    // The app starts the prompt-trimming proxy (proxy.rs `ensure`); it is no command for agents.
    if args == [PROXY_COMMAND] {
        return Some(proxy::serve_cli());
    }
    find_command(args).map(|(command, rest)| (command.run)(rest))
}

/// The word that runs the prompt-trimming proxy (proxy.rs).
pub const PROXY_COMMAND: &str = "proxy";

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn every_command_in_the_table_is_dispatched_with_the_arguments_after_its_name() {
        for c in HARNESS_COMMANDS {
            let args = strings(&[c.name.split(' ').collect::<Vec<_>>(), vec!["a", "b"]].concat());
            let (found, rest) = find_command(&args).unwrap_or_else(|| panic!("{} is not dispatched", c.name));
            assert_eq!((found.name, rest), (c.name, &strings(&["a", "b"])[..]));
        }
    }

    #[test]
    fn no_command_name_starts_another() {
        for a in HARNESS_COMMANDS {
            for b in HARNESS_COMMANDS.iter().filter(|b| b.name != a.name) {
                assert!(!b.name.starts_with(&format!("{} ", a.name)), "{} starts {}", a.name, b.name);
            }
        }
        let mut names: Vec<_> = HARNESS_COMMANDS.iter().map(|c| c.name).collect();
        names.dedup();
        assert_eq!(names.len(), HARNESS_COMMANDS.len());
    }

    #[test]
    fn words_that_are_no_command_find_none() {
        for a in [&[][..], &["queue"], &["queue", "list"], &["secret"], &["code"], &["bogus"], &["statusline", "/tmp"], &["-h"]] {
            assert!(find_command(&strings(a)).is_none(), "{a:?}");
        }
    }

    #[test]
    fn a_usage_error_gives_the_commands_usage_line() {
        assert_eq!(usage("item tick"), "Usage: harness-command item tick <number> \"<box text>\"");
        assert_eq!(usage("worktree"), "Usage: harness-command worktree <branch>");
        assert_eq!(usage("bogus"), "Usage: harness-command bogus");
    }

    #[test]
    fn help_lists_every_command_with_what_it_does_in_one_column() {
        let text = help(false);
        assert!(text.starts_with("Usage: harness [command]\n\nCommands:\n"));
        let column = text.lines().find_map(|l| l.find("Show this text.")).unwrap();
        for c in HARNESS_COMMANDS {
            let line = text.lines().find(|l| l.starts_with(&format!("  {} ", c.usage))).unwrap_or_else(|| panic!("{}", c.usage));
            assert_eq!(line.find(c.about), Some(column), "{line}");
        }
        assert!(text.contains("  -h, --help "));
        assert!(text.contains("Run it again with the same <name> to restart the server:"));
        let (_, hooks) = text.split_once("Run by Claude Code as a session's status line and hooks, not by hand:\n").unwrap();
        for (name, about) in HOOK_COMMANDS {
            let line = hooks.lines().find(|l| l.starts_with(&format!("  {name} <dir> "))).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(line.find(about), Some(column), "{line}");
        }
    }

    #[test]
    fn only_the_apps_help_says_it_opens_the_app_with_no_command() {
        assert!(help(true).starts_with("Usage: harness [command]\n\nWith no command, opens the Harness app. Commands:\n"));
        assert!(!help(false).contains("opens the Harness app"));
    }

    #[test]
    fn harness_command_next_to_the_app_runs_the_commands_and_the_app_itself_without_it() {
        let folder = std::env::temp_dir().join(format!("harness-command-binary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let app = folder.join("harness");
        assert_eq!(command_binary(app.clone()), app);
        std::fs::write(folder.join("harness-command"), "").unwrap();
        assert_eq!(command_binary(app), folder.join("harness-command"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn print_gives_0_for_output_and_1_for_an_error() {
        assert_eq!(print(Ok(String::new())), 0);
        assert_eq!(print(Ok("12".into())), 0);
        assert_eq!(print(Err("No.".into())), 1);
    }

    #[test]
    fn a_command_given_the_wrong_arguments_fails_with_its_usage() {
        let fails = |name: &str, args: &[&str]| (HARNESS_COMMANDS.iter().find(|c| c.name == name).unwrap().run)(&strings(args));
        assert_eq!(fails("secret request", &["only-a-name"]), 2);
        assert_eq!(fails("secret done", &[]), 2);
        for name in ["code def", "code refs", "code outline"] {
            assert_eq!(fails(name, &[]), 2, "{name}");
            assert_eq!(fails(name, &["a", "b"]), 2, "{name}");
        }
        for name in ["queue add", "queue cleanup", "item tick", "message", "server"] {
            assert_eq!(fails(name, &[]), 1, "{name}");
        }
        assert_eq!(fails("pr", &["--now"]), 1);
    }

    #[test]
    fn dispatch_runs_a_command_and_gives_none_for_words_that_name_nothing() {
        assert_eq!(dispatch(&strings(&["secret", "done"])), Some(2));
        assert_eq!(dispatch(&strings(&["server"])), Some(1));
        // A hook takes exactly one folder; with any other count it is no command.
        for a in [&[][..], &["bogus"], &["statusline"], &["statusline", "/tmp", "extra"], &["bogus", "/tmp"]] {
            assert_eq!(dispatch(&strings(a)), None, "{a:?}");
        }
    }

    #[test]
    fn secret_done_refuses_a_file_outside_harnesss_secrets_folder() {
        let done = HARNESS_COMMANDS.iter().find(|c| c.name == "secret done").unwrap().run;
        assert_eq!(done(&strings(&["/etc/hosts"])), 1);
        assert!(std::path::Path::new("/etc/hosts").exists());
    }
}
