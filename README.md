# Harness

A desktop app for keeping a list of projects. This is phase 1: it creates, renames, archives and
unarchives projects and stores them in a local SQLite database. It also lists the Claude Code
sessions linked to each project and shows them in a terminal pane. It has no syncing yet.

It is built with [Tauri 2](https://v2.tauri.app/): the window's contents are a React + TypeScript
page (in `src/`), and the code that talks to the database is Rust (in `src-tauri/`).

## Prerequisites

Harness runs on macOS and Linux. It does not support Windows.

- **Rust** (stable) with `cargo`. Install from [rustup.rs](https://rustup.rs/). If `cargo` is not
  found after installing, add `~/.cargo/bin` to your `PATH`.
- **Tauri CLI 2**: `cargo install tauri-cli --version "^2" --locked` (this takes a few minutes).
- **Node.js** 20 or newer, with `npm`.
- **macOS**: Xcode Command Line Tools (`xcode-select --install`).
  Other platforms need the system packages listed in
  [Tauri's prerequisites](https://v2.tauri.app/start/prerequisites/).

## Run

From the repository root:

```sh
npm install
./start.sh
```

`start.sh` runs `cargo tauri dev` in the background and returns straight away, so the terminal
stays free. Output goes to `$TMPDIR/harness-dev.log`. Closing the app window stops the dev
server too.

`cargo tauri dev` starts the Vite dev server on port 1420, compiles the Rust code and opens the
app window. The first build takes several minutes; later ones are quick.

To build a release app bundle instead: `cargo tauri build` (output in
`src-tauri/target/release/bundle/`).

## Where the data lives

Projects are stored in a SQLite file named `harness.db` in the app's data directory, which Tauri
derives from the app identifier `dev.harness.desktop` (set in `src-tauri/tauri.conf.json`):

| Platform | Path |
| --- | --- |
| macOS | `~/Library/Application Support/dev.harness.desktop/harness.db` |
| Linux | `~/.local/share/dev.harness.desktop/harness.db` |

The directory and file are created on first launch. To start over with no projects, quit the app
and delete the file.

You can inspect it with the `sqlite3` command-line tool:

```sh
sqlite3 ~/Library/Application\ Support/dev.harness.desktop/harness.db \
  'SELECT name, archived, updated_at FROM projects ORDER BY updated_at DESC;'
```

### Project folders

Every project gets its own folder at `~/harness-harness/projects/<project id>`, where the project
id is the long random identifier the app gives each project when it is created (the same `id`
stored in `harness.db`). The app creates the folder when you create the project, and on each
launch it creates any that are missing. The folder name is the id, not the project's name, so
renaming a project does not move or rename its folder. Archiving a project leaves its folder in
place, and the app never deletes a project folder.

### Schema changes

The schema version is stored in SQLite's `PRAGMA user_version`. On every launch the app runs, in
order, each step in the `MIGRATIONS` list in `src-tauri/src/db.rs` that the file has not had yet.
To change the schema, append a new step to that list; do not edit steps that have already shipped.

## Folders

Each project row in the sidebar has a `…` button. Its menu opens to the right of the sidebar, level
with the row, so it does not cover the sidebar. Below a line under its actions are three on/off
switches, each remembered for that project: "Show recently closed agents", "Only Relevant PRs" and
a third that reads "Prototype", the switch, then "Production" (off is Prototype, on is Production).
Its "?" button shows an explanation under it: Prototype means very fast changes with no testing,
Production means fully production-grade code with pull requests that do not need human review. The
third switch does nothing yet; it only remembers whether it is on.
Choosing an action closes the menu; flipping a switch leaves it open. A click anywhere outside the
menu closes it and does nothing else.

A project can have folders. "Add folder…" in a project's `…` menu opens the system folder picker;
the folder is saved with the project (table `project_folders`) and Claude Code is started in it
straight away. Adding a folder the project already has does nothing.

"Add repository…" in the same menu asks for a GitHub repository and clones it into the project's
own folder, at `~/harness-harness/projects/<project id>/<repository name>`, then adds that folder
and starts Claude Code in it as "Add folder…" does. The Repository field suggests the repositories
`gh` can see: your own (`gh repo list --limit 200`) and those of each of your organisations
(`gh org list`, then `gh repo list <org> --limit 200`), fetched each time the dialog opens; at most
200 are suggested per owner. If they cannot be fetched (`gh` missing or signed out) the dialog says
why, and you can still type. You can type any `owner/name`, or a clone URL starting with
`https://`, `git@` or `ssh://`; anything else is refused before anything runs. The clone runs
`gh repo clone -- <repository> <folder>` and never waits for input: a repository that needs a
password or an unknown SSH host key fails with git's message instead. If the folder already holds a
git repository it is used as it is, without cloning; if it holds anything else, nothing is changed
and the dialog says so.

"Add Remote Control session…" in the same menu selects the project and lists the Claude Code
sessions with Remote Control running on this computer; tick one to link it to the project.

"Add Claude cloud session…" in the same menu asks for a task description, or the ID or
claude.ai/code link of an existing cloud session, and, when the project has more than one folder,
which folder to run it in. It starts a new tmux session named `harness-cloud-<folder name>` in that
folder that runs `claude --cloud '<text>'` (without Remote Control, the rules or the starting
model), and lists it under the project as `<folder name> (cloud)` with its terminal, next to the
folder's own session, for as long as that tmux session runs (table `project_cloud_sessions`). Text
that is empty or starts with `-` is refused. The app reads working state and sub-agents from local
Remote Control sessions only, so this line shows the terminal without a working mark, sub-agents or
panel.

Starting a folder creates a detached tmux session named `harness-<folder name>` (characters other
than letters, digits, `-` and `_` become `-`; `-2`, `-3`… is added if the name is taken) whose
working directory is the folder and which runs your normal shell, then types
`claude --name Orchestrator --remote-control Orchestrator` and Enter into it, so the session is
named "Orchestrator" in Claude Code and in Remote Control, with the rules and starting model from Settings
added (see [Settings](#settings)). When Claude Code exits, the pane is left at a shell
prompt. The app shows that tmux session's terminal at once, so you can answer Claude Code's "do you
trust this folder?" prompt there, before Claude Code has registered its session.

Each folder is one line under its project, named after the folder (the full path is in its
tooltip). While a Claude session runs on it, the line is named "Orchestrator" instead. The app remembers which tmux session it started for each folder, and checks every 5
seconds which tmux sessions exist (`tmux list-sessions`). The line shows a running Claude session
like a linked one, with its marks and panel, when:

- the folder's own tmux session is running and a Claude session runs inside it, or
- the folder's own tmux session is not running and a Claude session's folder is exactly this path.

A folder whose tmux session is not running has a "start" button that starts it again. A session
shown on a folder's line is not listed a second time under the same project. Folders cannot yet be
removed from a project, and the app never stops or renames a tmux session.

## Settings

Cmd+, (Ctrl+, on Linux), or the "Settings" button at the bottom of the sidebar, opens
the Settings dialog. The shortcut works wherever focus is, including inside a terminal. Save (or
Cmd/Ctrl+Enter) stores the settings; Cancel (or Escape) throws away unsaved edits.

- **Rules for agents**: standing instructions given to every Claude Code session the app starts,
  one text for all projects. A fresh install uses a default text (`DEFAULT_RULES` in
  `src-tauri/src/tmux.rs`); "Reset to default" puts it back in the box without saving.
- **Starting model**: "Claude Code's default", or one of `fable`, `opus`, `sonnet`, `haiku`.
  A fresh install starts with `fable`.

Both are stored in the `settings` table of `harness.db`. On every save and every start, the rules
are written to `rules.md` next to `harness.db` (for example
`~/Library/Application Support/dev.harness.desktop/rules.md`), and starting a folder types:

```sh
claude --name Orchestrator --remote-control Orchestrator --model opus --append-system-prompt-file '/Users/you/Library/Application Support/dev.harness.desktop/rules.md'
```

`--model` is left out for Claude Code's default, and `--append-system-prompt-file` when the rules
are empty. The rules are added to the end of Claude Code's system prompt, alongside any
`CLAUDE.md` files.

Limits:

- A session reads the rules once, when it starts. Changing them does not reach sessions that are
  already running; start a new session to use the new rules.
- Sessions you start yourself and link with "Add Remote Control session…" never get the
  rules or the starting model; only folders the app starts do.

## Project settings

"Project settings…" in a project's `…` menu opens that project's settings, which work like
Settings: Save (or Cmd/Ctrl+Enter) stores them, Cancel (or Escape) throws away unsaved edits.

- **Project-specific instructions**: text given to the Orchestrator (the Claude Code session the
  app starts in a folder, which talks to you and hands work to sub-agents) of every session started
  in this project's folders, after the rules from Settings, under the heading
  `## Instructions for this project`. Empty by default. Leading and trailing blank space is removed
  on save.
- **Move to CLAUDE.md**: sends the text in the box, unsaved edits included, to the project's
  Orchestrator, asking it to add the text to its repository's `CLAUDE.md` on a branch and open a
  pull request for you to merge. Once sent, the project's instructions are cleared and saved
  empty. When several of the project's folders have an Orchestrator, a list beside the button picks
  the folder. The button is off while the box is empty or no Orchestrator is running in tmux.

The instructions are stored in the `settings` table of `harness.db`. When a project has
instructions, starting one of its folders writes the rules and the instructions to
`rules-<project id>.md` next to `harness.db` and passes that file instead of `rules.md`, so
projects never overwrite each other's file. The instructions are passed even when the rules in
Settings are empty. Like the rules, they are read once when a session starts: sessions already
running keep the instructions they were started with.

## Session and sub-agent panes

Only the selected project lists its running sessions in the sidebar; selecting another project
slides its list open and the previous one shut. Clicking a project also shows its first session.
Click a session or sub-agent under a project in the sidebar to show it in the main area.

- **A session** shows as a live terminal attached to the tmux session Claude Code runs in
  (`tmux attach-session`), and you can type into it. The app opens one terminal for every linked
  running session as soon as it appears, so switching between them is instant. Closing the app or
  unlinking the session detaches that tmux client; the tmux session and Claude Code keep running.
  It shows the tmux window as tmux draws it, teammate panes included.
- **A sub-agent or teammate**, open or closed, shows its transcript read-only as a colour-coded log
  filling the main area, refreshed every second: the task it was given, messages sent to it, its
  own text, and each tool call with the file, command, pattern or recipient it was called with.
  Only the end of a long transcript is shown, after the task. The task, messages and the agent's
  text are drawn as Markdown, the same way as files (below). A sub-agent counts as closed once it
  finishes, is stopped, or has written nothing to its transcript for 15 minutes.

Selecting a session (or one of its sub-agents) slides open a panel under it; clicking the session
again while the main area shows it slides the panel shut and leaves the main area as it is. Clicking
it while the main area shows one of its pull requests, files or sub-agents shows the session again
and keeps the panel open. The panel lists, in order: its
sub-agents (**Sub-agents**), the open pull requests of the repository in the session's folder, the
Markdown files in the folder (**Important files**, below), then the repository's local branches (all
but the default branch and those that are the head of an open pull request) and its linked git working trees
(made with `git worktree add`; the original checkout is left out) (`gh pr list`, `git branch`, `git worktree list`). Working trees, branches and
pull requests refresh every 5 seconds while the panel is open. Pull requests also refresh each time
the panel opens, and the last list fetched for a folder shows at once until the new one arrives; each
heading in the panel (Sub-agents, Pull requests, Important files, Branches, Working trees) briefly lightens
letter by letter, left to right, each time a fetch of its contents starts; if the fetch is still
running 2 seconds after that, a spinner shows beside the heading until it finishes. At the right end of
each heading a small icon shows what kind of thing the group lists (a robot for sub-agents, a pull request
for pull requests, a page for files, a branch for branches, a folder for working trees); the rows
themselves carry no such icon. Clicking a
heading's name (or Enter or Space on it) hides that group's contents under every session, and the
app keeps this in its database, so it survives a restart; a hidden group's heading neither lightens nor spins, though its
contents keep refreshing. Pull requests
need the GitHub CLI (`gh`) signed in; without it the panel says why and shows the rest. Each pull
request has a mark for its CI checks: a spinner while any still run, a green check when all
passed, an amber warning when any failed (its tooltip names up to three), none without checks. The same
spinner, labelled "A sub-agent is working on this", also shows while a working sub-agent is busy in a linked
working tree that has the pull request's branch checked out: the app reads the end of the sub-agent's transcript
for the last path it named (its folder, its commands and its own text) inside a folder called `worktrees`, as
in `~/harness-harness/worktrees/<repository>/<branch>` or Claude Code's `.claude/worktrees/<name>`. When checks
are running too, the row still shows one spinner, labelled "Checks running"; while the sub-agent spinner shows,
it takes the place of the pass or fail mark. At the right of a pull request's row, a magnifying glass
("You are a reviewer") shows when a review is asked of you or you have submitted one, and a speech bubble
("You have commented") when you have commented on it, in the conversation or in a submitted review (as the
user `gh` is signed in as; GitHub is searched for these comments once a minute while the panel is open). The first five pull requests show; an "N more…" button below them lists the rest (at most 200), and "Show fewer" folds them back. Turning on "Only Relevant PRs" in a project's `…` menu lists only the pull requests you wrote, were asked to review, have reviewed or have commented on (as the user `gh` is signed in as; a review asked of a team you are on does not count), or whose branch is checked out in one of the repository's linked working trees, plus the one open in the main area. "N more…" then counts only those, and once they are all listed a "Show all" button below them adds the others. That does not change the menu option: leaving the session (choosing another session or project, or folding this one) folds the list back to the first five you are involved in.

Clicking a pull request shows its diff in the main area (`gh pr diff`), refreshed every 15 seconds:
its title, branch and totals, an "Open on GitHub" button, the description (as Markdown, without HTML
comments), a list of the changed files (click one to
jump to it), then each file's changes in one column, which can be collapsed. Long lines scroll
sideways. At most 500 lines of a file and 3,000 in all are drawn; the rest is counted as not shown.
Code is syntax-coloured by its file's extension (as are fenced code blocks in Markdown); unknown
extensions and lines over 2,000 characters stay plain.

The "Merge pull request" button asks first ("Squash and merge #N into main?", noting failing or
running checks), then runs `gh pr merge <number> --squash --match-head-commit <sha>` in the session's folder, where
`<sha>` is the commit whose changes are on screen: if commits were pushed since, GitHub refuses the
merge and the button says to review the updated changes first. After the merge it tidies up
without forcing anything: the local default branch is fast-forwarded from GitHub (the folder switches
to it only if it had the merged branch checked out with no uncommitted changes and no commits added
after the merge), the branch is
deleted on GitHub if no commits were pushed to it after the merge, a working tree that has it checked out is removed if it is clean, and the local
branch is deleted if its tip is the merged commit. Anything left undone is named after "This pull
request was merged." The same tidy-up runs when a pull request the app has been showing drops off
the open list because it was merged somewhere else (on GitHub's website, with `gh`, or by someone
else) while that session's panel is open; a line under Pull requests then says it was merged and names anything left undone. The button is disabled,
with the reason beside it, for a draft, a pull request with conflicts, or one GitHub reports
blocked by branch rules.

After either kind of merge the app tells the Orchestrator in that folder, if it runs in tmux, by
typing one line into its pane and pressing Enter: "Pull request #N (title, branch name) was merged.
The Harness app has already removed its branch and working tree and updated the default branch. Do
the rest of your clean-up after a merge now: shut down the sub-agent kept for that pull request,
then bring your other open pull requests up to date with the default branch." Several merges waiting
for the same Orchestrator go in one line that lists them. The line is held back while the session is
working or has a question open for you, so it cannot answer a question or a permission prompt; it is
sent on the first session check (every 5 seconds) that started after the merge and finds the session
idle, and after a send the next one waits until the session has been seen working or 30 seconds have
passed. Waiting notices are kept across a restart of the app for up to a day, and dropped if the
session ends. Any text you have half-typed in the Orchestrator's own terminal is sent along with
the notice.

When the base branch's rules require pull requests to be up to date with it and this one is not
(GitHub reports it as `BEHIND`), the button reads "Update and merge". Confirming runs
`gh pr update-branch <number>`, which merges the base branch into the pull request's branch on
GitHub, reads the new head commit with `gh pr view <number> --json headRefOid` (retrying for a few
seconds until GitHub shows it), then runs `gh pr merge <number> --squash --auto --match-head-commit <new head>`.
This all runs in the app's backend, so closing the view right after confirming does not stop it.
If nothing is pending, GitHub merges at once and the view shows the merge and its tidy-up note as
above. Otherwise GitHub's auto-merge merges it when its requirements are met, even if the app is
closed; until then the view shows "GitHub will merge this when its checks pass." (read from the
pull request's `autoMergeRequest`, so it shows again after leaving the view or restarting the app),
with a Cancel button that runs `gh pr merge <number> --disable-auto`. The local tidy-up for a
pull request GitHub merges later happens the next time the app shows that repository's pull
requests. If the update fails, its error shows under the buttons and nothing else runs; if the
update worked but auto-merge could not be switched on, the error says the branch was updated but
the merge was not scheduled.

Beside it, an "Update branch" button runs only `gh pr update-branch <number>`, without a
confirmation, shows "Updating the branch…" while it runs, then reloads the pull request; it never
merges or schedules a merge. Its error shows under the buttons.

When the repository does not allow auto-merge (GitHub answers "Auto merge is not allowed for this
repository"), the view waits instead: it reloads the pull request every 5 seconds, showing
"Updating the branch…" and then "Waiting for checks…", and once the checks have finished and GitHub
allows the merge, it merges as above, with the new head commit. It stops without merging, and the
view shows why, if the pull request gets conflicts, a check fails, it is closed or merged
elsewhere, or the checks finish and GitHub still refuses (for example because the update dismissed
an approval). Leaving the pull request view stops this wait; nothing is merged later. The tidy-up
treats a local branch whose tip is an ancestor of the merged commit (as it is after an update) the
same as one whose tip is the merged commit.

On a draft, a "Ready for review" button runs `gh pr ready <number>`, without a confirmation, shows
"Marking ready…" while it runs, then reloads the pull request, so the "Draft" note goes and the
Merge button is enabled if nothing else blocks it. GitHub's error, if any, shows under the buttons.

When GitHub says your review of the pull request is requested (`gh pr list --search review-requested:@me`,
which includes requests to a team you are on), an "LGTM" button approves it in one click with
`gh pr review <number> --approve --body LGTM`; if GitHub refuses (as it does for your own pull request), its message shows below.
On an open pull request you did not write and were not asked to review, the button reads "Add me as reviewer and LGTM":
it runs `gh pr edit <number> --add-reviewer <your login>` (the login from `gh api user`), then the same approval, and stops if adding you fails.

"Request changes" asks what should change and types it into the session's Orchestrator, prefixed with
`In pull request #<number> (<title>, branch <branch>): `, as the Markdown file view's button does.

Limits:

- A session not started inside tmux cannot be shown.
- Each open terminal is an extra tmux client. With tmux's default `window-size latest`, the
  window takes the size of whichever client was used last, so typing here can resize the window in
  your other terminal until you use that one again.
- `tmux`, `claude`, `git` and `gh` must be on the app's `PATH`. A bundled macOS app started from Finder may not see a
  Homebrew install.
- A folder's path is compared with a session's folder as text, so a path reached through a symlink
  (such as `/tmp` against `/private/tmp`) does not match.
- Session, teammate and transcript details come from Claude Code's own undocumented files under
  `~/.claude`, so a Claude Code update can break them.

## Important files

The panel under a selected session lists, under **Important files**, the Markdown files (`*.md`)
directly in the session's folder, sorted by name, then Claude Code's instruction files when they
exist: the folder's `.claude/CLAUDE.md` (shown as `.claude/CLAUDE.md`) and your own
`~/.claude/CLAUDE.md` (shown as `CLAUDE.md (global)`). Other files in subfolders and files whose
name starts with a dot are not listed. Hover over a file to see its full path. The list refreshes
every 5 seconds.

Click a file to show it in the main area, read-only, on a slightly lighter gray than the rest of the
window. It refreshes every 2 seconds, so edits the agent
makes appear as it makes them. Only the first 256 KB of a file is shown.

Files are drawn as GitHub-flavoured Markdown: headings, lists, task lists, tables, block quotes,
code and links. HTML in a file is shown as text, and an image is shown as its alt text, so nothing
is loaded from the network. Clicking an `http://` or `https://` link opens it in your default
browser; other links do nothing.

**Request changes** asks what should change and types `In <path of the file>: <what you wrote>` into
the session's Orchestrator, then presses Enter. The text goes to the Orchestrator's own tmux pane, not to the
pane that is active in its window, so teammates in other panes never receive it. The button is
turned off when the session is not running in tmux.


```
index.html, src/          React front end (App.tsx holds all UI, styles.css all styling)
src-tauri/src/main.rs     Tauri commands: thin wrappers that lock the connection and call db.rs
src-tauri/src/db.rs       All database code; does not depend on Tauri
src-tauri/src/workspace.rs Where project folders live and creating them; does not depend on Tauri
src-tauri/src/sessions.rs  Running Claude Code sessions, their sub-agents and transcripts; no Tauri
src-tauri/src/terminal.rs  Pseudo-terminals running `tmux attach-session`; does not depend on Tauri
src-tauri/src/tmux.rs      Starting Claude Code in a new tmux session, listing tmux sessions, typing into a pane; no Tauri
src-tauri/src/files.rs     Listing and reading a session's Markdown and CLAUDE.md files; no Tauri
src-tauri/src/git.rs       Working trees, branches and pull requests of a folder's repository; no Tauri
src-tauri/tauri.conf.json App name, identifier, window size, dev server URL
```

## Keyboard use

Every control can be reached with Tab.

- **New project**: press Enter on the button, type a name, Enter to create (Escape cancels).
  Clicking out of the field creates the project too, or cancels if the name is empty.
- **Project row**: Enter selects it and, like a click, shows its first session, moving focus into
  that session's terminal. The `…` button (or Shift+F10 or the context-menu key on the
  row) opens its menu; Up/Down move between Add folder…, Add repository…, Add Remote Control
  session…, Add Claude cloud session…, Project settings…, Archive, and the switches Show recently closed agents, Only Relevant PRs and
  Prototype/Production, and the "?" after it; Enter chooses an action, flips a switch or shows the explanation (the menu stays open for the last two), Escape or Tab closes.
- **Rename**: F2 on a project's name, or double-clicking it, starts a rename. Enter or clicking out
  of the field saves, Escape cancels. A name cannot be empty: Enter on an empty name shows an error
  and keeps the field open; clicking out with an empty or unchanged name keeps the old name.
- **Add repository…**: focus starts in the Repository field; Up/Down pick a suggestion, Enter adds,
  Escape cancels (except while cloning), and focus returns to the project's `…` button.
- **Sessions, folders, sub-agents and pull requests**: each line under a project is a button, and a folder with
  nothing running has a separate "start" button after it; Enter shows it in the main
  area and moves focus into a session's terminal. Inside the terminal, Tab goes to tmux, so click
  the sidebar (or use tmux's own keys) to leave it.
- **Settings**: Cmd+, (Ctrl+, elsewhere) from anywhere, or the "Settings" button at the bottom
  of the sidebar. Escape cancels, Cmd/Ctrl+Enter saves, and focus returns where it was.
- **Project settings…**: focus starts in the instructions field; Escape cancels, Cmd/Ctrl+Enter
  saves, and focus returns to the project's `…` button.
- **Archived**: Enter on the "Archived" heading expands or collapses the list; each archived
  project has an Unarchive button.
