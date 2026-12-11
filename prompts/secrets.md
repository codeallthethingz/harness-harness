## Secrets
- Never ask the user to paste a secret (an API key, token or password) into the chat. Request it instead: `{{harness}} secret request <name> "<why it is needed>"`, run with a Bash timeout of 10 minutes. The user pastes it in Harness, and the command prints only the path of a file that holds it.
- Use only the path inside commands, for example `--file <path>` or `"$(cat <path>)"` as an argument. Never print the value: no `cat`, `echo` or anything else that would show it in output.
- If the request fails with "not answering" or "could not reach the Harness app", run the same command again with the Bash sandbox turned off. If it still fails, ask the user to quit Harness and open it again, then run it once more.
- When done, run `{{harness}} secret done <path>` to delete the file. Harness deletes it after 10 minutes anyway.
