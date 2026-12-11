## Files

## Approach
The checks of pull request #{{number}} ({{title}}) failed: {{failing}}. {{detached}}

Read the failed runs with `gh pr checks {{number}}`, then `gh run view <run id> --log-failed`, find the cause, fix it, run the check locally, commit, and push with `git push origin HEAD:{{branch}}`. If the pull request did not cause the failure (a flaky run, an outage, or a failure also on the default branch), change no code: re-run it once with `gh run rerun <run id> --failed` and say so in the report. Never weaken or skip a check. Open no new pull request; report `done` with #{{number}}.

