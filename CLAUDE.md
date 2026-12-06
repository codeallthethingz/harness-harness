# Harness

## Releases

- **Release after every merged pull request.** Once a pull request is merged into `main` and the
  local `main` is up to date, tag the next version and push the tag:
  `git tag vX.Y.Z && git push origin vX.Y.Z`. Do not wait to be asked.
- **Choose the version by [semantic versioning](https://semver.org/)**, from the latest tag
  (`git tag --sort=-v:refname | head -1`) and what the release contains:
  - **Patch** (`0.3.11` → `0.3.12`): bug fixes, wording, styling, documentation, build and
    workflow changes; nothing a user would call a new capability.
  - **Minor** (`0.3.11` → `0.4.0`): a new feature or a visible change in how an existing one
    works. While the version is `0.y.z`, a change that breaks something users rely on (saved data
    that an older version can no longer read, a removed feature, a changed phone pairing) is
    also a minor bump; say so in the release report.
  - **Major** (`1.0.0` and later): only for a breaking change once the version is `1.0.0` or
    above. Going from `0.y.z` to `1.0.0` declares the app stable and is the owner's decision:
    ask first.
- When several pull requests merge close together, one release that contains all of them is enough:
  tag the newest `main` once, with the largest bump any of them calls for.
- The tag starts the "Release" workflow on GitHub, which builds the `.dmg` and publishes the release.
  Watch the run to its end and report the result. If it fails, say so with the failing step; do not
  move or delete the tag.
