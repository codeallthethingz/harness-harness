# CRAP scores

Measured on 2026-12-09 at commit `bcd6df7`.

A function's score is `complexity² × (1 − coverage)³ + complexity`: high when a function has many branches and
few of them run under a test. A file's score is the sum over its functions.

- **Rust** (`src-tauri/src/*.rs`): complexity is clippy's `cognitive_complexity` lint with the threshold set to 1.
  Clippy scores a closure apart from the function around it; the script adds what each closure has above 1 to
  that function. Coverage is the share of a function's code regions that ran in `cargo llvm-cov` (67 tests).
  Test modules are left out.
- **UI** (`src/*.ts`, `src/*.tsx`): complexity is ESLint's `complexity` rule. There are no UI tests, so coverage
  is 0 and the score is `complexity² + complexity`.
- The two complexity rules count differently, so compare a Rust file with a UI file by rank, not by the number.
- `src/styles.css` has no functions and is not scored.

## Files, ranked

| Rank | File | Summed score | Functions | Functions scoring over 30 |
|---|---|---|---|---|
| 1 | `src/App.tsx` | 44672 | 1308 | 88 |
| 2 | `src/transport.ts` | 1368 | 59 | 7 |
| 3 | `src-tauri/src/queue.rs` | 920 | 54 | 7 |
| 4 | `src-tauri/src/main.rs` | 908 | 160 | 2 |
| 5 | `src-tauri/src/git.rs` | 778 | 59 | 5 |
| 6 | `src/connlog.ts` | 752 | 23 | 5 |
| 7 | `src-tauri/src/remote.rs` | 732 | 29 | 4 |
| 8 | `src-tauri/src/sessions.rs` | 546 | 41 | 3 |
| 9 | `src-tauri/src/tools.rs` | 394 | 17 | 1 |
| 10 | `src-tauri/src/tmux.rs` | 311 | 37 | 1 |
| 11 | `src-tauri/src/update.rs` | 248 | 21 | 2 |
| 12 | `src-tauri/src/usage.rs` | 240 | 18 | 1 |
| 13 | `src-tauri/src/secrets.rs` | 222 | 13 | 1 |
| 14 | `src-tauri/src/notify.rs` | 190 | 10 | 1 |
| 15 | `src/main.tsx` | 184 | 12 | 2 |
| 16 | `src-tauri/src/db.rs` | 165 | 76 | 0 |
| 17 | `src/Offline.tsx` | 90 | 15 | 0 |
| 18 | `src-tauri/src/setup.rs` | 64 | 9 | 0 |
| 19 | `src-tauri/src/shell_path.rs` | 62 | 3 | 0 |
| 20 | `src-tauri/src/accounts.rs` | 59 | 14 | 0 |
| 21 | `src-tauri/src/push.rs` | 54 | 8 | 0 |
| 22 | `src-tauri/src/attachments.rs` | 50 | 7 | 0 |
| 23 | `src-tauri/src/terminal.rs` | 44 | 9 | 0 |
| 24 | `src-tauri/src/personas.rs` | 43 | 11 | 0 |
| 25 | `src-tauri/src/workspace.rs` | 28 | 4 | 0 |
| 26 | `src-tauri/src/files.rs` | 26 | 8 | 0 |
| 27 | `src/clipboard.ts` | 12 | 1 | 0 |
| 28 | `src/CopyIcon.tsx` | 6 | 1 | 0 |

## Clean-up order

The first eight files are the ones to clean up, one file per queue item, one at a time in rank order: `App.tsx`,
`transport.ts`, `queue.rs`, `main.rs`, `git.rs`, `connlog.ts`, `remote.rs`, `sessions.rs`. Below `sessions.rs`
the scores flatten: each file has at most two functions over 30.

## Worst functions in each file

Up to ten per file, of those scoring over 30. `(arrow function)` is an unnamed function at that line.

### `src/App.tsx`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `App` | 7425 | 100 | 0% | 10100 |
| `DiffView` | 1530 | 68 | 0% | 4692 |
| `SessionPanel` | 2756 | 51 | 0% | 2652 |
| `row` | 6496 | 48 | 0% | 2352 |
| `LogView` | 1051 | 46 | 0% | 2162 |
| `BriefView` | 6758 | 38 | 0% | 1482 |
| `PhoneWelcome` | 4729 | 36 | 0% | 1332 |
| `paneContent` | 8308 | 35 | 0% | 1260 |
| `(arrow function)` | 7267 | 32 | 0% | 1056 |
| `parseDiff` | 1434 | 27 | 0% | 756 |

