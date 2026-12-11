---
name: deklonk
description: Take a pull request and, for every function it changed or added, pin it with tests, prove the tests with mutation testing, refactor it under CRAP 10 where it scores 10 or more, clean the names, and open one PR for review. Usage - /deklonk <pull request number or URL>.
---

# deklonk

Pin, mutation-test and, where a function scores CRAP 10 or more, refactor every
**target**: each function a pull request changed or added, without changing what it
does. The order is the safety argument: tests
**pin** the behaviour before any production line moves, mutation testing proves the pin
holds, and only then is the code reshaped. Each step has a gate; the next step starts
when the gate passes.

Tools: `crapper` (CRAP per function, worst first) and `mutator` (mutation testing), both
on PATH; `--help` on either gives the flags. Run them from the directory that holds the
targets' build file (`go.mod`, `package.json`, `Cargo.toml`), which is also where they
write `.metrics/` and `target/`.

## 0. Prerequisites

Check that `crapper` and `mutator` are on PATH and that the `clean-code` skill is
available. If one is missing, tell the user which, where it comes from, and ask before
installing anything:

- `crapper`: github.com/unclebob/crapper. Clone it, then put a launcher on PATH that runs
  `exec <clone>/crapper "$@"`; its first run creates `.venv` and installs the tool.
- `mutator`: github.com/unclebob/mutator. Clone it next to the `crapper` clone (it reads
  `../crapper`) and add a launcher the same way.
- `clean-code`: `skills/clean-code` in github.com/sickn33/agentic-awesome-skills; copy that
  folder to `~/.claude/skills/clean-code`.

## 1. Target

Read the pull request's diff (`gh pr diff <n>`) and list every function it changed or
added. Those are the targets. Never pick a function outside the diff. Run `crapper` in
each module (directory with a build file) that holds a target. Tell the user the list and
carry on; the choice needs no approval.

Save each target's branch count, coverage and CRAP from those reports: they are the
"before" numbers of the PR.

**Gate:** a named list of targets, each with its before numbers.

## 2. Branch

If Harness gave the run a working tree (a queue worker's message names one, or
`harness worktree <branch>` printed one), work there and never run `git worktree add`.
Otherwise create a branch in its own `git worktree`; all later steps run there. Follow
the repo's own rules for branching and landing where it has them.

The commits go on the pull request's own branch, so they land in that pull request.

## 3. Pin (test files only)

Run this for every target. Write tests that enter through the target's existing entry
points and assert on what a caller can observe: output, return values, error text, requests made, files written.

Where the code has no test seam, pin it from outside the process boundary it already
has: swap a default transport, point `HOME` and config paths at temp directories, capture
stdout. When the only way to reach a line is to change production code, name the line
and ask the user.

Every test changes into a temp directory before it runs a target, so a default path
resolves there and never to a tracked file.

**Gate:** `crapper` shows 100% coverage for each target, or each uncovered line
is listed with the reason it cannot be reached. `git diff --stat` against the base shows
test files only. Commit.

## 4. Mutate (test files only)

Run `mutator --mutate-all <file>` for every file that holds a target. For each
**survivor** in a target, tighten the test that should have caught it: assert the exact
value, the exact count, the exact error.

`mutator` rewrites the source file for each mutant and restores it. After every run,
`git status` shows no modified production file; restore it with git if a run was
interrupted.

**Gate:** every mutant in each target is killed.
The diff since step 3 is test files only. Commit.

## 5. Refactor (production files only)

Only for targets whose before CRAP is 10 or more; targets under 10 skip steps 5 and 6.
Extract functions until each such target and everything extracted from it score under 10
in `crapper <file>`. Other functions in the file are out of scope, whatever they score. In order
of payoff: one function per subcommand or case, then one per distinct job inside the
largest remainder (parse the flags, load the state, check the precondition, do the
write), then merge logic that two callers each carry a copy of.

Behaviour stays byte-identical: flags, output, error text, exit codes. Run the tests
after each extraction. The test files are frozen for this step, which is what makes the
commit reviewable: the same tests pass before and after.

A bug found on the way is recorded for the PR and left as it is.

Then run `mutator` again (its default reruns survivors and sites in new or rewritten
functions). A new survivor is killed in a separate test-only commit after the refactor
commit.

**Gate:** every function the refactor touched or created scores under 10 at 100%
coverage; tests pass; `git diff` on the test files across the refactor commit is empty.

## 6. Clean

Invoke the `clean-code` skill on the functions step 5 created or changed, and nothing
else in the file.

Names carry the weight here. Each function is named for what it does, verb then object
(`jiraListComments`, `refuseDuplicate`), chosen fresh from the body rather than inherited
from a subcommand, a flag or the brief. Two names in the same file differ by more than a
letter or a plural. Locals say what they hold (`reviewStatePath`, not `sp`). A new
function shares no name with a method it calls.

Tests change only where they reference a renamed identifier.

**Gate:** tests pass, the step 5 scores still hold, public behaviour and
`--help` output unchanged. Commit separately from step 5.

## 7. One PR

Push and open a single PR with the commits in step order. The body, written for a
reviewer who has seen none of this:

- what the targets were and what they are now, in two sentences;
- the commits in order, one line each, saying which touch tests only and which touch
  production only;
- a before/after table with a row for every target, plus a row for each function the
  refactor created. Columns: function, branches, coverage, CRAP score, mutation result
  (mutants caught/total). CRAP is always its own column, even where coverage is 100%
  and it equals the branch count;
- bugs and inconsistencies found and left alone;
- what was checked, and what was not (anything only a live system would show).

Keep `.metrics/` and `target/` out of the commits.

Once the PR exists, reply to the user with the PR link and the same before/after table
that is in the PR body, printed in full in the reply. Merging is theirs.

## 8. Record

Add every target and every function the run created to `~/.claude/deklonk/functions.yaml`,
the table of functions this skill has named, across all repos. Its purpose: a name that
collects entries from several repos with the same description is a candidate for a
shared library.

```yaml
go:parseDumpFlags:
  - repo: example-org/billing
    file: cmd/report/main.go
    does: parses --doc and --out for the dump command
```

- The key is `<language>:<name>`; a method carries its type (`go:Refresher.Run`).
- One entry per occurrence, each with its own `does`: one short line, written from the
  function's body. Under an existing key, append; keep keys in alphabetical order.
- `repo` is the GitHub `owner/name`; `file` is the path from the repo root, no line
  numbers.

Then tell the user, in the same reply as the PR link, about any key this run touched
that now has entries from more than one repo, or two entries whose `does` disagree.

**Gate:** every function in the PR's before/after table has an entry.
<<<<<<< HEAD

## Delegating

Steps 3, 4, 5 and 6 each run well as a fresh subagent on the strongest model the repo's
instructions allow. Brief it with the targets, the worktree path, that one step's
section and its gate, and check the gate yourself when it reports. Describe behaviour in
the brief and let the agent choose the names.
=======
>>>>>>> origin/main
