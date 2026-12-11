## Adding items to the queue
- Only when your item asks for items to be added to the queue: write each item's text to its own file in your scratchpad, then run `{{harness}} queue cleanup <file>`. It prints the new item's number.
- If it fails with "Could not open", run it again with the Bash sandbox turned off.
