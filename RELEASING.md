# Releasing

Releases publish from GitHub Actions (`.github/workflows/release.yml`) with
crates.io Trusted Publishing. No crates.io token is stored anywhere.

## Steps

1. On a branch, set the version in `Cargo.toml` in two places: the
   `[workspace.package]` `version` and the `version` of every internal
   dependency under `[workspace.dependencies]`. Run `cargo check` so
   `Cargo.lock` follows.
2. Add a `## X.Y.Z - YYYY-MM-DD` section to `CHANGELOG.md`. Its text becomes
   the GitHub release notes.
3. Merge to `main` once CI passes.
4. Tag the merge commit and push the tag:

   ```sh
   git tag -a vX.Y.Z -m "osmic X.Y.Z"
   git push origin vX.Y.Z
   ```

The workflow then:

- checks that the tag, the workspace version and the CHANGELOG agree, and
  runs fmt, clippy, the tests, the docs and `cargo semver-checks` against
  the previous tag (a breaking change needs a minor bump while the version
  is 0.x);
- publishes every crate in dependency order, skipping crates already on
  crates.io at this version;
- creates the GitHub release with the CHANGELOG section as its notes.

If publishing fails part-way, fix the cause and re-run the failed jobs. A
re-run uses the workflow file as it was at the tag. If the fix is to the
workflow itself, merge it and start a run for the tag:

```sh
gh workflow run release.yml -f tag=vX.Y.Z
```

## Trusted Publishing setup

The publish job asks GitHub for an OIDC token and
`rust-lang/crates-io-auth-action` exchanges it for a publish token that lasts
30 minutes. crates.io only issues it if the crate trusts this repository,
workflow file and environment. Each crate is configured on its own, by an
owner of the crate.

For every published crate (`cargo metadata --no-deps --format-version 1 | jq
-r '.packages[] | select(.publish != []) | .name'`), open
`https://crates.io/crates/<name>/settings`, choose **Trusted Publishing**,
**Add**, **GitHub**, and enter:

| Field | Value |
|---|---|
| Repository owner | `Epistates` |
| Repository name | `osmic` |
| Workflow filename | `release.yml` |
| Environment | `release` |

Or, with a crates.io API token that has the `trusted-publishing` scope, run
`scripts/trusted-publishing.sh` (it reads the token from
`CRATES_IO_TOKEN`). The token can be revoked once the script has run.

The `release` environment only admits `v*` tags (repository settings,
Environments), so no other ref can obtain a publish token.

A new crate must be published once by hand (`cargo publish -p <name>`, or
`scripts/publish.sh`) before its trusted publisher can be added.
