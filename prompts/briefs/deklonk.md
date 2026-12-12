## Files

## Approach
Clean up the code pull request #{{number}} ({{title}}) adds, before it merges. {{detached}}

List the files that pull request changed with `gh pr diff {{number}} --name-only`, then run the `/deklonk` skill on them: its target is the function with the highest CRAP score in those files, not elsewhere in the repository. Do every step in this working tree, not in a `git worktree` of your own. Make a new branch here whose name starts with `deklonk-` (`git switch -c deklonk-<name>`), so Judge finds it, commit, push the new branch, and open the pull request into `{{branch}}` (`gh pr create --base {{branch}}`), never into the default branch. Never rebase or force push. Never merge that pull request: Harness merges it into `{{branch}}` once its checks pass. Report `done` with the new pull request's number. If no function in those files scores 10 or more, change nothing, open no pull request, and report `done` saying so, with no `#` number anywhere in the report.
