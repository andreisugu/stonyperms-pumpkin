# Changelog

All notable changes to `stonyperms-pumpkin`. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the version is the tag:
`0.4.0` on `v0.4.0`, `0.4.0-dev.N+g<sha>` after it. The three StonyPerms repositories are
released together, so a version here names the same release in
[`stonyperms-gate`](https://github.com/andreisugu/stonyperms-gate) and
[`stonyperms-java`](https://github.com/andreisugu/stonyperms-java). See
[`docs/versioning.md`](docs/versioning.md).

Entries carry no dates: the tag is the release, and `git log` has the dates.

## [0.4.0]

History begins here. The earlier history of this repository was rewritten and no reliable
record of what came before survives, so nothing above this line is reconstructed, dated or
guessed at. Everything below comes from the commits in the tree that carries this entry, and
some of it had already shipped in earlier releases before the rewrite.

### Added

- Standalone mode: a local backend that runs in-process, with the JSON store and the permission
  engine behind it, selected instead of the Gate bridge by config. One dispatch surface runs
  either mode.
- Export and import of Gate's own bundle, plain and gzipped, and a verbose recorder to go with
  it.
- SQLite standalone storage on Gate's schema, behind a `sqlite` feature, with its own component
  build so an operator can choose the store without a second plugin.
- SSE: change events streamed through the transport, polled from `/v1/events` with a bounded
  read.
- Temporary permission nodes in both modes, temporary metadata and affix values, and deletes
  that reach only the temporary entry.
- Bulk updates across users and groups, which preview by default and only apply when asked.
- Backend catalog reporting, and track assignment.
- Offline players resolved for `check` and `refresh`, reproducing Gate's own `createOffline`
  identifier so the two sides agree on the UUID.
- Fail-closed checks when a snapshot cannot be resolved, plus the `search`, `editor`, `tree` and
  `applyedits` commands.
- A read-only IPC surface other plugins on the host may call, gated by an allowlist.
- The component targets WASI 0.3, and its plugin permissions are namespaced.
- A Gate interop check that runs Gate's own Go code against what this repository writes, and a
  live check that boots a real Pumpkin host.
- A parity matrix generated from a checked source, so the claims about the two siblings and this
  adapter cannot drift from it.
- A rolling `nightly` prerelease published from a green `main` build.

### Changed

- The version is derived in `build.rs` and embedded as `stonyperms_core::VERSION`, which is what
  the component reports to Pumpkin. There is no `VERSION` file any more.
- The write node is required by default, as it is in both siblings, instead of being opt-in.
- A tagged release publishes the body the nightly already writes, instead of a second, thinner
  one.
- The `nightly` tag is moved to the commit being published, rather than staying where it was.
- The scripts in `scripts/` are linted with shellcheck, and the findings it raised are fixed.

### Removed

- The `/spb` alias and the legacy admin node are gone.

### Fixed

- Opening a database in WAL mode explains what it found, instead of the bare "unable to open
  database file" SQLite returns.
- A bulk operation records the operator who made it in its audit entry.
- The nightly job is given a repository and no longer treats a failed `gh` call as success, so a
  broken publish reports as broken.
