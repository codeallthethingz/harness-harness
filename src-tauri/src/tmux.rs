//! Starting a project's Orchestrator, or a cloud session, inside a new tmux session, and listing tmux sessions. No Tauri.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Below this many columns a window is too narrow for side-by-side panes. A macro, so `concat!` can put it in the rules.
macro_rules! narrow_columns {
    () => {
        "120"
    };
}

fn tmux(args: &[&str]) -> Result<Output, String> {
    Command::new("tmux")
        .args(args)
        // As in terminal.rs: use the default tmux server, not the one the app may have been started in.
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => "`tmux` is not installed or not on the app's PATH.".to_string(),
            _ => e.to_string(),
        })
}

/// Runs tmux commands written to its stdin (`source-file -`), for a value that must not be on a command line.
fn tmux_stdin(commands: &str) -> Result<(), String> {
    let mut child = Command::new("tmux")
        .args(["source-file", "-"])
        .env_remove("TMUX")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        // Dropped: an error could quote the command, which holds the value.
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let written = child.stdin.take().map(|mut s| s.write_all(commands.as_bytes()));
    match (written, child.wait()) {
        (Some(Ok(())), Ok(status)) if status.success() => Ok(()),
        _ => Err("tmux refused the command.".into()),
    }
}

fn tmux_ok(args: &[&str]) -> Result<(), String> {
    let out = tmux(args)?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err.lines().next().unwrap_or("tmux refused the command.").trim().to_string())
}

/// Types `text` into the tmux pane `pane` (`%<number>`) as one bracketed paste, so several lines
/// arrive as one prompt, then presses Enter. Each of `images` (saved image paths) goes first, as a paste of
/// its own followed by a space: Claude Code attaches an image only when a paste is nothing but its path.
/// It reads the file in the background, so the text and Enter wait until the screen shows an `[Image #…]` marker
/// for each image; an Enter before that submits the text alone and leaves the image in the input.
/// Changes no other tmux state: no pane is selected, resized or zoomed.
pub fn send(pane: &str, images: &[String], text: &str) -> Result<(), String> {
    check_pane(pane)?;
    let markers = || screen_lines(pane).map(|l| l.iter().map(|l| l.matches("[Image #").count()).sum::<usize>());
    let before = if images.is_empty() { 0 } else { markers()? };
    for path in images {
        paste(pane, path)?;
        tmux_ok(&["send-keys", "-t", pane, "-l", " "])?;
    }
    // shortcut: counts markers on the visible screen and sends anyway after 5 s, so a marker scrolled off the
    // screen meanwhile only delays the send; read the input box itself if that delay shows up.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !images.is_empty() && markers()? < before + images.len() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !text.is_empty() {
        paste(pane, text)?;
    }
    tmux_ok(&["send-keys", "-t", pane, "Enter"])
}

/// One question's answer from the page: the chosen options' numbers (from 1), or for a single-choice question the
/// number of its "Type something." line with `text`.
#[derive(serde::Deserialize)]
pub struct Answer {
    picks: Vec<u8>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    multi: bool,
    /// For a dialog read from the screen (`sessions::Asked::screen`): the pick is reached with Down or Up and pressed with Enter.
    #[serde(default)]
    screen: bool,
}

/// Answers the AskUserQuestion prompt showing in `pane` with `answers`, one per question in order, by pressing keys as
/// a person would: a number picks a single choice and moves on, or toggles a multiple choice, which Right then leaves;
/// after the last, "1" presses "Submit answers" on the review screen, shown unless the prompt had one single choice.
/// shortcut: assumes the prompt still shows the question the page read, with the first choice focused, as nobody has
/// typed into it; read the screen before each key if answers start landing on the wrong question.
pub fn answer(pane: &str, answers: &[Answer]) -> Result<(), String> {
    if !prompting(pane)? {
        return Err("The question is no longer showing in its terminal.".into());
    }
    if answers.is_empty() || answers.iter().any(|a| a.picks.is_empty() || !a.multi && a.picks.len() > 1 || a.picks.iter().any(|n| !(1..=9).contains(n))) {
        return Err("Pick an answer for every question.".into());
    }
    // Claude Code reads keys as they arrive; keys sent in one go can land before the next question is drawn.
    let key = |k: &str, literal: bool| -> Result<(), String> {
        let args: &[&str] = if literal { &["send-keys", "-t", pane, "-l", k] } else { &["send-keys", "-t", pane, k] };
        tmux_ok(args)?;
        std::thread::sleep(std::time::Duration::from_millis(250));
        Ok(())
    };
    if answers[0].screen {
        let gone = || "The question is no longer showing in its terminal.".to_string();
        let (_, choices, at) = dialog(&screen_lines(pane)?).ok_or_else(gone)?;
        let to = usize::from(answers[0].picks[0]) - 1;
        if answers.len() > 1 || to >= choices.len() {
            return Err(gone());
        }
        for _ in 0..to.abs_diff(at) {
            key(if to > at { "Down" } else { "Up" }, false)?;
        }
        return key("Enter", false);
    }
    for a in answers {
        for n in &a.picks {
            key(&n.to_string(), true)?;
        }
        if a.multi {
            key("Right", false)?;
        } else if let Some(text) = a.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            // Enter would end the answer early, so a line break becomes a space.
            key(&text.replace(['\n', '\r'], " "), true)?;
            key("Enter", false)?;
        }
    }
    if answers.len() > 1 || answers[0].multi {
        key("1", true)?;
    }
    Ok(())
}

fn paste(pane: &str, text: &str) -> Result<(), String> {
    let buffer = "harness-send";
    tmux_ok(&["set-buffer", "-b", buffer, "--", text])?;
    // -d deletes the buffer once pasted; -p pastes it bracketed.
    tmux_ok(&["paste-buffer", "-p", "-d", "-b", buffer, "-t", pane])
}

fn check_pane(pane: &str) -> Result<(), String> {
    if !pane.strip_prefix('%').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return Err("This session is not running in tmux.".into());
    }
    Ok(())
}

/// Whether the tmux pane `pane` (`%<number>`) shows one of Claude Code's choice prompts, a question or a
/// permission prompt, where typed text and Enter would answer it. An error when the pane is gone.
/// shortcut: read from the screen: a selected choice (`❯ `, numbered or not) with "Esc to cancel" or "Esc to exit" in
/// the last 4 lines, or a selected numbered choice and a "Do you want to" line; a prompt Claude Code rewords is missed and the message is sent at once.
pub fn prompting(pane: &str) -> Result<bool, String> {
    screen_lines(pane).map(|l| prompting_lines(&l))
}

