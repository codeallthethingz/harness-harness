# Harness

## Releases

- **Release after every merged pull request** (Will, 2026-12-06). Once a pull request is merged into
  `main` and the local `main` is up to date, tag the next patch version and push the tag:
  `git tag vX.Y.Z && git push origin vX.Y.Z`. Do not wait to be asked.
- The next version is the latest tag (`git tag --sort=-v:refname | head -1`) with its last number
  raised by one. Raise the middle or first number only when Will says so.
- When several pull requests merge close together, one release that contains all of them is enough:
  tag the newest `main` once, not one tag per pull request.
- The tag starts the "Release" workflow on GitHub, which builds the `.dmg` and publishes the release.
  Watch the run to its end and report the result. If it fails, say so with the failing step; do not
  move or delete the tag.
