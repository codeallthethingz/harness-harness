# Harness

A desktop app for keeping a list of projects. This is phase 1: it creates, renames, archives and
unarchives projects and stores them in a local SQLite database. It also lists the Claude Code
sessions linked to each project and shows them in a terminal pane. It has no syncing yet.

It is built with [Tauri 2](https://v2.tauri.app/): the window's contents are a React + TypeScript
page (in `src/`), and the code that talks to the database is Rust (in `src-tauri/`).

## Prerequisites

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
| Windows | `%APPDATA%\dev.harness.desktop\harness.db` |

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

## Session and sub-agent panes

Click a session or sub-agent under a project in the sidebar to show it in the main area.

- **A session** shows as a live terminal attached to the tmux session Claude Code runs in
  (`tmux attach-session`), and you can type into it. The app opens one terminal for every linked
  running session as soon as it appears, so switching between them is instant. Closing the app or
  unlinking the session detaches that tmux client; the tmux session and Claude Code keep running.
  It shows the tmux window as tmux draws it, teammate panes included.
- **A tmux teammate** shows its pane read-only, redrawn about twice a second (`tmux capture-pane`).
- **An in-process sub-agent**, or a teammate that has closed, shows the end of its transcript as a
  plain log: the assistant's text and the names of the tools it called, refreshed every second.

Selecting a session (or one of its sub-agents) slides open a panel under it listing its sub-agents,
then the git working trees, open pull requests and local branches of the repository in the
session's folder (`git worktree list`, `gh pr list`, `git branch`). Working trees and branches
refresh every 5 seconds while the panel is open, pull requests about once a minute. Pull requests
need the GitHub CLI (`gh`) signed in; without it the panel says why and shows the rest.

Limits:

- A session not started inside tmux cannot be shown.
- Each open terminal is an extra tmux client. With tmux's default `window-size latest`, the
  window takes the size of whichever client was used last, so typing here can resize the window in
  your other terminal until you use that one again.
- `tmux`, `git` and `gh` must be on the app's `PATH`. A bundled macOS app started from Finder may not see a
  Homebrew install.
- Session, teammate and transcript details come from Claude Code's own undocumented files under
  `~/.claude`, so a Claude Code update can break them.

## Layout

```
index.html, src/          React front end (App.tsx holds all UI, styles.css all styling)
src-tauri/src/main.rs     Tauri commands: thin wrappers that lock the connection and call db.rs
src-tauri/src/db.rs       All database code; does not depend on Tauri
src-tauri/src/workspace.rs Where project folders live and creating them; does not depend on Tauri
src-tauri/src/sessions.rs  Running Claude Code sessions, their sub-agents and transcripts; no Tauri
src-tauri/src/terminal.rs  Pseudo-terminals running `tmux attach-session`; does not depend on Tauri
src-tauri/src/git.rs       Working trees, branches and pull requests of a folder's repository; no Tauri
src-tauri/tauri.conf.json App name, identifier, window size, dev server URL
```

## Keyboard use

Every control can be reached with Tab.

- **New project**: press Enter on the button, type a name, Enter to create (Escape cancels).
- **Project row**: Enter selects it. The `…` button (or Shift+F10 or the context-menu key on the
  row) opens its menu; Up/Down move between Rename, Archive and Show recently closed, Enter
  chooses, Escape closes.
- **Rename**: Enter saves, Escape cancels. Double-clicking a name also starts a rename.
- **Sessions and sub-agents**: each line under a project is a button; Enter shows it in the main
  area and moves focus into a session's terminal. Inside the terminal, Tab goes to tmux, so click
  the sidebar (or use tmux's own keys) to leave it.
- **Archived**: Enter on the "Archived" heading expands or collapses the list; each archived
  project has an Unarchive button.
