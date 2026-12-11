{{first}}. Confirm the merge: `gh pr view {{number}} --json state,headRefOid` must say MERGED. If it does not, change nothing for it and report `failed`.
{{second}}. Remove its working tree if `git worktree list` still shows one for `{{branch}}` in a folder not named `agent-<n>` (Harness reuses those; leave them): `git worktree remove <path>`, only if it has no uncommitted changes and no commits that are not in the pull request. Never use `--force` on a working tree with changes; leave it and say so.
{{third}}. Delete the branch locally (`git branch -D {{branch}}`) and on the remote (`git push origin --delete {{branch}}`) if they still exist. First compare the branch tip with the pull request's `headRefOid`; if the branch has commits that are not in the pull request, leave it and say so.

