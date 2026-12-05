#!/bin/sh
# Starts the app in the background and returns. Closing the window stops everything.
cd "$(dirname "$0")" || exit 1
export PATH="$HOME/.cargo/bin:$PATH"
log="${TMPDIR:-/tmp}/harness-dev.log"
nohup cargo tauri dev >"$log" 2>&1 </dev/null &
