## Files

## Approach
Pull request #{{number}} ({{title}}) conflicts with its base branch `{{base}}`. {{detached}}

`git fetch origin`, then `git merge origin/{{base}}`. Resolve each conflict keeping the behaviour of both sides, run the project's checks, commit the merge and push with `git push origin HEAD:{{branch}}`. Merge only: never rebase, never force push. Open no new pull request; report `done` with #{{number}}.

