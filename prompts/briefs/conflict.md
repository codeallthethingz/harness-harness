## Files

## Approach
These pull requests conflict with their base branches:
{{list}}
{{detached}}

Resolve them one at a time, in the order listed. For each: `git fetch origin`, check its branch out detached with `git checkout --detach origin/<branch>` (the first one is checked out already), then `git merge origin/<base branch>`. Resolve each conflict keeping the behaviour of both sides, run the project's checks, commit the merge and push with `git push origin HEAD:<branch>`. Merge only: never rebase, never force push. Open no new pull request; report `done` with #{{number}}, and say in the report what you did on each pull request.