### `src/transport.ts`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `(arrow function)` | 136 | 19 | 0% | 380 |
| `call` | 217 | 16 | 0% | 272 |
| `remoteInvoke` | 384 | 13 | 0% | 182 |
| `setTrouble` | 83 | 7 | 0% | 56 |
| `(arrow function)` | 183 | 7 | 0% | 56 |
| `(arrow function)` | 345 | 7 | 0% | 56 |
| `reopen` | 313 | 6 | 0% | 42 |

### `src-tauri/src/queue.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `start` | 377 | 10 | 0% | 110 |
| `start_worker` | 936 | 10 | 0% | 110 |
| `judge_step` | 1277 | 10 | 0% | 110 |
| `move_off_limits` | 1041 | 9 | 0% | 90 |
| `message` | 507 | 8 | 0% | 72 |
| `step` | 778 | 7 | 0% | 56 |
| `watch_start` | 1216 | 6 | 0% | 42 |

### `src-tauri/src/main.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `main` | 1683 | 13 | 0% | 182 |
| `health` | 462 | 8 | 0% | 72 |

### `src-tauri/src/git.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `clean_up` | 732 | 16 | 0% | 272 |
| `checks` | 117 | 10 | 0% | 110 |
| `update_open` | 671 | 8 | 0% | 72 |
| `image_link` | 339 | 6 | 0% | 42 |
| `update_and_merge` | 438 | 6 | 0% | 42 |

### `src/connlog.ts`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `summary` | 106 | 20 | 0% | 420 |
| `device` | 48 | 9 | 0% | 90 |
| `contextText` | 70 | 6 | 0% | 42 |
| `record` | 82 | 6 | 0% | 42 |
| `startLog` | 93 | 6 | 0% | 42 |

### `src-tauri/src/remote.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `run_terminal` | 647 | 17 | 0% | 306 |
| `refresh` | 231 | 10 | 0% | 110 |
| `guard` | 491 | 8 | 0% | 72 |
| `pair` | 538 | 6 | 0% | 42 |

### `src-tauri/src/sessions.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `scan_artifacts` | 496 | 11 | 0% | 132 |
| `list` | 151 | 7 | 0% | 56 |
| `transcript_log` | 382 | 6 | 10% | 32 |

### `src-tauri/src/tools.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `run` | 230 | 17 | 0% | 306 |

### `src-tauri/src/tmux.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `answer` | 93 | 9 | 0% | 90 |

### `src-tauri/src/update.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `look` | 119 | 7 | 0% | 56 |
| `start` | 97 | 6 | 0% | 42 |

### `src-tauri/src/usage.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `pull_request_tokens` | 254 | 6 | 0% | 42 |

### `src-tauri/src/secrets.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `run` | 195 | 12 | 0% | 156 |

### `src-tauri/src/notify.rs`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `check_pull_requests` | 115 | 11 | 0% | 132 |

### `src/main.tsx`

| Function | Line | Complexity | Coverage | Score |
|---|---|---|---|---|
| `(arrow function)` | 36 | 8 | 0% | 72 |
| `backdrop` | 17 | 7 | 0% | 56 |

## How to reproduce

Nothing is added to `Cargo.toml` or `package.json`. `$T` is any empty folder outside the repository.

```sh
export T=$(mktemp -d) PATH="$HOME/.cargo/bin:$PATH"

# Rust coverage
rustup component add llvm-tools
cargo install --locked --root $T/tools cargo-llvm-cov
(cd src-tauri && PATH="$T/tools/bin:$PATH" cargo llvm-cov --json --output-path $T/cov.json)

# Rust complexity
mkdir $T/clippy && echo 'cognitive-complexity-threshold = 1' > $T/clippy/clippy.toml
(cd src-tauri && CLIPPY_CONF_DIR=$T/clippy cargo clippy --all-targets --message-format=json -- \
  -A clippy::all -W clippy::cognitive_complexity > $T/clippy.json)

# UI complexity
mkdir $T/eslint && (cd $T/eslint && npm init -y && npm i eslint typescript-eslint typescript@5)
cat > $T/eslint/eslint.config.mjs <<'CONFIG'
import ts from "typescript-eslint";
export default [{ files: ["**/*.ts", "**/*.tsx"], languageOptions: { parser: ts.parser, parserOptions: { ecmaFeatures: { jsx: true } } }, rules: { complexity: ["warn", 0] } }];
CONFIG
$T/eslint/node_modules/.bin/eslint --no-config-lookup -c $T/eslint/eslint.config.mjs -f json src > $T/eslint.json

# The tables above: save the script below as $T/crap.py, then, from the repository root
python3 $T/crap.py $T/cov.json $T/clippy.json $T/eslint.json
```

