# Harness

A desktop app for keeping a list of projects and the Claude Code sessions that work on them. Each
project has folders; the app starts one Claude Code session per project (the "Orchestrator") inside
tmux, in the project's first folder with the others as extra working directories, and shows its
terminal, its sub-agents, and the repositories' pull requests, branches and files.

![The Harness window: four projects in the sidebar, the Checkout service project's Orchestrator working in its terminal, its four sub-agents, and its pull requests with checks running, passed and failed](docs/screenshots/hero.png)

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
| A Resolve conflicts button that asks the Orchestrator to fix a pull request's conflicts | ✅ | 🟡 |
| After a merge, including one made on GitHub, the branch deleted on GitHub and locally, its working tree removed and the local default branch brought up to date | ✅ | 🟡 |
| After a merge, a message to the project's Orchestrator saying which pull request merged | ✅ | 🟡 |
| The local branches and linked working trees of all of a project's repositories in one list under the project, leaving out the default branch and any branch already listed as a pull request | ✅ | — |
| The `CLAUDE.md` and other Markdown files that steer a project's agents, in one list next to its sessions, so you can review them often | ✅ | 🟡 |
| Bug, Feature and Research buttons that hand a task to the project's Orchestrator, with the draft kept through a reload | ✅ | 🟡 |
| A research agent's page as a conversation: its question, its answers and your messages, with a message field | ✅ | 🟡 |
| A Production switch per project that sends code review rules to its running sessions and adds them to new ones | ✅ | 🟡 |
| Several Claude accounts; on Automatic, a project's session moves to the next account at a usage limit, in the same conversation, and back once the first has usage again | ✅ | 🟡 |
| An Assistant that creates projects, adds repositories, switches Production and hands an Orchestrator a task from one typed instruction | ✅ | 🟡 |
| When an agent needs a key or password, a paste box for it; the agent gets only the path of a file that holds it, so the key never enters the chat or Claude's history | ✅ | 🟡 |
| The Slack threads of the last 7 days in the channels that talk about a project's repositories, with replies sent as you | ✅ | 🟡 |

### On the phone

Compared with Claude Code on a phone: Remote Control and the Claude mobile app.

| Feature | Harness | Claude Code |
| --- | :---: | :---: |
| Connects straight to your Mac over your own Tailscale network, with no Claude sign-in on the phone | ✅ | — |
| Notifications on the phone once you have left the Mac (no use of the Harness window for a minute), when something needs you: an Orchestrator asks a question, an agent asks for a key, or a pull request you wrote, review or have checked out becomes ready to merge | ✅ | 🟡 |
| Each project's open pull requests, by default only the ones you wrote, review, commented on or have checked out, with CI state | ✅ | 🟡 |
| Merge, Update and merge, and LGTM on a pull request | ✅ | — |
| Pasting a key an agent asked for, which goes to a file on the Mac and never into the chat | ✅ | — |
| A project's Slack threads of the last 7 days, to read and dismiss | ✅ | 🟡 |
| Bug, Feature and Research buttons, with the draft kept on the phone while the Mac cannot be reached | ✅ | 🟡 |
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

The first build takes several minutes. For a release bundle run `cargo tauri build` (output in
`src-tauri/target/release/bundle/`). A development build never updates itself, and it uses the
same data as an installed Harness on the same computer.

## Releasing

To publish version 0.4.0, from an up-to-date `main`:

```sh
git tag v0.4.0 && git push origin v0.4.0
```

GitHub Actions builds `Harness_0.4.0_aarch64.dmg` (Apple Silicon only) and attaches it to a new
release on this repository's [Releases page](https://github.com/codeallthethingz/harness-harness/releases).
The version comes from the tag; nothing needs editing first.

## Where the data lives

| What | Path |
| --- | --- |
| Database (macOS) | `~/Library/Application Support/dev.harness.desktop/harness.db` |
| Database (Linux) | `~/.local/share/dev.harness.desktop/harness.db` |
| Rules files | `rules.md` and `rules-<project id>.md`, next to `harness.db` |
| Usage of each Claude account | `usage/<account>.json` and `usage/<account>.hit`, next to `harness.db` |
| Tokens of added Claude accounts | the macOS Keychain, service `dev.harness.desktop.claude-token` |
| Slack token | the macOS Keychain, service `dev.harness.desktop.slack-token` |
| Secrets pasted for an agent, for up to 10 minutes | `harness-secrets` in your user's temporary folder (`$TMPDIR`) |
| Project folders | `~/harness-harness/projects/<project id>` |

To start over with no projects, quit the app and delete `harness.db`. The app never deletes a
project folder, and renaming or archiving a project leaves its folder in place. Repositories added
with "Add repository…" are cloned into the project folder.

## What it does

**Sidebar**
- Create, rename (F2 or double-click), archive and unarchive projects.
- Each project's ☰ menu: Add folder…, Add repository… (clone from GitHub), Add Remote Control
  session… (link a session you started yourself), Add Claude cloud session…, Project settings…,
  Archive.
- A project with nothing in it shows the four Add buttons in the main area.
- Switches in the same menu, per project: "Show recently closed agents", "Only Relevant PRs", and
  Prototype / Production.
- Production (💪 on the project) adds rules to the project's sessions: run `/deklonk` on new code,
  terse pull request descriptions, and screenshots of interface changes.
  Harness installs the `/deklonk` skill into `~/.claude/skills` when it starts, unless a copy is already
  there. The skill needs two command-line tools, `crapper` and `mutator`, and asks before installing them.
- Each project has one Orchestrator line, with a "start" button when its tmux session is not
  running. An Orchestrator an older version of the app started in a single folder shows as
  "<folder> (old Orchestrator)" until it ends, so you can open and stop it.

**Settings** (Cmd+, or Ctrl+, from anywhere, or the button at the bottom of the sidebar)
- Rules for agents: instructions added to every Claude Code session the app starts.
- Starting model for those sessions.
- Notifications on this Mac: a checkbox, on by default, for the Mac's own notifications when an Orchestrator asks a question or a pull request is ready to merge. Phones get theirs either way.
- Multiple Claude accounts: add another Claude account by pasting a token from `claude setup-token`, or remove
  one. Adding and removing work only in the window on the Mac.
- Project settings…: instructions for one project's sessions, and "Move to CLAUDE.md", which asks
  the Orchestrator to move them into the repository's `CLAUDE.md` through a pull request. Also the
  project's Claude account: Main login, an added account, or Automatic, which moves the Orchestrator
  to the next account (Main login first, then the order in Settings) when one reaches its usage
  limit, continuing the same conversation, and back once the earlier account has usage again.
  On Automatic, the line under the project's name says which account it is on and when it moves back.
- Slack token: a user token (`xoxp-`) from a Slack app you create, with the scopes listed there. It is kept only in
  the macOS Keychain. It can be added or removed only in the window on the Mac.

![Project settings with the Claude account set to Automatic; in the sidebar, the Event pipeline project is on the account work-2 and moves back to Main login at 10:00 PM](docs/screenshots/accounts.png)

**Secrets**
- When an agent needs a key, token or password, it asks Harness for it by name and says why, instead of asking you
  to paste it into the chat. Every Orchestrator Harness starts gets this rule, and is told to put it in the brief of
  any sub-agent that may need a key.
- Harness shows a paste box with the name and the reason, on the Mac and on a paired phone. What you paste is saved to
  a file on the Mac that only your user can read, and the agent gets only the file's path. The key does not appear in
  the chat, the terminal or Claude's history.
- The file is deleted when the agent says it is done with it, or after 10 minutes, and any file left over is deleted
  when Harness starts.

![The paste box over the Harness window: an agent asks for cpln-prod-token to create the Control Plane secret for the billing service, with a password field and Save and Cancel buttons](docs/screenshots/secret.png)

**Assistant** (the button at the top of the sidebar)
- Opens a conversation page: type what you want, and the Assistant's answers appear above the field. It can list, create,
  rename, archive and unarchive projects, add or create repositories, create a new folder inside the folders location set
  in Settings and add it to a project, switch Production on or off, start an Orchestrator and hand it a task, and file a
  feature request for Harness. Archiving, creating a GitHub repository and filing a request ask you first, in its
  terminal, which "Show terminal" opens.

![The Assistant's conversation page: the request to make a Billing project with a new billing-api folder and have its Orchestrator add a Copy link button, the Assistant's one-sentence answer, its send_task call in progress, and Billing in the sidebar](docs/screenshots/assistant.png)

**Phone** ("Pair phone" at the bottom of the sidebar)
- Shows a QR code for opening Harness on a phone signed in to the same Tailscale network. The phone gets the same
  projects, terminals, sub-agents and pull requests, with a row of keys under the terminal.
- Notifications: on the phone, open Settings in Harness and tap "Turn on notifications"; on an iPhone, first add Harness
  to the Home Screen (Share, then Add to Home Screen) and open it from there. The Pair phone dialog on the Mac lists the
  phones getting notifications and has a Remove button for each; making a new pairing token removes all of them.

<p>
  <img src="docs/screenshots/phone-sidebar.png" width="300" alt="Harness on a phone: the project list open, with the Checkout service project's sub-agents and pull requests">
  <img src="docs/screenshots/phone-terminal.png" width="300" alt="Harness on a phone: the Orchestrator's terminal, with Esc, Tab, arrow and Ctrl+C keys below it">
</p>

**Session panel** (opens under the selected session)
- The session's live terminal in the main area; you can type into it.
- Sub-agents and teammates, each showing its transcript. A teammate running in its own tmux pane has a message
  field under its transcript, and a research agent's page (its name starts with `research-`) shows only its question,
  its answers and your messages, as a conversation.
- Bug, Feature and Research buttons above the Orchestrator's terminal: each opens a box whose text is sent to the
  Orchestrator, starting with "Bug:", "Feature:" or "Research:". After a Research task, the new research agent's page
  opens by itself.
- Folders: the project's folders, under the Orchestrator.
- Open pull requests with their CI state and marks for your reviews and comments.
- Important files: the Markdown files in each folder and the `CLAUDE.md` files, shown rendered.
- Local branches and linked git working trees.
- With several folders, each of these lists covers all of them, and each row starts with its
  repository's folder name. Pull requests of different repositories on the same branch are shown
  together under the branch name.
- Click a heading to hide that group under every session.
- Slack, once a Slack token is saved in Settings: the threads of the last 7 days in the channels that talk about the
  project, newest activity first. Harness looks for those channels once a day, among the channels you are a member of:
  one where at least 3 messages of the last 30 days name one of the project's GitHub repositories or the project's
  name, or whose name, topic or purpose contains one of them. The channels are listed under the threads, with a
  button to stop watching one. Harness reads their threads every 5 minutes.
- A thread opens in the main area with all its replies, an "Open in Slack" button and a Dismiss button, which hides it
  until someone replies again. On the Mac you can reply, posted in Slack as you. Harness never sends a reply to a
  channel whose name starts with `cust-`; on the phone you can read and dismiss threads, not reply.

![The page of a research agent: its question, an answer with a table of card decline codes, a follow-up message and its answer, and a message field at the bottom](docs/screenshots/research-agent.png)

![The Research task box over the Orchestrator's terminal, with a question typed in and Cancel and Send buttons](docs/screenshots/research-task.png)

![A Slack thread in Harness: messages about errors on staging in #checkout-eng, a reply box with Send and Send and dismiss buttons, and in the session panel the project's Slack threads and the three channels it watches](docs/screenshots/slack.png)

**Pull request view**
- The diff with syntax colouring, the description, and an "Open on GitHub" button.
- Merge pull request, Update and merge, Update branch, Ready for review, LGTM, and Request changes.

![A pull request in Harness: its title, branch, author and reviewers, a note that a sub-agent is working on it, its description, and the diff with syntax colouring](docs/screenshots/pull-request.png)

## What it changes outside the app

- **Starting the Orchestrator** creates a tmux session named `harness-<project name>` and types the
  `claude` command into it, naming the session `<project name>-orchestrator`.
- **Each Orchestrator it starts** gets a status line and a `StopFailure` hook (through `--settings`)
  that run the Harness binary, which writes the account's usage percentages and reset times to the
  `usage` folder in the app's data folder; the status line you set up yourself still runs and shows.
- **Adding a folder or linking a session** while the Orchestrator runs types a line about it into its
  terminal once it is idle. A new folder becomes one of its working directories at its next start.
- **Request changes** (on a file or a pull request) types your text into the Orchestrator's
  terminal and presses Enter.
- **Merge pull request** squash-merges with `gh pr merge`. "Update and merge" updates the branch on
  GitHub and can switch on GitHub's auto-merge, which merges later even if the app is closed.
- **Update branch**, **Ready for review** and **LGTM** change the pull request on GitHub without
  asking first. "Add me as reviewer and LGTM" also adds you as a reviewer.
- **After a merge**, including one made outside the app, it fast-forwards the local default branch,
  deletes the merged branch on GitHub and locally, and removes its working tree, leaving any of them
  that has changes the merge does not contain.
- **After a merge** it also types a line into the project's Orchestrator saying the pull request was
  merged, once the session is idle. Half-typed text in that terminal is sent with it.
- **Flipping Prototype / Production** types the change, and the Production rules when turned on, into
  the project's running Orchestrators once each is idle. Half-typed text there is sent with it.
- **Move to CLAUDE.md** sends the instructions to the Orchestrator and clears them in the app.
- **Send** on a Slack thread posts your reply in that thread, as you.

## Known limits

- A session not started inside tmux cannot be shown.
- Each open terminal is an extra tmux client; with tmux's default `window-size latest`, typing in
  the app can resize the window in your other terminal.
- Rules and project instructions are read when a session starts; changes do not reach running
  sessions. Sessions linked with "Add Remote Control session…" never get them.
- Folders cannot be removed from a project, and the app never stops or renames a tmux session.
- Folder paths are compared as text, so a path reached through a symlink does not match.
- Cloud sessions show only their terminal: no working mark, sub-agents or panel.
- An Orchestrator started by an older Harness reports no usage, so Automatic may not notice when its
  account reaches a limit; start it again once from this version.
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
src-tauri/src/sessions.rs  Running Claude Code sessions, sub-agents and transcripts
src-tauri/src/terminal.rs  Terminals attached to tmux
src-tauri/src/tmux.rs      Starting Claude Code in tmux, typing into a pane
src-tauri/src/shell_path.rs The login shell's PATH for an app opened from Finder
src-tauri/src/files.rs     A session's Markdown and CLAUDE.md files
src-tauri/src/git.rs       Branches, working trees and pull requests
src-tauri/tauri.conf.json  App name, identifier, window size
```
