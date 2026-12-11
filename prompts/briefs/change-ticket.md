Its ticket [#{{ticket}}]({{queue}}{{ticket}}) still has these boxes unticked:
{{boxes}}
This is later work on that ticket, so it gets a pull request of its own. In your working tree, make a new branch from there (`git switch -c <new branch>`), do the change, run the project's checks, commit, push the new branch, and open a new pull request into `{{branch}}` (`gh pr create --base {{branch}}`). Once it is pushed, tick on ticket #{{ticket}} each of those boxes your pull request completes (`item tick {{ticket}} "<box text>"`, as your rules say). Never rebase or force push. Report `done` with the new pull request's number.