```python
# Usage: python3 crap.py cov.json clippy.json eslint.json   (run from the repository root; prints markdown)
import json, re, sys, collections
cov, clippy, eslint = sys.argv[1:4]
crap = lambda c, p: c * c * (1 - p) ** 3 + c
rows = []  # (file, function, line, complexity, coverage)

# Rust complexity: clippy reports every function above 1; the rest are 1.
cx = {}
for line in open(clippy):
    m = json.loads(line)
    if m.get("reason") == "compiler-message" and (m["message"].get("code") or {}).get("code") == "clippy::cognitive_complexity":
        s = m["message"]["spans"][0]
        cx["src-tauri/" + s["file_name"], s["line_start"]] = int(re.search(r"\((\d+)/", m["message"]["message"]).group(1))
# Rust coverage: every code region of every function record, by file; a region counts as covered if any record ran it.
regions = collections.defaultdict(dict)
for f in json.load(open(cov))["data"][0]["functions"]:
    name = f["filenames"][0].split("/src-tauri/")[-1]
    if not name.startswith("src/"):
        continue  # a macro from a dependency
    for r in f["regions"]:
        if r[7] == 0 and r[5] == 0:
            k = tuple(r[:4])
            regions["src-tauri/" + name][k] = regions["src-tauri/" + name].get(k, 0) or r[4]
FN = re.compile(r'^(\s*)(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\w+)')
for path in sorted(regions):
    src = open(path).read().split("\n")
    tests = next((i for i, l in enumerate(src) if l.startswith("mod tests")), len(src))
    for i, l in enumerate(src[:tests]):
        m = FN.match(l)
        if not m:
            continue
        # A function ends at the first line that is its indentation and a closing brace (rustfmt layout).
        end = next((j for j in range(i, tests) if src[j] == m.group(1) + "}"), i)
        rs = [n for (a, _, _, _), n in regions[path].items() if i + 1 <= a <= end + 1]
        # clippy scores a closure apart from the function around it: add what each closure has above 1.
        inner = sum(n - 1 for (p, at), n in cx.items() if p == path and i + 1 < at <= end + 1)
        if rs:
            rows.append((path, m.group(2), i + 1, cx.get((path, i + 1), 1) + inner, sum(n > 0 for n in rs) / len(rs)))

# UI: no tests, so coverage is 0.
for f in json.load(open(eslint)):
    path = f["filePath"].split("/src/")[-1]
    src = open("src/" + path).read().split("\n")
    for m in f["messages"]:
        if m["ruleId"] == "complexity":
            n = re.search(r"'([^']+)'", m["message"]) or re.search(r"(?:const|let)\s+(\w+)\s*=", src[m["line"] - 1])
            rows.append(("src/" + path, n.group(1) if n else "(arrow function)", m["line"], int(re.search(r"complexity of (\d+)", m["message"]).group(1)), 0.0))

files = collections.defaultdict(list)
for r in rows:
    files[r[0]].append(r)
total = lambda rs: sum(crap(r[3], r[4]) for r in rs)
print("| Rank | File | Summed score | Functions | Functions scoring over 30 |\n|---|---|---|---|---|")
ranked = sorted(files.items(), key=lambda kv: -total(kv[1]))
for i, (path, rs) in enumerate(ranked, 1):
    print(f"| {i} | `{path}` | {total(rs):.0f} | {len(rs)} | {sum(crap(r[3], r[4]) > 30 for r in rs)} |")
for path, rs in ranked:
    worst = [r for r in sorted(rs, key=lambda r: -crap(r[3], r[4])) if crap(r[3], r[4]) > 30][:10]
    if worst:
        print(f"\n### `{path}`\n\n| Function | Line | Complexity | Coverage | Score |\n|---|---|---|---|---|")
        for r in worst:
            print(f"| `{r[1]}` | {r[2]} | {r[3]} | {r[4]:.0%} | {crap(r[3], r[4]):.0f} |")
```