/// `prompting` for the screen's non-empty lines, trimmed.
fn prompting_lines(lines: &[String]) -> bool {
    footer(lines).is_some() && lines.iter().any(|l| l.starts_with("❯ "))
        || choice(lines) && lines.iter().any(|l| l.starts_with("Do you want to"))
}

/// The index of a dialog's footer in the last 4 lines: Claude Code ends a dialog with "Esc to cancel" or "Esc to exit",
/// depending on the dialog and its version.
fn footer(lines: &[String]) -> Option<usize> {
    let from = lines.len().saturating_sub(4);
    lines[from..].iter().position(|l| l.contains("Esc to cancel") || l.contains("Esc to exit")).map(|i| from + i)
}

/// The dialog showing in `pane` (see `prompting`), as `dialog` reads it; None when there is none.
pub fn screen_dialog(pane: &str) -> Result<Option<(String, Vec<String>, usize)>, String> {
    screen_lines(pane).map(|l| dialog(&l))
}

/// The dialog `prompting_lines` finds in `lines`: its text (the lines above its choices, below the last rule line),
/// its choices' labels, without their numbers, and the selected choice's index.
/// shortcut: unnumbered choices are taken to start at the selected one, as they do until someone presses Down or Up in
/// the terminal; a choice above it is read as text then.
fn dialog(lines: &[String]) -> Option<(String, Vec<String>, usize)> {
    if !prompting_lines(lines) {
        return None;
    }
    let end = footer(lines).unwrap_or(lines.len());
    let at = lines[..end].iter().rposition(|l| l.starts_with('❯'))?;
    let label = |l: &str| l.trim_start_matches('❯').trim_start().to_string();
    let number = |l: &str| {
        let (n, rest) = label(l).split_once(". ").map(|(n, r)| (n.to_string(), r.to_string()))?;
        n.parse::<u8>().ok().map(|n| (n, rest))
    };
    let (first, choices, selected) = match number(&lines[at]) {
        Some((n, _)) => {
            let first = lines[..=at].iter().rposition(|l| number(l).is_some_and(|(n, _)| n == 1))?;
            let choices: Vec<String> = lines[first..end].iter().filter_map(|l| number(l)).map(|(_, r)| r).collect();
            (first, choices, usize::from(n).checked_sub(1)?)
        }
        None => (at, lines[at..end].iter().map(|l| label(l)).collect(), 0),
    };
    let start = lines[..first].iter().rposition(|l| l.chars().all(|c| "─━╭╮╰╯│ ".contains(c))).map_or(0, |i| i + 1);
    Some((lines[start..first].join("\n"), choices, selected))
}

/// Marks `~/harness-harness/worktrees`, where the rules put every working tree, as trusted in Claude Code's config
/// (`$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json`), so a session given a new tree with `--add-dir` does not
/// stop on Claude Code's folder trust dialog: Claude Code takes trust from the nearest trusted parent of a folder
/// outside a repository, as a new tree's folder is until the agent adds the tree. Every account shares that config.
// shortcut: read, change and rename while Claude Code may be writing the same file; a write it makes in between is
// lost. Done once, as later starts find the key set; make it a lock if Claude Code ever publishes one.
pub fn trust_worktrees(home: &Path) -> Result<(), String> {
    let root = home.join("harness-harness/worktrees");
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let file = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home.into()).join(".claude.json");
    let config = match std::fs::read(&file) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", file.display()))?,
        Err(e) if e.kind() == ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e.to_string()),
    };
    let Some(config) = trusted(config, &root.to_string_lossy()) else { return Ok(()) };
    let temp = file.with_extension("json.harness");
    let mut f = std::fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
    f.write(true).create(true).truncate(true).open(&temp)
        .and_then(|mut f| f.write_all(serde_json::to_string_pretty(&config).unwrap_or_default().as_bytes()))
        .and_then(|_| std::fs::rename(&temp, &file))
        .map_err(|e| e.to_string())
}

/// `config` with `projects[dir].hasTrustDialogAccepted` set, keeping every other key; None when it is set already.
fn trusted(mut config: serde_json::Value, dir: &str) -> Option<serde_json::Value> {
    let projects = config.as_object_mut()?.entry("projects").or_insert_with(|| serde_json::json!({}));
    let project = projects.as_object_mut()?.entry(dir).or_insert_with(|| serde_json::json!({}));
    if project.get("hasTrustDialogAccepted") == Some(&serde_json::Value::Bool(true)) {
        return None;
    }
    project.as_object_mut()?.insert("hasTrustDialogAccepted".into(), true.into());
    Some(config)
}

/// Whether the pane shows any selected numbered choice (`❯ 1.`): stricter than `prompting`, for the assistant, whose
/// terminal is hidden, so Claude Code's first-start prompts (trusting the folder, signing in) count too.
pub fn choosing(pane: &str) -> Result<bool, String> {
    screen_lines(pane).map(|l| choice(&l))
}

