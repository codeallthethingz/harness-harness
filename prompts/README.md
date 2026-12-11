# Prompts

The text Harness gives its agents. Each file is compiled into the app with `include_str!` and read through
`src-tauri/src/prompts.rs`:

- The loader drops the file's last newline. Every file ends with one; a file whose text itself ends with a newline
  ends with a blank line.
- A comment at the very top of a file (from `<!--` on line one to the first line that ends with `-->`) is for the
  reader and never reaches the agent.
- `{{name}}` is a placeholder the code fills when it sends the text, for example `{{harness}}` (the path of the
  Harness app's command), `{{number}}` (a pull request's number) or `{{branch}}`.

## What makes up each agent's prompt

The system prompt files are joined in this order, with a blank line between them; a part that is empty is left out.

| Agent | System prompt, in order | First message |
| --- | --- | --- |
| Worker | Persona the triager picked (`personas/*.md`, as `--agent`); then appended: the rules from Settings (`default-rules.md` until the user saves their own), the project's instructions and, in Production, `production.md`, then `secrets.md`, `queue-links.md`, `worker.md`, `worker-tick.md`, `worker-cleanup.md` (Fable only) | Written in queue.rs `start_worker`: the folders, the brief (the triager's, or one of `briefs/*.md` for follow-up work on a pull request) and the item. While its pull request is open: `messages/checks-failed.md` when the checks fail. After a usage limit: `messages/continue.md` |
| Triager | `triager.md`, then the list of personas | The item, then one of `messages/triage-report.md`, `messages/triage-note.md` or `messages/triage-follow-up.md` |
| Judge | `judge.md` | The pull request's title, description and diff, and the description of the deklonk pull request merged into its branch |
| Conversation | Persona (`personas/researcher.md`, or `personas/actor.md`); then appended: the rules from Settings, the project's instructions and `production.md` as for a worker, then `secrets.md`, `queue-links.md`, `conversation.md`, `conversation-harness.md` (when the Harness tools are running), `conversation-cleanup.md` (Fable only) | The user's text |
| Assistant | `assistant.md`, appended to Claude Code's own | The user's instruction |

## Briefs for follow-up work

`briefs/` holds the briefs Harness writes itself when a pull request merged, its checks failed, it conflicts with its
base branch, the user asked for a change on it, or, in Production, it opened and needs its `/deklonk` clean-up
(`briefs/deklonk.md`). `briefs/detached.md` goes inside all but the first.
