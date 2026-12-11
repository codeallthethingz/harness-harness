# Harness

A desktop app for keeping a list of projects and the Claude Code sessions that work on them. Each
project has folders and a queue of tasks. Harness writes a brief for each task you add, then starts a
Claude Code worker for it inside tmux, in its own git working tree, and shows the queue, the workers,
and the repositories' pull requests, branches and files.

It is built with [Tauri 2](https://v2.tauri.app/): a React + TypeScript front end in `src/` and a
Rust back end in `src-tauri/`.

## Harness and Claude Code

Every session Harness shows is a Claude Code session. These tables list only what Harness adds to Claude Code.

### On the Mac

| Feature | Harness | Claude Code |
| --- | :---: | :---: |
| The open pull requests of all of a project's repositories in one list under the project, by default only the ones you wrote, are asked to review, have reviewed or commented on, or have checked out in a working tree; Show all adds the rest. Each shows its CI state and marks for your reviews and comments | ✅ | 🟡 |
| Merge, Update and merge, Update branch and Ready for review on any pull request in that list | ✅ | 🟡 |
| LGTM: approve a pull request on GitHub, adding yourself as a reviewer first if needed | ✅ | — |
| A Resolve conflicts button that hands a pull request's conflicts to the worker on it, or to a new task at the front of the queue | ✅ | 🟡 |
| After a merge, including one made on GitHub, the branch deleted on GitHub and locally, its working tree removed and the local default branch brought up to date | ✅ | 🟡 |
| After a merge, each clean-up step that failed and why, shown in the pull request view or the Pull requests list | ✅ | 🟡 |
| The local branches and linked working trees of all of a project's repositories in one list under the project, leaving out the default branch and any branch already listed as a pull request | ✅ | — |
| The `CLAUDE.md` and other Markdown files that steer a project's agents, in one list next to its sessions, so you can review them often | ✅ | 🟡 |
| A New item button that adds an item to the project's queue, and a Conversation button that starts a research agent, with the conversation's draft kept through a reload | ✅ | 🟡 |
| A research agent's page as a conversation: its question, its answers and your messages, with a message field | ✅ | 🟡 |
| A Production switch per project that sends code review rules to its running sessions and adds them to new ones | ✅ | 🟡 |
| Several Claude accounts; on Automatic, a project's session moves to the next account at a usage limit, in the same conversation, and back once the first has usage again | ✅ | 🟡 |
| A Meta button that creates projects, adds repositories, switches Production and adds a task to a project's queue from one typed instruction | ✅ | 🟡 |
| When an agent needs a key or password, a paste box for it; the agent gets only the path of a file that holds it, so the key never enters the chat or Claude's history | ✅ | 🟡 |

### On the phone

Compared with Claude Code on a phone: Remote Control and the Claude mobile app.

| Feature | Harness | Claude Code |
| --- | :---: | :---: |
| Connects straight to your Mac over your own Tailscale network, with no Claude sign-in on the phone | ✅ | — |
| Notifications on the phone once you have left the Mac (no use of the Harness window for a minute), when something needs you: a worker or conversation asks a question, an agent asks for a key, or a pull request you wrote, review or have checked out becomes ready to merge | ✅ | 🟡 |
| Each project's open pull requests, by default only the ones you wrote, review, commented on or have checked out, with CI state | ✅ | 🟡 |
| Merge, Update and merge, and LGTM on a pull request | ✅ | — |
| Pasting a key an agent asked for, which goes to a file on the Mac and never into the chat | ✅ | — |
| New item and Conversation buttons, with the conversation's draft kept on the phone while the Mac cannot be reached | ✅ | 🟡 |
| A research agent's page as a conversation you can reply to | ✅ | — |

✅ has it · 🟡 has part of it · — does not have it

Harness runs Claude Code and needs it installed. The Claude Code column was checked against
[Claude Code's documentation](https://code.claude.com/docs) on 6 December 2026.

## Install

Releases are built for Macs with Apple Silicon. On an Intel Mac or on Linux, build from source
(below). Harness does not run on Windows.

1. Download `Harness_<version>_aarch64.dmg` from the
   [latest release](https://github.com/codeallthethingz/harness-harness/releases/latest).
2. Open the `.dmg` and drag Harness to Applications.
3. In Terminal, run `xattr -cr /Applications/Harness.app`. The app is not signed with an Apple
   developer certificate, so macOS blocks it after download until you do this.
4. Open Harness.

It needs `tmux`, `claude`, `git` and `gh` (signed in) installed, and Tailscale for phone access.
It looks for them on the `PATH` your login shell sets up, as a Terminal window would.

### Updates

An installed Harness keeps itself up to date. A few seconds after it starts, and every 10 seconds,
it asks GitHub for this repository's latest release. When that is newer than itself, the version
line at the bottom of the sidebar shows a button with the new version number, and a "?" that lists
what is new. Nothing is downloaded yet. It keeps asking while that button shows: when an even newer
release comes out, the button shows the newer number.

Clicking the button, on the Mac or on your phone, downloads the newest release's `.dmg`, checks it,
puts the app inside in place of the installed one, and restarts Harness into it. If any step
fails, Harness keeps running the version it has, the reason shows on the version line, and the
button stays so a click tries again.

Before the app inside replaces the installed one, Harness checks that the download matches the
checksum GitHub lists for it, that it contains `Harness.app` with this app's bundle identifier and
the release's version, and that its code signature is intact (`codesign --verify --deep --strict`).
There is no signature of our own: the download is trusted because GitHub serves it over HTTPS from
this repository's releases. Anyone who can publish a release here can put any app on every Mac
running Harness.

## Build from source

Harness builds on macOS and Linux.

- **Rust** (stable) with `cargo`, from [rustup.rs](https://rustup.rs/). Add `~/.cargo/bin` to your
  `PATH` if `cargo` is not found.
- **Tauri CLI 2**: `cargo install tauri-cli --version "^2" --locked`
- **Node.js** 20 or newer, with `npm`.
- **macOS**: Xcode Command Line Tools (`xcode-select --install`). Linux needs the packages in
  [Tauri's prerequisites](https://v2.tauri.app/start/prerequisites/).
- `tmux`, `claude`, `git` and `gh` (signed in) on the app's `PATH`.

```sh
npm install
cargo tauri dev
```

The first build takes several minutes. To keep a development build running in the background
instead, run `./start.sh`; `./start.sh stop` stops it. It starts `cargo tauri dev` again whenever
the app quits, and rebuilds after a build that failed once a file in `src-tauri` changes. Only one
copy runs at a time, and its output goes to `$TMPDIR/harness-dev.log`. For a release bundle run `cargo tauri build` (output in
`src-tauri/target/release/bundle/`). A development build never updates itself. It keeps its data in
`dev.harness.desktop.dev` and its tmux sessions under `harness-dev-`, separate from the installed app.

## Releasing

Every push to `main` publishes a release. GitHub Actions picks the next version from the commit
titles since the latest tag (a `feat` gives a minor bump, anything else a patch; a breaking change
gives a minor bump below 1.0.0 and stops the run at 1.0.0 or above), builds
`Harness_<version>_aarch64.dmg` (Apple Silicon only), tags the commit and attaches the `.dmg` to a
new release on this repository's [Releases page](https://github.com/codeallthethingz/harness-harness/releases).

To publish a chosen version by hand, for example 1.0.0, from an up-to-date `main`:

```sh
git tag v1.0.0 && git push origin v1.0.0
```

## Where the data lives

| What | Path |
| --- | --- |
| Database (macOS) | `~/Library/Application Support/dev.harness.desktop/harness.db` |
| Database (Linux) | `~/.local/share/dev.harness.desktop/harness.db` |
| Rules files | `rules.md` and `rules-<project id>.md`, next to `harness.db` |
| Usage of each Claude account | `usage/<account>.json` and `usage/<account>.hit`, next to `harness.db` |
| Tokens of added Claude accounts | the macOS Keychain, service `dev.harness.desktop.claude-token` |
| Secrets pasted for an agent, for up to 10 minutes | `harness-secrets` in your user's temporary folder (`$TMPDIR`) |
| Project folders | `~/harness-harness/projects/<project id>` |

To start over with no projects, quit the app and delete `harness.db`. The app never deletes a
project folder, and renaming or archiving a project leaves its folder in place. Repositories added
with "Add repository…" are cloned into the project folder.

## What it does

**Sidebar**
- Create, rename (F2 or double-click), archive and unarchive projects.
- Each project's ☰ menu: Add context… (a folder), Add repository… (clone from GitHub), Add Remote Control
  session… (link a session you started yourself), Add Claude cloud session…, Project settings…,
  Archive.
- A project with nothing in it shows the four Add buttons in the main area.
- Switches in the same menu, per project: "Show recently closed agents", "Only Relevant PRs", and
  Prototype / Production.
- Production (💪 on the project) adds rules to the project's sessions: terse pull request descriptions
  and screenshots of interface changes. When a queue item's pull request opens, Harness adds a deklonk
  ticket for it at the top of the queue. The ticket goes through triage, runs `/deklonk` on the files the
  pull request changed, and opens its own pull request into that pull request's branch. The first pull
  request shows as waiting on the ticket, with no Merge button, until the ticket's pull request has merged.
  Tickets Harness adds itself (failed checks, conflicts, changes asked for on a pull request, and
  deklonk) get no deklonk ticket.
  Harness installs the `/deklonk` skill into `~/.claude/skills` when it starts, unless a copy is already
  there. The skill needs two command-line tools, `crapper` and `mutator`, and asks before installing them.
- Selecting a project opens its queue. The panel under the project lists its workers, pull requests,
  contexts, files, branches and working trees.

**Settings** (Cmd+, or Ctrl+, from anywhere, or the button at the bottom of the sidebar)
- Rules for agents: instructions given to every queue worker and conversation the app starts.
- Model for Meta, the in-app assistant. Each queue task gets its model when its brief is written.
- Notifications on this Mac: a checkbox, on by default, for the Mac's own notifications when a worker or conversation asks a question or a pull request is ready to merge. Phones get theirs either way.
- Multiple Claude accounts: add another Claude account by pasting a token from `claude setup-token`, or remove
  one. Adding and removing work only in the window on the Mac.
- Project settings…: instructions for one project's agents, and "Move to CLAUDE.md", which adds a
  task to the queue that moves them into the repository's `CLAUDE.md` through a pull request. Also the
  project's Claude account: Main login, an added account, or Automatic, which starts each new worker
  on the first account (Main login first, then the order in Settings) that has not reached its usage limit.
  A project fixed to an added account shows that account's name under the project's name.

![Project settings for the Event pipeline project with the Claude account set to Automatic](docs/screenshots/accounts.png)

**Secrets**
- When an agent needs a key, token or password, it asks Harness for it by name and says why, instead of asking you
  to paste it into the chat. Every worker and conversation Harness starts gets this rule, and is told to put it in the
  brief of any agent that may need a key.
- Harness shows a paste box with the name and the reason, on the Mac and on a paired phone. What you paste is saved to
  a file on the Mac that only your user can read, and the agent gets only the file's path. The key does not appear in
  the chat, the terminal or Claude's history.
- The file is deleted when the agent says it is done with it, or after 10 minutes, and any file left over is deleted
  when Harness starts.

![The paste box over the Harness window: an agent asks for cpln-prod-token to create the Control Plane secret for the billing service, with a password field and Save and Cancel buttons](docs/screenshots/secret.png)

**Meta** (the button at the top of the sidebar: perform workspace actions, report bugs, ask for features)
- Opens a conversation page: type what you want, and Meta's answers appear above the field. It can list, create,
  rename, archive and unarchive projects, add or create repositories, create a new folder inside the folders location set
  in Settings and add it to a project, switch Production on or off, add a task to a project's queue, start a
  conversation, and file a
  feature request for Harness. Archiving, creating a GitHub repository and filing a request ask you first, in its
  terminal, which "Show terminal" opens.


**Phone** ("Pair phone" at the bottom of the sidebar)
- Shows a QR code for opening Harness on a phone signed in to the same Tailscale network. The phone gets the same
  projects, terminals, agents and pull requests, with a row of keys under the terminal.
- Notifications: on the phone, open Settings in Harness and tap "Turn on notifications"; on an iPhone, first add Harness
  to the Home Screen (Share, then Add to Home Screen) and open it from there. The Pair phone dialog on the Mac lists the
  phones getting notifications and has a Remove button for each; making a new pairing token removes all of them.

<p>
  <img src="docs/screenshots/phone-sidebar.png" width="300" alt="Harness on a phone: the project list open, with the Checkout service project's agents and pull requests">
</p>

**Session panel** (opens under the selected session)
- The session's live terminal in the main area; you can type into it.
- Agents, each showing its transcript. An agent running in its own tmux pane has a message
  field under its transcript, and a research agent's page (its name starts with `research-`) shows only its question,
  its answers and your messages, as a conversation.
- New item and Conversation buttons above every page of the project. New item opens the same box as the queue
  column and adds the item to the project's queue. Conversation starts a conversation with its own Claude, outside
  the queue; its page opens by itself.
- Contexts: the project's folders.
- Open pull requests with their CI state and marks for your reviews and comments.
- Important files: the Markdown files in each folder and the `CLAUDE.md` files, shown rendered. With several folders they are grouped under a heading per folder.
- Local branches and linked git working trees.
- With several folders, each of these lists covers all of them, and each row starts with its
  repository's folder name. Pull requests of different repositories on the same branch are shown
  together under the branch name.
- Click a heading to collapse its group in every session of the project: it shrinks to its icon and count, such as
  "(3)", in a row at the bottom of the panel, and turns red when something in it waits for you (a question from an
  agent, or a pull request ready to merge). Click it to open the group again.
- A new project starts with only Pull requests, Agents and Contexts open; the other groups start collapsed.

![The page of a research agent: its question, an answer with a table of card decline codes, a follow-up message and its answer, and a message field at the bottom](docs/screenshots/research-agent.png)

**Pull request view**
- The diff with syntax colouring, the description, and an "Open on GitHub" button.
- Merge, Update and merge, Update branch, Ready for review, LGTM, and Request changes.

![A pull request in Harness: its title, branch, author and reviewers, a note that an agent is working on it, its description, and the diff with syntax colouring](docs/screenshots/pull-request.png)

## What it changes outside the app

- **Each worker and conversation** runs `claude` in its own tmux pane; a worker works in its own git
  working tree under `~/harness-harness/worktrees/`.
- **Each Claude session it starts** gets a status line and a `StopFailure` hook (through `--settings`)
  that run the Harness binary, which writes the account's usage percentages and reset times to the
  `usage` folder in the app's data folder; the status line you set up yourself still runs and shows.
- **Request changes** on a file adds your text to the project's queue. On a pull request it types your
  text into the terminal of the worker kept for that pull request while its checks run, and otherwise
  adds a task for it at the front of the queue.
- **Merge** squash-merges with `gh pr merge`. "Update and merge" updates the branch on
  GitHub and can switch on GitHub's auto-merge, which merges later even if the app is closed.
- **Update branch**, **Ready for review** and **LGTM** change the pull request on GitHub without
  asking first. "Add me as reviewer and LGTM" also adds you as a reviewer.
- **After a merge**, including one made outside the app, it fast-forwards the local default branch,
  deletes the merged branch on GitHub and locally, and removes its working tree, leaving any of them
  that has changes the merge does not contain.
- **After a merge** Harness does this clean-up itself and starts no agent for it. Each step it could
  not do shows with the reason: after the Merge button, on the merged pull request's page until you
  close it; after a merge made elsewhere, in the Pull requests list until you dismiss it.
- **Flipping Prototype / Production** applies to workers started after the flip; running workers keep
  their rules.
- **Move to CLAUDE.md** adds a task to the queue that moves the instructions into `CLAUDE.md`.

## Known limits

- A session not started inside tmux cannot be shown.
- Each open terminal is an extra tmux client; with tmux's default `window-size latest`, typing in
  the app can resize the window in your other terminal.
- Rules and project instructions are read when a session starts; changes do not reach running
  sessions. Sessions linked with "Add Remote Control session…" never get them.
- Folders cannot be removed from a project, and the app never stops or renames a tmux session.
- Folder paths are compared as text, so a path reached through a symlink does not match.
- Cloud sessions show only their terminal: no working mark, agents or panel.
- Session and transcript details come from Claude Code's undocumented files under `~/.claude`, so a
  Claude Code update can break them.

## Keyboard use

Every control can be reached with Tab. Shift+F10 or the context-menu key on a project row opens its
☰ menu. Inside a terminal, Tab goes to tmux; click the sidebar to leave it.

## Important files

```
src/App.tsx                All UI
src/styles.css             All styling
src-tauri/src/main.rs      Tauri commands
src-tauri/src/db.rs        Database and schema migrations
src-tauri/src/workspace.rs Project folders
src-tauri/src/sessions.rs  Running Claude Code sessions, agents and transcripts
src-tauri/src/terminal.rs  Terminals attached to tmux
src-tauri/src/tmux.rs      Starting Claude Code in tmux, typing into a pane
src-tauri/src/shell_path.rs The login shell's PATH for an app opened from Finder
src-tauri/src/files.rs     A session's Markdown and CLAUDE.md files
src-tauri/src/git.rs       Branches, working trees and pull requests
src-tauri/tauri.conf.json  App name, identifier, window size
```