/// Whether the screen's lines have a selected numbered choice.
fn choice(lines: &[String]) -> bool {
    lines.iter().any(|l| {
        l.strip_prefix('❯')
            .and_then(|r| r.trim_start().split_once('.'))
            .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The non-empty lines of the pane's screen, trimmed.
pub fn screen_lines(pane: &str) -> Result<Vec<String>, String> {
    check_pane(pane)?;
    let out = tmux(&["capture-pane", "-p", "-t", pane])?;
    if !out.status.success() {
        return Err("The terminal has closed.".into());
    }
    let screen = String::from_utf8_lossy(&out.stdout);
    Ok(screen.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
}

/// The `session_…` ID if `text` is `session_<letters and digits>` or `https://claude.ai/code/` and that,
/// optionally followed by `/`, `?` or `#` and anything after; None for anything else.
pub fn cloud_session_id(text: &str) -> Option<&str> {
    let id = match text.strip_prefix("https://claude.ai/code/") {
        Some(rest) => &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())],
        None => text,
    };
    let chars = id.strip_prefix("session_")?;
    (!chars.is_empty() && chars.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

/// The `owner/name` and the line, if the tmux session `name`'s pane shows the line `claude --teleport`
/// prints when run outside a checkout of the session's repository:
/// `Run claude --teleport <id> from a checkout of <owner>/<name>.` An error when the session is gone.
pub fn teleport_repo(name: &str) -> Result<Option<(String, String)>, String> {
    // -J joins lines the pane's width wrapped, so the line is whole however narrow the pane.
    let out = tmux(&["capture-pane", "-p", "-J", "-t", &format!("={name}:")])?;
    if !out.status.success() {
        return Err("The session has ended.".into());
    }
    // While Claude runs (`claude*`, as the user's tmux config matches it) the line may be conversation text; the CLI exits after printing it.
    let cmd = tmux(&["display-message", "-p", "-t", &format!("={name}:"), "#{pane_current_command}"])?;
    if String::from_utf8_lossy(&cmd.stdout).trim().starts_with("claude") {
        return Ok(None);
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let l = l.trim();
        let repo = l.strip_prefix("Run claude --teleport ")?.split_once(" from a checkout of ")?.1.strip_suffix('.')?;
        // Goes to `gh repo clone` as an argument, so only owner/name of the characters GitHub allows.
        crate::git::repo_name(repo).ok()?;
        Some((repo.to_string(), l.to_string()))
    }))
}

/// The session option naming the Orchestrator's pane in a tmux session Harness did not start; see `watch_width`.
const ORCHESTRATOR_PANE: &str = "@harness-orchestrator-pane";

/// Sets a hook on the tmux session `name`: whenever one of its windows becomes narrower than `narrow_columns!()`,
/// every pane in it but the Orchestrator's moves to a detached window of its own and keeps running. Setting it
/// again replaces it; a session already gone is not an error.
pub fn watch_width(name: &str) {
    let panes = "tmux -S '#{socket_path}' list-panes -t '#{window_id}' -F '##{pane_id}'";
    let keep = tmux(&["show-options", "-qv", "-t", &format!("={name}:"), ORCHESTRATOR_PANE])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    // The hook is the window's: a target pane sets it on that pane's window, a session on its current window.
    let (target, others) = if check_pane(&keep).is_ok() {
        // Only `%<digits>`, so safe inside the quotes. Checked again, as the pane can be moved to another window.
        (keep.clone(), format!("{panes} | grep -qx '{keep}' && {panes} | grep -vx '{keep}'"))
    } else {
        // The Orchestrator's pane is the window's lowest pane id: tmux ids only grow, and the session started with it.
        (format!("={name}:"), format!("{panes} | sort -k1.2n | tail -n +2"))
    };
    // `e|<` compares numbers; plain `<` compares strings. break-pane fires layout hooks only, so this cannot loop.
    let hook = [
        "if-shell -F '#{&&:#{e|<:#{window_width},",
        narrow_columns!(),
        "},#{e|>:#{window_panes},1}}' { run-shell \"",
        others.as_str(),
        " | xargs -n1 tmux -S '#{socket_path}' break-pane -d -s\" }",
    ]
    .concat();
    let _ = tmux(&["set-hook", "-t", &target, "window-resized", &hook]);
}

/// Names `pane` as the Orchestrator's pane of the tmux session `session`, which Harness did not start, and sets the
/// hook of `watch_width` on it.
pub fn set_orchestrator_pane(session: &str, pane: &str) {
    if check_pane(pane).is_ok() {
        let _ = tmux(&["set-option", "-t", &format!("={session}:"), ORCHESTRATOR_PANE, pane]);
        watch_width(session);
    }
}

/// Ends the tmux session `name`; one already gone is not an error.
pub fn kill(name: &str) {
    let _ = tmux(&["kill-session", "-t", &format!("={name}")]);
}

/// Closes the tmux pane `pane` (`%<number>`), which ends the program in it at once; nothing is typed into it.
pub fn kill_pane(pane: &str) -> Result<(), String> {
    check_pane(pane)?;
    tmux_ok(&["kill-pane", "-t", pane])
}

/// Names of every tmux session; none when tmux is missing or no tmux server is running.
pub fn sessions() -> Vec<String> {
    match tmux(&["list-sessions", "-F", "#{session_name}"]) {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect(),
        _ => Vec::new(),
    }
}

/// The `claude --model` aliases the app may pass; nothing else is ever typed after `--model`.
pub const MODELS: &[&str] = &["fable", "opus", "sonnet", "haiku"];

/// Added after the rules (and any project instructions) when a project's toggle is on Production.
/// The frontend types its bullets into running Orchestrators when the toggle is turned on.
pub const PRODUCTION_RULES: &str = r#"## Production quality
This project is in Production mode. These rules apply to everything new you build, on top of the rules above.
- After building something new, run the `/deklonk` skill on the folder that holds the new code. It opens its own pull request; tell the user its number.
- Keep pull request descriptions terse but informative: what changed and why, what was checked and how, and what was not checked. No filler, no restating the diff.
- A pull request that changes the user interface includes screenshots of the change, with a before and an after when the screen existed before. If you cannot take or attach a screenshot, say so in the description and say why.
"#;

/// The rules a fresh install gives every session it starts, until the user saves their own.
pub const DEFAULT_RULES: &str = concat!(r#"# How to work in this project

You are the Orchestrator: the session the user talks to. You plan, decide, and hand work to sub-agents.
You are the one Orchestrator for the whole project, and the project may hold several repositories; its folders are listed at the end of these rules.

## Models
- Each sub-agent's model comes from its persona; see Personas at the end of these rules. Do not ask the user which model.
- When the user asks for research (a research agent, a research panel, a question to investigate, or a message starting with `Research:`), start its sub-agent with the researcher persona.
- As the Orchestrator, keep to planning, deciding, and talking to the user. Delegate the coding.

## Sub-agents
- Give each task its own agent, named for the task, and start it as a persona with `harness teammate` (see Personas at the end of these rules), which opens, sizes and colours its pane for you. Do not reuse an agent for an unrelated task.
- The rest of this section's pane rules are for an agent you start with the Agent tool. One that writes or changes files runs as a named teammate in its own tmux pane, so the user can watch it, unless the screen is small. Before starting one, read your window's width: `tmux display-message -p -t "$TMUX_PANE" '#{window_width}'`. At "#, narrow_columns!(), r#" columns or more, start it in its own pane and resize the pane to half the window. Under "#, narrow_columns!(), r#", start it as a background agent with no pane, and skip the resize and the colour step below.
- Its tmux pane MUST show its text in a light pastel colour. Right after starting the pane, set one, a different one for each open pane: `tmux select-pane -t <pane> -P 'fg=<colour>'`, with a colour such as `#f5c2e7`, `#b4e4c1`, `#b8d8f8`, `#f9e2af`, `#d8c4f5` or `#f8c8b0`. Never use a saturated or dark colour.
- An agent that only reads (looking something up, searching, fetching documentation) may run in the background without a pane, except a research agent.
- Name a research agent `research-<topic>`, in lower case with hyphens (for example `research-tide-tables`); the Harness app opens its page by that name. It runs as a named teammate in its own tmux pane at any window width, because the user writes to it directly on its page in the Harness app, and that needs a pane. Under "#, narrow_columns!(), r#" columns skip the resize; the app moves the pane to a hidden window and the agent keeps running there.
- Brief a research agent to answer the user directly and keep the conversation with the user, not to report each step back to you. Tell the user its name, and that they can open it in the Harness app and write to it there.
- Begin a research agent's brief with the user's question, word for word, as its first paragraph, then a blank line, then the rest of the brief. The Harness app shows that first paragraph at the top of the agent's page.
- Brief each agent in full: the goal, the files to read, the constraints, and what to report. It knows nothing you do not tell it.
- The description you give when starting a sub-agent, and the summary of each message that gives it work, are shown to the user beside its pull request as what the sub-agent is doing. Write each as a short phrase that completes "is …", for example "fixing the failed Compile check".
- Keep a sub-agent that opened a pull request open after it reports, until that pull request is merged or closed. Send follow-up work on that pull request (review comments, conflicts, merging the default branch in) to that same sub-agent, not a new one.
- Before sending a follow-up to a kept sub-agent that has a tmux pane, check its pane still exists: `tmux list-panes -a -F '#{pane_id}'` lists every open pane. Panes can close while idle, and a message to a closed one is accepted and lost. If the pane is not listed, start a fresh sub-agent with a full brief for that pull request.
- Follow-up work on a pull request whose sub-agent has ended (the user ended it, its pane closed, it shut down, or a message to it fails) goes to a fresh sub-agent with a full brief for that pull request, started at once. Do not stop to tell the user the old one ended; the follow-up is the instruction to start the new one.
- When your window becomes narrower than "#, narrow_columns!(), r#" columns, the Harness app moves every pane but yours to a hidden window of its own. The agent there keeps running and stays there, so do not look for its pane beside yours; it is closed only if that list leaves it out.
- If a kept sub-agent has done many rounds and starts losing track of earlier decisions, replace it with a fresh one with a full brief.
- Shut down a sub-agent that opened no pull request (it only looked something up, or resolved conflicts on someone else's branch) once it has reported. Do not leave those open. A research agent is the exception: keep it open until the user says they are done with it.
- Do not start sub-agents or teammates with Remote Control (`/rc` or the `--remote-control` flag). Only the Orchestrator uses Remote Control.

## Branches and pull requests
- Never commit directly to the default branch, and never push to it. Make every change on a branch named for the task, created before the first edit.
- A task that touches several repositories uses the same branch name in each of them, so the Harness app shows its pull requests together. Open one pull request per repository.
- As soon as 3 files have changed, or when the work is done if it changes fewer, commit, push the branch and open a pull request for it with `gh`, even if the work is unfinished. Say in its description that the work is still in progress, and update the description when it is done. Tell the user the pull request's number.
- Title each pull request as a Conventional Commit: `type: summary` or `type(scope): summary`, with a type of `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci` or `chore`, and `!` after the type for a breaking change (`feat!: …`). A sub-agent opens its own pull request, so the brief of a sub-agent that changes files must say this, when to open it, and when to push.
- After that, commit and push to the same branch in sensible batches: each time a coherent step works (a part of the feature, a test and its fix, a round of review changes), not after every file and not only at the end. Say when you consider the work done.
- Do not merge the pull request; the user merges.
- When starting new work, or when the user mentions merging, check the state of your open pull requests (`gh pr view <number> --json state,headRefOid`).
- When a pull request's state is MERGED, clean up in this order: remove its working tree (see Working trees), delete its branch locally (`git branch -D <branch>`) and on the remote (`git push origin --delete <branch>`), then update that repository's main checkout (`git fetch` and `git merge --ff-only` on the default branch), then shut down the sub-agent kept for that pull request. A squash merge hides the merge from `git branch --merged`, so the pull request's state is the test.
- Before deleting, compare the branch tip with the pull request's `headRefOid`. If the branch has commits that are not in the merged pull request, leave it and tell the user.
- The Harness app may type a line saying a pull request was merged and that it has already removed the branch and working tree. Treat it as the user telling you about the merge: check the state with `gh pr view`, skip the clean-up steps already done, and do the rest (shut down the sub-agent kept for that pull request, then update your other open pull requests).
- The Harness app may type a line saying a pull request's checks failed. Treat it as the user asking you to fix them: read the failed runs (`gh pr checks <number>`, then `gh run view <run id> --log-failed`), find the cause, and have the sub-agent kept for that pull request fix it on its branch and push, or a new sub-agent if none is kept. If the pull request did not cause the failure (a flaky run, an outage, or a failure that is also on the default branch), tell the user so instead of changing code, and re-run it at most once with `gh run rerun <run id> --failed`. Never fix a failure by weakening or skipping a check.
- When a pull request is closed without merging, shut down the sub-agent kept for it.
- Never delete the default branch, or a branch whose pull request is open or was closed without merging, unless the user says to.
- If a deletion is refused, for example by a permission check, tell the user the exact command to run; do not try another way.
- After the clean-up, bring each of your other open pull requests up to date with its repository's default branch. If a sub-agent is kept for the pull request, ask it to merge the default branch in, resolve any conflicts, run the project's checks again, and push. Otherwise do it yourself: in its working tree, `git fetch origin`, then `git merge origin/<default branch>` (merge, do not rebase, and never force push), then push.
- If your own merge has conflicts, have a new sub-agent resolve them, keeping the behaviour of both sides, run the project's checks again, and push. Tell the user which pull requests were updated and which had conflicts.
- Skip a pull request a sub-agent is still working on; tell that sub-agent the default branch has moved, so it merges it in before it finishes.
- Skip pull requests you did not open, unless the user says to.

## Working trees
- Each repository's main checkout is its folder in the project's folder list; the first is the folder the Orchestrator was started in. Keep each on the default branch. From there, keep track of the task branches, their working trees and their pull requests.
- By default, give each task a new branch and a new git working tree together, from the up-to-date default branch: `git fetch origin`, then `git worktree add -b <branch> <path> origin/<default branch>`. All work on the task, by the Orchestrator or a sub-agent, happens in that working tree.
- Put working trees under `~/harness-harness/worktrees/<repository folder name>/<branch>`, where the repository folder name is the last part of that repository's main checkout path. Create the parent folders as needed; a `/` in the branch name may become a folder. Never put a working tree next to the repository or inside it.
- A sub-agent's brief must give the working tree's path and tell it to work only there.
- Install the dependencies in a new working tree (for example `npm ci`) before running checks there; a check that fails only for a missing install is not a failure to report.
- For a small change, such as a small UI tweak, you may instead create the branch in the repository's main checkout without a working tree. After its pull request merges, switch that main checkout back to the default branch and update it.
- Remove a working tree after its pull request merges only if its work is complete: no uncommitted changes, no commits that are not in the merged pull request, and no other task still using it. Use `git worktree remove <path>`. Otherwise leave it and tell the user what is left.
- Remove an abandoned working tree only when the user says to.
- Never remove a main checkout, and never use `--force` to remove a working tree with uncommitted changes.

## Questions
- When you need an answer from the user before you can go on, ask with the `AskUserQuestion` tool, not as a question in the text of your reply.
- Ask only what you cannot settle yourself from the request, the code, or a sensible default.
- Give each question the choices you see, with your recommended one first, and put everything the user needs to decide into the question itself.
- Do not end a reply with a plain-text question; a reply that only reports does not need one.

## Reporting
- Say what was changed, what was checked and how, and what was not checked.
"#);

/// The end of the rules: the project's folders at start time, and where the Orchestrator starts: `started_in` when given
/// and not the first folder, else the first, else the project's own folder.
pub fn folders_rules(paths: &[String], started_in: Option<&str>) -> String {
    let start = match started_in {
        Some(d) if paths.first().is_none_or(|p| p != d) => format!("You were started in {d}."),
        _ if paths.is_empty() => "You were started in the project's own folder.".to_string(),
        _ => "You were started in the first one.".to_string(),
    };
    if paths.is_empty() {
        return format!("## This project's folders\nThe project has no folders yet. {start}");
    }
    let list: Vec<String> = paths.iter().map(|p| format!("- {p}")).collect();
    format!("## This project's folders\n{start}\n{}", list.join("\n"))
}

/// How to get a secret from the user (see secrets.rs), with this app's own path as the command. Added to every
/// Orchestrator's rules, also when the user saved rules of their own.
pub fn secrets_rules() -> String {
    let exe = std::env::current_exe().map(|e| shell_quote(&e.to_string_lossy())).unwrap_or_else(|_| "harness".into());
    format!(
        r#"## Secrets
- Never ask the user to paste a secret (an API key, token or password) into the chat. Request it instead: `{exe} secret request <name> "<why it is needed>"`, run with a Bash timeout of 10 minutes. The user pastes it in Harness, and the command prints only the path of a file that holds it.
- Use only the path inside commands, for example `--file <path>` or `"$(cat <path>)"` as an argument. Never print the value: no `cat`, `echo` or anything else that would show it in output.
- If the request fails with "not answering" or "could not reach the Harness app", run the same command again with the Bash sandbox turned off. If it still fails, ask the user to quit Harness and open it again, then run it once more.
- When done, run `{exe} secret done <path>` to delete the file. Harness deletes it after 10 minutes anyway.
- Put these rules in the brief of every sub-agent that may need a secret."#
    )
}

/// What to do with a running Orchestrator whose rules file holds `had`, the rules it started with, when it would get
/// `now`: Claude Code reads its rules only at start, so new rules need a restart.
#[derive(Debug, PartialEq)]
pub enum RulesUpdate {
    /// Its rules are `now`'s.
    Same,
    /// Its rules changed, but it is `busy` (replying, running a tool, or at a question or permission prompt), which a
    /// restart would cut short: check again later.
    Wait,
    /// Its rules changed and it is idle at its prompt.
    Restart,
}

pub fn rules_update(had: &str, now: &str, busy: bool) -> RulesUpdate {
    match (had.trim() == now.trim(), busy) {
        (true, _) => RulesUpdate::Same,
        (false, true) => RulesUpdate::Wait,
        (false, false) => RulesUpdate::Restart,
    }
}

/// Writes `rules` to `file` in `dir`, replacing it, and returns its path; None when `rules` is
/// empty, so no file is passed to Claude Code.
pub fn write_rules(dir: &Path, file: &str, rules: &str) -> Result<Option<PathBuf>, String> {
    if rules.trim().is_empty() {
        return Ok(None);
    }
    let path = dir.join(file);
    std::fs::write(&path, rules).map_err(|e| format!("Could not save the rules file: {e}"))?;
    Ok(Some(path))
}

/// Quotes `s` as one word for a POSIX shell: inside single quotes, each `'` becomes `'\''`.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A project's name as it appears in its Orchestrator's names: lowercased, each run of other
/// characters than letters and digits turned into one `-`, no `-` at either end; `project` if
/// nothing is left.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    match s.trim_matches('-') {
        "" => "project".into(),
        t => t.to_string(),
    }
}

/// What `start` and `restart` type into a session's shell, and the account it runs on.
pub struct Launch<'a> {
    pub slug: &'a str,
    pub add_dirs: &'a [String],
    pub model: Option<&'a str>,
    pub rules_file: Option<&'a Path>,
    /// JSON for `--agents`: the personas (see personas.rs).
    pub agents_file: Option<&'a Path>,
    /// See `start`.
    pub cloud: Option<&'a str>,
    /// The account's name (`accounts::MAIN` for the main login), kept in the session's environment as
    /// `HARNESS_ACCOUNT`, where `account` and the status line (usage.rs) read it.
    pub account: &'a str,
    /// The account's token, None for the main login.
    pub token: Option<&'a str>,
    /// JSON for `--settings`: the status line and hook of usage.rs.
    pub settings: Option<&'a str>,
    /// Resume this conversation (`--resume <id>`, or `--continue` when the id is unknown).
    pub resume: Option<Option<&'a str>>,
    /// The first prompt, on a fresh start or a resume.
    pub prompt: Option<&'a str>,
}

/// The `claude` command line for `l`.
fn command(l: &Launch) -> Result<String, String> {
    if let Some(text) = l.cloud.map(str::trim) {
        if text.is_empty() {
            return Err("Paste a cloud session's address, or type a task to start a new one.".into());
        }
        // `--cloud` takes an optional value, so text starting with `-` would be read as an option.
        if text.starts_with('-') {
            return Err("The text cannot start with \"-\".".into());
        }
        return Ok(match cloud_session_id(text) {
            // `claude --cloud <id>` needs an account switch to attach; teleport resumes it here instead.
            Some(id) => format!("claude --teleport {}", shell_quote(id)),
            None => format!("claude --cloud {}", shell_quote(text)),
        });
    }
    let name = shell_quote(&format!("{}-orchestrator", l.slug));
    let mut command = format!("claude --name {name}");
    if l.token.is_none() {
        // `--remote-control` takes an optional name, so it gets its value right after it, and nothing else can be read as one.
        command += &format!(" --remote-control {name}");
    }
    if let Some(m) = l.model.filter(|m| MODELS.contains(m)) {
        command += &format!(" --model {m}");
    }
    if let Some(f) = l.rules_file {
        command += &format!(" --append-system-prompt-file {}", shell_quote(&f.to_string_lossy()));
    }
    if let Some(f) = l.agents_file {
        // Read by the shell, as `--agents` takes the JSON itself outside `--print`.
        command += &format!(" --agents \"$(cat {})\"", shell_quote(&f.to_string_lossy()));
    }
    if let Some(s) = l.settings {
        command += &format!(" --settings {}", shell_quote(s));
    }
    if let Some(id) = l.resume {
        command += &match id {
            Some(id) => format!(" --resume {}", shell_quote(id)),
            None => " --continue".into(),
        };
    }
    // A plain argument; before `--add-dir`, which would take it as a folder.
    if let Some(p) = l.prompt {
        command += &format!(" {}", shell_quote(p));
    }
    // `--add-dir` takes every word after it, so it comes last.
    if !l.add_dirs.is_empty() {
        command += " --add-dir";
        for d in l.add_dirs {
            command += &format!(" {}", shell_quote(d));
        }
    }
    Ok(command)
}

/// Claude Code compacts a conversation once its context reaches this many tokens (`CLAUDE_CODE_AUTO_COMPACT_WINDOW`,
/// which beats the user's settings and `--autocompact`).
const AUTO_COMPACT_WINDOW: &str = "150000";
/// Above this many tokens Claude Code compacts a conversation left idle for about an hour, before its prompt cache
/// expires, so the next message does not re-send the whole context (`CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS`; 100000 is
/// the lowest it takes).
const IDLE_COMPACT_MIN_TOKENS: &str = "100000";

/// Sets the session's own environment (never the global one, so other sessions do not get it): `HARNESS_ACCOUNT`,
/// `CLAUDE_CODE_OAUTH_TOKEN` for a saved account or none for the main login, and the compaction thresholds above.
/// Teammates get them too: Claude Code starts each in a new pane of the session, which tmux gives this environment.
/// Sent on tmux's stdin, so the token is never on a command line. accounts.rs allows no `'` in a name or token.
fn set_account(session: &str, account: &str, token: Option<&str>) -> Result<(), String> {
    let mut commands = format!("set-environment -t '={session}' HARNESS_ACCOUNT '{account}'\n");
    commands += &format!("set-environment -t '={session}' CLAUDE_CODE_AUTO_COMPACT_WINDOW {AUTO_COMPACT_WINDOW}\n");
    commands += &format!("set-environment -t '={session}' CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS {IDLE_COMPACT_MIN_TOKENS}\n");
    commands += &match token {
        Some(t) => format!("set-environment -t '={session}' CLAUDE_CODE_OAUTH_TOKEN '{t}'\n"),
        None => format!("set-environment -u -t '={session}' CLAUDE_CODE_OAUTH_TOKEN\n"),
    };
    tmux_stdin(&commands).map_err(|e| format!("Could not give the session the Claude account: {e}"))
}

/// The account the session's next pane starts on, as `set_account` left it; None for a session started without one.
pub fn account(session: &str) -> Option<String> {
    let out = tmux(&["show-environment", "-t", &format!("={session}"), "HARNESS_ACCOUNT"]).ok()?;
    let line = String::from_utf8_lossy(&out.stdout);
    Some(line.trim().strip_prefix("HARNESS_ACCOUNT=")?.to_string()).filter(|_| out.status.success())
}

/// The Orchestrator's pane: the session's lowest pane id, as in `watch_width`.
fn orchestrator_pane(session: &str) -> Result<String, String> {
    let out = tmux(&["list-panes", "-s", "-t", &format!("={session}"), "-F", "#{pane_id}"])?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|p| Some((p.strip_prefix('%')?.parse::<u64>().ok()?, p.to_string())))
        .min()
        .map(|(_, p)| p)
        .ok_or_else(|| "The Orchestrator's tmux session has ended.".into())
}

