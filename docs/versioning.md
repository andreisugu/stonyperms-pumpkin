# Versioning

`stonyperms-pumpkin`, `stonyperms-gate` and `stonyperms-java` ship as one family: one release
names the same version in all three repositories. The tag is that number, and nothing else is:
no `VERSION` file, no manifest version to edit, no copy that can fall out of step. For example,
a release tagged `v0.5.5` reports version `0.5.5`.

## The tag is the source of truth

Every build asks git what it is:

| Checkout | Version |
| :--- | :--- |
| exactly on a tag `v0.5.5` | `0.5.5` |
| 3 commits after `v0.5.5` | `0.5.5-dev.3+gabc1234` |
| no reachable tag at all | `0.0.0-dev+gabc1234` |
| any of the above with uncommitted changes | `…-dirty` |

`abc1234` is `git rev-parse --short=7 HEAD`, the leading `v` of the tag is dropped, and the
`-dev.N` form is real semver: `dev.N` is the prerelease field and `+g<sha>` is build metadata.
The last row is the honest answer for a working copy — a tree with changes to tracked files is
not the tagged code, so it does not claim to be. Untracked files do not count.

## Cargo cannot do this, so `build.rs` does

Cargo has no way to derive a crate version from a tag: `[workspace.package].version` is a
literal, and the crates inherit it. So that literal is deliberately neutral —
`version = "0.0.0"` — and it means nothing. The number a build reports comes from
[`crates/stonyperms-core/build.rs`](../crates/stonyperms-core/build.rs), which runs
`git describe` at build time and hands the result to the compiled code as
`STONYPERMS_VERSION`:

```rust
pub const VERSION: &str = env!("STONYPERMS_VERSION");
```

[`stonyperms_core::VERSION`](../crates/stonyperms-core/src/lib.rs) is what the plugin reports
to Pumpkin, so the version an operator sees in the plugin list is the tag the component was
built from. Jar-and-manifest naming aside, this is the same scheme as the other two
repositories: [`scripts/git-version.sh`](../scripts/git-version.sh) implements the table above
for CI, and Java's `build.gradle.kts` does its own.

The build script re-runs when the commit, the tags or the index change rather than on every
source edit, so a checkout that moves to another commit is rebuilt with the right number.

[`crates/stonyperms-core/tests/version.rs`](../crates/stonyperms-core/tests/version.rs) is the
guard: it asks the same checkout with `scripts/git-version.sh` and fails when the compiled-in
number and git disagree. Two independent derivations — Rust and shell — have to agree before a
component ships.

A source tarball has no git to ask, and then the build falls back to `0.0.0-dev`. A shallow
clone cannot answer either, because `git describe` needs the tags and the history behind
`HEAD`; workflows check out with `fetch-depth: 0`, and `scripts/git-version.sh` reports a
shallow clone as an error instead of an untagged build.

## Why Gate's version is not derived this way

`stonyperms-gate` is a library compiled into someone else's Gate binary, so no linker flag of
ours reaches it: it reports the version the consumer pinned, read at runtime from the build's
own metadata, and a working copy reports `(devel)`. Its
[`docs/versioning.md`](https://github.com/andreisugu/stonyperms-gate/blob/main/docs/versioning.md)
explains why. This repository produces a file that people install, so its build can name
itself.

## What replaced checking the three `VERSION` files

Agreement used to be a file comparison. A file comparison can only be maintained by editing
three files per release, and it enforced nothing at the moment that matters. Two checks
replace it:

1. **The `version` job in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)** derives
   the version, prints it, and validates it against the version grammar on every push to
   `main`, every pull request and every `v*` tag. On a tag build it additionally asserts that
   the derived version *is* the tag's version, so a tag and the number its build reports
   cannot disagree. [`release.yml`](../.github/workflows/release.yml) makes the same assertion
   before it builds and publishes.
