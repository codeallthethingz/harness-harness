#!/bin/sh
# Keeps the dev app running in the background: `./start.sh` starts it, `./start.sh stop` stops it.
# A supervisor restarts `cargo tauri dev` when it exits (app quit, crash) or when the app is down
# after a rebuild (failed compile, missed file change), once the sources change again.
cd "$(dirname "$0")" || exit 1
export PATH="$HOME/.cargo/bin:$PATH"
dir="${TMPDIR:-/tmp}"
log="$dir/harness-dev.log"
pidfile="$dir/harness-dev.pid"
stamp="$dir/harness-dev.down"

# Kills a process and all its descendants.
kill_tree() {
  for c in $(pgrep -P "$1"); do kill_tree "$c"; done
  kill "$1" 2>/dev/null
}

running() { [ -f "$pidfile" ] && kill -0 "$(cat "$pidfile")" 2>/dev/null; }

case "$1" in
stop)
  running || { echo "Not running."; exit 0; }
  kill "$(cat "$pidfile")"
  while running; do sleep 1; done
  echo "Stopped."
  exit 0
  ;;
supervise) ;;
"")
  if running; then echo "Already running (pid $(cat "$pidfile")); log: $log"; exit 0; fi
  nohup "$PWD/start.sh" supervise >"$log" 2>&1 </dev/null &
  echo $! >"$pidfile"
  echo "Started; log: $log"
  exit 0
  ;;
*) echo "usage: $0 [stop]" >&2; exit 2 ;;
esac

rm -f "$stamp"
dev=
trap '[ -n "$dev" ] && kill_tree "$dev"; rm -f "$pidfile"; exit 0' TERM INT

while :; do
  # Vite uses a strict port, so a leftover dev server from an earlier run would block this one.
  for p in $(lsof -ti tcp:1420 -sTCP:LISTEN); do kill_tree "$p"; done
  echo "start.sh: starting cargo tauri dev"
  cargo tauri dev &
  dev=$!
  down=0
  while kill -0 "$dev" 2>/dev/null; do
    sleep 5
    # `cargo run`, a child of `cargo tauri dev`, builds the app and then becomes it; it exits when
    # a build fails, leaving the watcher waiting for a file change it may already have missed.
    kids=$(ps -o comm= -p "$(pgrep -P "$dev" | paste -sd, -)" 2>/dev/null)
    if echo "$kids" | grep -q 'harness$'; then down=0; rm -f "$stamp"; continue; fi
    if echo "$kids" | grep -q 'cargo$'; then down=0; continue; fi
    down=$((down + 1))
    # Restart at once the first time; after that only when a source file has changed, so a broken
    # build is not compiled again and again.
    if [ "$down" -ge 2 ] && { [ ! -f "$stamp" ] ||
      [ -n "$(find src-tauri/src src-tauri/Cargo.toml -newer "$stamp" | head -1)" ]; }; then
      touch "$stamp"
      echo "start.sh: app is down, restarting cargo tauri dev"
      kill_tree "$dev"
    fi
  done
  wait "$dev" 2>/dev/null
  echo "start.sh: cargo tauri dev exited; restarting in 3 seconds"
  sleep 3
done
