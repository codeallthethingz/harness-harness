# Harness

## Releases

- The "Release" workflow publishes a release on every push to `main`, tagging that commit; nobody pushes a tag.
- The version comes from the commit titles since the last tag: a `feat` gives a minor bump, anything else a patch; a
  breaking change (`!` before the colon, or `BREAKING CHANGE`) gives a minor bump below `1.0.0` and fails the run above it.