2. **[`scripts/check-release-parity.sh`](../scripts/check-release-parity.sh) `<tag>`** asks the
   GitHub API whether all three repositories carry that tag, and names the ones that do not.
   `--local` does the same against the sibling checkouts, without a network. This is the
   family check now, and it runs when the answer is meaningful: after the three tags are
   pushed, not from inside one repository's release workflow, because the three pushes are
   sequential and the first would fail waiting for the other two.

## Releasing

Every versioned tag must include a curated description committed at `docs/releases/vX.Y.Z.md`
with the exact heading `` ## Highlights in `vX.Y.Z` `` and at least one `###` subsection
containing a bulleted highlight (`-`, `*`, or `+` marker). The release script and workflow fail
before publishing when it is missing or malformed; commit-only notes are not accepted.

Minimal valid example:

```markdown
## Highlights in `vX.Y.Z`

### Fixes
- Describe the user-visible change here.
```

The version is not bumped; it is tagged, in all three repositories, identically:

```bash
# in each of stonyperms-pumpkin, stonyperms-java, stonyperms-gate
git tag -a v0.5.6 -m 'StonyPerms v0.5.6'
git push origin v0.5.6
```

Then verify the family agrees:

```bash
scripts/check-release-parity.sh --local v0.5.6   # before the pushes, from any of the three
scripts/check-release-parity.sh v0.5.6           # after them, against GitHub
```

A missing tag exits non-zero and names the repository. An unreachable GitHub API is skipped
with exit 0, so an offline workstation is not a failed release. Nothing is committed to change
the version, so there is no window in which two repositories announce `0.5.6` and the third
still says `0.5.5`.

## Two channels

Two channels publish from this repository, and the tag decides which one:

| Channel | Tag | Title | Assets |
| :--- | :--- | :--- | :--- |
| Versioned | `v0.5.2` | `StonyPerms Pumpkin v0.5.2` | `stonyperms-pumpkin-0.5.2.wasm`, `stonyperms-pumpkin-0.5.2-sqlite.wasm`, plus `SHA256SUMS` |
| Nightly | `nightly` | `StonyPerms Pumpkin nightly` | the default and the `-sqlite` component, plus `SHA256SUMS` |

Both channels build and smoke-test the default component and the `--features sqlite` component
(using wasi-sdk) before publishing, alongside `SHA256SUMS`.

The other two repositories follow the same pattern: `stonyperms-java` publishes one jar per
module, and `stonyperms-gate` publishes a release with no asset at all because it is a Go plugin
compiled into Gate rather than installed as a file. Its
[`docs/versioning.md`](https://github.com/andreisugu/stonyperms-gate/blob/main/docs/versioning.md)
says why, and that is the one place the family deliberately differs.

### Cutting a versioned release

```bash
git tag -a v0.5.6 -m 'StonyPerms v0.5.6'
git push origin v0.5.6
```

[`release.yml`](../.github/workflows/release.yml) asserts the tag against the derived version,
verifies `spec/SHA256SUMS`, runs `cargo test --workspace`, builds the component and publishes the
release. Re-running it on the same tag replaces the asset and the notes instead of failing on the
release the previous run published.

### What a release body carries

Both channels describe themselves the same way, in all three repositories: the commit and its
subject, the build time in UTC, a link to the workflow run, and a table of assets with their
SHA-256 digests. The nightly's body is written inline in [`ci.yml`](../.github/workflows/ci.yml)
and the versioned one in `release.yml`, and the two are deliberately the same shape, differing only in
the first and last paragraph. A versioned body also ends with a **Full changelog** link to the
compare view between the previous tag and this one, which is the change history
`--generate-notes` used to supply; a first release has no previous tag and the line is omitted
rather than left empty. The nightly's tag is a rolling name, so it has no predecessor and no
link. The subject is read as JSON with `jq` and printed as an argument, never interpolated into
a shell, and a `|` in it is escaped so the table survives.
