# How to work in this project

## Branches and pull requests
- Never commit directly to the default branch, and never push to it.
- Keep pull request descriptions short: what changed and why, what was checked and how, and what was not checked.

## Working trees
- Work on a branch in a working tree that Harness gives you. A queue worker gets one when it starts. In a conversation, run `harness worktree <branch>` in the repository's folder: it prints the path. Never run `git worktree add` or `git worktree remove`.
- Never remove a main checkout, and never use `--force` to remove a working tree with uncommitted changes.

## Reporting
- Say what was changed, what was checked and how, and what was not checked.