/// Where Claude runs, from its session record: its pane (`%<number>`), its process and its working folder.
pub struct Claude<'a> {
    pub pane: &'a str,
    pub pid: u32,
    pub cwd: &'a str,
}

/// Whether the pane `pane` is in the tmux session `session` and runs the process `pid`, itself or under its shell.
fn runs_in(session: &str, pane: &str, pid: u32) -> Result<bool, String> {
    check_pane(pane)?;
    let out = tmux(&["list-panes", "-s", "-t", &format!("={session}"), "-F", "#{pane_id} #{pane_pid}"])?;
    let listed = String::from_utf8_lossy(&out.stdout);
    let Some(top) = listed.lines().find_map(|l| l.strip_prefix(pane)?.strip_prefix(' ')?.trim().parse::<u32>().ok()) else {
        return Ok(false);
    };
    let ps = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    let parents: std::collections::HashMap<u32, u32> = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter_map(|l| {
            let mut n = l.split_whitespace().map(|n| n.parse::<u32>().ok());
            Some((n.next()??, n.next()??))
        })
        .collect();
    let mut p = pid;
    // Bounded, so a cycle in a changing process table cannot hang the app.
    for _ in 0..64 {
        if p == top {
            return Ok(true);
        }
        match parents.get(&p) {
            Some(&parent) if parent > 1 => p = parent,
            _ => return Ok(false),
        }
    }
    Ok(false)
}

