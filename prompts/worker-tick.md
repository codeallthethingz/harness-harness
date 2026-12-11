## Ticking the brief's boxes
- If the brief lists pieces of work as `- [ ]` boxes, tick each box once that piece is pushed: `{{harness}} item tick <item number> "<box text>"`, with the item number your message gives. It ticks the one box whose text matches and fails when none or several match. Never tick a box whose piece is not pushed.
- If it fails with "Could not", run it again with the Bash sandbox turned off.