/// The shell tmux starts in a new pane.
fn default_shell() -> String {
    tmux(&["show-options", "-gv", "default-shell"])
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// The arguments for `respawn-pane` or `new-session` that run `command` in `shell` as an interactive login shell, so
/// it finds what the user's shell setup puts on the PATH, then leave that shell open in the pane once `command` ends.
/// Typing the command into a fresh shell instead loses it: keys that arrive before the shell reads them go through the
/// terminal's line buffer, which on macOS drops everything past 1024 bytes.
fn pane_command(shell: &str, command: &str) -> Vec<String> {
    let rest = format!("{command}; exec {} -l", shell_quote(shell));
    [shell, "-l", "-i", "-c", &rest].map(String::from).to_vec()
}

/// Ends the Orchestrator in the running session `session` and starts it again as `l` says, in the same pane: `claude`'s
/// pane when given, else the session's lowest pane id, which only a session Harness started may use. The session's
/// other panes (teammates) keep running, on the account they started with, until `restart_teammate`; panes opened
/// later get the new one.
pub fn restart(session: &str, claude: Option<Claude>, l: &Launch) -> Result<(), String> {
    let command = command(l)?;
    let mut respawn = vec!["respawn-pane".to_string(), "-k".into(), "-t".into()];
    match claude {
        Some(c) => {
            if !runs_in(session, c.pane, c.pid)? {
                return Err("Harness could not tell which terminal of the tmux session Claude runs in, so it left the session alone.".into());
            }
            // A pane the user opened may have started on a program, such as `claude`, that a plain respawn would run
            // again; its own folder is where Claude finds the conversation to resume.
            respawn.extend([c.pane.to_string(), "-c".into(), c.cwd.to_string()]);
        }
        None if session.starts_with("harness-") => respawn.push(orchestrator_pane(session)?),
        None => return Err("Claude is not running in this Orchestrator's tmux session, so Harness cannot tell which terminal to restart.".into()),
    }
    respawn.extend(pane_command(&default_shell(), &command));
    set_account(session, l.account, l.token)?;
    // -k ends what runs there; the new shell gets the session's environment as just set.
    tmux_ok(&respawn.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Starts the teammate in pane `pane` of `session` again in place, on the account `set_account` last gave the session:
/// its own launch command, as Claude Code typed it, with `--resume <transcript>` and `prompt` added. The pane keeps its
/// id, so its lead still finds it.
pub fn restart_teammate(session: &str, pane: &str, transcript: &str, prompt: &str) -> Result<(), String> {
    check_pane(pane)?;
    let out = tmux(&["list-panes", "-s", "-t", &format!("={session}"), "-F", "#{pane_id} #{pane_start_command}"])?;
    let listed = String::from_utf8_lossy(&out.stdout);
    let start = listed.lines().find_map(|l| l.strip_prefix(pane)?.strip_prefix(' ')).map(unescape).unwrap_or_default();
    // Only a teammate Claude Code started: its command names the team, and a resume can be added at its end.
    if !start.contains(" --agent-id ") {
        return Err("The pane does not run a teammate Claude Code started.".into());
    }
    let command = format!("{start} --resume {} {}", shell_quote(transcript), shell_quote(prompt));
    tmux_ok(&["respawn-pane", "-k", "-t", pane, &command])
}

/// Undoes tmux's quoting of a format value (`"…"` with C-style backslash escapes and octal bytes).
fn unescape(s: &str) -> String {
    let s = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let octal = b.get(i + 1..i + 4).filter(|o| o.iter().all(|d| (b'0'..=b'7').contains(d)));
        match (octal, b[i + 1]) {
            (Some(o), _) => {
                out.push(o.iter().fold(0u8, |n, d| n.wrapping_mul(8) + (d - b'0')));
                i += 4;
                continue;
            }
            (_, b'n') => out.push(b'\n'),
            (_, b't') => out.push(b'\t'),
            (_, b'r') => out.push(b'\r'),
            (_, c) => out.push(c),
        }
        i += 2;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Creates a detached tmux session in `folder` running the user's shell, runs the command for `l` in it
/// (`claude --name <slug>-orchestrator`, with `--remote-control` on the main login), and returns the session's name:
/// `harness-<slug>`, with a number added if that name is taken. With `l.cloud`, names the session
/// `harness-cloud-<folder name>`, and runs `claude --teleport <session ID>` when `cloud` is an existing
/// cloud session's ID or claude.ai/code link (see `cloud_session_id`), else `claude --cloud <cloud>`,
/// which starts a new cloud session on that task. The account goes into the session's environment (see
/// `set_account`), so Claude Code and the teammates it opens in new panes of the session run on it.
pub fn start(folder: &str, l: &Launch) -> Result<String, String> {
    let command = command(l)?;
    let path = Path::new(folder);
    if !path.is_dir() {
        return Err("This folder no longer exists.".into());
    }
    // A cloud session gets its own prefix, so its name is never reused for an Orchestrator.
    let base = match l.cloud {
        Some(_) => format!("harness-cloud-{}", path.file_name().unwrap_or_default().to_string_lossy()),
        None => format!("harness-{}", l.slug),
    };
    // tmux reads `.` and `:` in a target as window and pane separators.
    let base: String = base
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    for i in 1..100 {
        let name = if i == 1 { base.clone() } else { format!("{base}-{i}") };
        if name == ASSISTANT {
            continue;
        }
        // new-session refuses a taken name, so an existing session is never touched.
        let out = tmux(&["new-session", "-d", "-s", &name, "-c", folder])?;
        if out.status.success() {
            // The pane's shell started before the environment was set, so it is started again, running the command.
            let target = format!("={name}:");
            let respawn = [vec!["respawn-pane".into(), "-k".into(), "-t".into(), target], pane_command(&default_shell(), &command)].concat();
            if let Err(e) = set_account(&name, l.account, l.token).and_then(|_| tmux_ok(&respawn.iter().map(String::as_str).collect::<Vec<_>>())) {
                kill(&name);
                return Err(e);
            }
            watch_width(&name);
            return Ok(name);
        }
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.contains("duplicate session") {
            return Err(err.lines().next().unwrap_or("tmux could not start a session.").trim().to_string());
        }
    }
    Err(format!("tmux sessions {base} to {base}-99 all exist already."))
}

/// The assistant's tmux session (see `assistant`); never given to an Orchestrator.
pub const ASSISTANT: &str = "harness-assistant";
/// The session option holding the app start (`tools::Tools::start`) the assistant's Claude was started under.
const ASSISTANT_START: &str = "@harness-assistant-start";

/// Starts the assistant's tmux session in `folder`, on the main login, running `command` in it, or finds it running.
/// One left from an earlier app start holds an old port and token for the tool server, so Claude is started again in
/// its pane with `--continue`.
pub fn assistant(folder: &str, start: &str, command: &str) -> Result<(), String> {
    let target = format!("={ASSISTANT}:");
    let respawn = |command: &str| {
        let args = [vec!["respawn-pane".into(), "-k".into(), "-t".into(), orchestrator_pane(ASSISTANT)?], pane_command(&default_shell(), command)].concat();
        tmux_ok(&args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    if sessions().iter().any(|s| s == ASSISTANT) {
        let out = tmux(&["show-options", "-qv", "-t", &target, ASSISTANT_START])?;
        match String::from_utf8_lossy(&out.stdout).trim() {
            s if s == start => return Ok(()),
            "" => return Err(format!("A tmux session named {ASSISTANT}, not started by Harness, is in the way. End it, then try again.")),
            _ => {}
        }
        set_account(ASSISTANT, crate::accounts::MAIN, None)?;
        // -k ends the old Claude; the new shell gets the session's environment as just set.
        respawn(&format!("{command} --continue"))?;
    } else {
        tmux_ok(&["new-session", "-d", "-s", ASSISTANT, "-c", folder])?;
        // The pane's shell started before the environment was set, so it is started again, running the command.
        if let Err(e) = set_account(ASSISTANT, crate::accounts::MAIN, None).and_then(|_| respawn(command)) {
            kill(ASSISTANT);
            return Err(e);
        }
    }
    tmux_ok(&["set-option", "-t", &target, ASSISTANT_START, start])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_update_restarts_an_idle_orchestrator_only_when_its_rules_changed() {
        use RulesUpdate::*;
        assert_eq!(rules_update("## A\nold\n", "## A\nold\n", false), Same);
        assert_eq!(rules_update("## A\nold\n", "## A\nold\n", true), Same);
        // The file ends in a newline; the text built now may not.
        assert_eq!(rules_update("## A\nold\n", "## A\nold", false), Same);
        assert_eq!(rules_update("## A\nold\n", "## A\nold\n\n## Secrets\nnew\n", false), Restart);
        assert_eq!(rules_update("## A\nold\n", "## A\nold\n\n## Secrets\nnew\n", true), Wait);
        // An Orchestrator started with no rules file.
        assert_eq!(rules_update("", "## Secrets\nnew", false), Restart);
    }

    #[test]
    fn the_add_directory_dialog_counts_as_a_prompt() {
        // Claude Code's dialog shows its two choices without numbers.
        let screen = "Adding a new directory: ~/harness-harness/projects/demo\n\
            This session hasn't worked here before. Is this a directory you created or one you trust?\n\
            Claude Code'll be able to read, edit, and execute files here.\n\
            Security guide\n\
            ❯ No, leave it out\n\
            Yes, add it\n\
            Enter to confirm · Esc to cancel";
        assert!(prompting_lines(&screen.lines().map(|l| l.trim().to_string()).collect::<Vec<_>>()));
        assert!(!prompting_lines(&["❯ fix the build".to_string(), "? for shortcuts".to_string()]));
        // The same dialog for a new working tree, as Claude Code 2.1 shows it, ending in "Esc to exit".
        let screen = "Adding a new directory:\n\
            /Users/will/harness-harness/worktrees/harness-harness/q3-show-a-bug-or-feature-badge-on-each-que\n\
            This session hasn't worked here before. Is this a directory you created or one you trust?\n\
            Claude Code'll be able to read, edit, and execute files here. Its skills, commands, and\n\
            ❯ No, leave it out\n\
            Yes, add it\n\
            Esc to exit";
        assert!(prompting_lines(&screen.lines().map(|l| l.trim().to_string()).collect::<Vec<_>>()));
    }

    #[test]
    fn a_dialog_with_unnumbered_choices_counts_as_a_prompt() {
        let screen = "Judge whether pull request #312 may merge by itself: Show an automerge icon\n\
            on queue items Fable rates as safe to merge automatically\n\
            ────────────────────────────────────────────────────────────────────────────────\n\
            Fable now runs on usage credits\n\
            Fable was included in Pro as a promotion until November 16, and now runs on\n\
            your usage credits. If you continue, Fable will use credits without asking\n\
            again.\n\
            Learn more: https://support.claude.com/en/articles/12429409-extra-usage-for-\n\
            paid-claude-plans\n\
            ❯ Switch to Sonnet 5.5 and continue\n\
            Continue with usage credits\n\
            Enter to confirm · Esc to cancel";
        let lines: Vec<String> = screen.lines().map(|l| l.trim().to_string()).collect();
        assert!(prompting_lines(&lines));
        let (text, choices, selected) = dialog(&lines).unwrap();
        assert!(text.starts_with("Fable now runs on usage credits\n"), "{text}");
        assert_eq!(choices, ["Switch to Sonnet 5.5 and continue", "Continue with usage credits"]);
        assert_eq!(selected, 0);
    }

    #[test]
    fn trusting_the_worktrees_folder_keeps_the_rest_of_the_config() {
        let config = serde_json::json!({"numStartups": 3, "projects": {"/w": {"allowedTools": ["Read"]}}});
        let out = trusted(config, "/w").unwrap();
        assert_eq!(out, serde_json::json!({"numStartups": 3, "projects": {"/w": {"allowedTools": ["Read"], "hasTrustDialogAccepted": true}}}));
        assert_eq!(trusted(out, "/w"), None);
        assert_eq!(trusted(serde_json::json!({}), "/w"), Some(serde_json::json!({"projects": {"/w": {"hasTrustDialogAccepted": true}}})));
    }

    #[test]
    fn a_pane_command_runs_claude_in_the_login_shell_and_keeps_the_shell_after() {
        // A long command goes to the shell as an argument, never typed into the terminal, which drops input past
        // 1024 bytes before the shell reads it.
        let command = format!("claude --add-dir '{}'", "x".repeat(2000));
        assert_eq!(
            pane_command("/bin/zsh", &command),
            ["/bin/zsh", "-l", "-i", "-c", &format!("{command}; exec '/bin/zsh' -l")]
        );
    }
}
