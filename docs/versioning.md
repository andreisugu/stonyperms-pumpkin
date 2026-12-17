# Versioning

`stonyperms-pumpkin`, `gate-stonyperms` and `stonyperms-java` ship as one family: one
release names the same version in all three repositories. The current version is `0.4.0`.

## `VERSION` is the source of truth

[`VERSION`](../VERSION) at the repository root holds the version and nothing else — no
prefix, no comment, one trailing newline. Everything that needs the number follows it:

| Consumer | How it follows `VERSION` |
| :--- | :--- |
| This workspace | `[workspace.package].version` in [`Cargo.toml`](../Cargo.toml), which both crates inherit through `version.workspace = true`; [`crates/stonyperms-core/tests/version.rs`](../crates/stonyperms-core/tests/version.rs) fails unless that equals the file, and unless the crates actually compiled as that number |
| Gate | `Version` in its `version.go`, which its own test keeps equal to its file |
| Java | the `releaseVersion` Gradle property, which defaults to its `VERSION`, so the jars are named after the file |

The workspace manifest is the copy a human edits by hand, and the test exists so that copy
cannot drift from the file the checker reads. `cargo build` reports that number as the
crates' version, and `release.yml` warns when a `v*` tag disagrees with it.

## Two numbers that are not this one

The **spec schema** (`spec/SPEC.md`, `schemaVersion = 1`) and Gate's **config schema**
(`CurrentConfigVersion`, `4`, in `stonyperms.toml`) are data-contract versions. They move
when the wire format or the config file changes, on their own schedule, and no build or
check compares them with `VERSION`. A `0.4.0` release still speaks schema `1`.

## Bumping

1. Edit `VERSION` in **all three** repositories in the same change set, to the same number.
2. Update the copies each build keeps: the workspace version in `Cargo.toml` here, `Version`
   in Gate's `version.go`, and nothing in Java (its default is the file).
3. Run the checker from this checkout:

   ```bash
   scripts/check-version.sh --local   # the three checkouts side by side, before pushing
   scripts/check-version.sh           # GitHub main, which is what CI runs
   ```

Remote mode reads `https://raw.githubusercontent.com/andreisugu/<repository>/main/VERSION`,
so until the bump is merged and pushed in all three it reports `not published yet` rather
than a mismatch. That is deliberate: a half-pushed bump and a wrong number are different
problems, and the script names them differently.

Both modes print all three versions and name every repository that disagrees; the `version`
job in `.github/workflows/ci.yml` runs remote mode, needs no sibling checkout and no Rust
toolchain, and fails the build while the three are apart. Cut the release tag (`v0.4.0`)
only once the three agree on `main`.

## Releases

Two channels publish from this repository, and the tag decides which one:

| Channel | Tag | Title | Assets |
| :--- | :--- | :--- | :--- |
| Versioned | `v0.4.0` | `StonyPerms Pumpkin v0.4.0` | `stonyperms-pumpkin-0.4.0.wasm`, plus `SHA256SUMS` |
| Nightly | `nightly` | `StonyPerms Pumpkin nightly` | the default and the `-sqlite` component, plus `SHA256SUMS` |

The versioned release ships the default component only, because `wasm` is the job that runs on a
tag; the SQLite-feature build needs wasi-sdk and only the nightly assembles it. If a versioned
release ever needs both, it is `release.yml` that has to learn to build the second one, not the
nightly that has to stop.

The other two repositories follow the same pattern: `stonyperms-java` publishes one jar per module,
and `gate-stonyperms` publishes a release with no asset at all because it is a Go plugin compiled
into Gate rather than installed as a file. Its
[`docs/versioning.md`](https://github.com/andreisugu/gate-stonyperms/blob/main/docs/versioning.md)
says why, and that is the one place the family deliberately differs.

### Cutting a versioned release

```bash
git tag -a v0.4.0 -m 'StonyPerms v0.4.0'
git push origin v0.4.0
```

[`release.yml`](../.github/workflows/release.yml) resolves the version from the tag (warning if
`Cargo.toml` disagrees), verifies `spec/SHA256SUMS`, runs `cargo test --workspace`, builds the
component and publishes the release. Re-running it on the same tag replaces the asset and the notes
instead of failing on the release the previous run published.

### What a release body carries

Both channels describe themselves the same way, in all three repositories: the commit and its
subject, the build time in UTC, a link to the workflow run, and a table of assets with their
SHA-256 digests. The nightly's body is written inline in [`ci.yml`](../.github/workflows/ci.yml)
and the versioned one in `release.yml`, and the two are deliberately the same shape, differing only in
the first and last paragraph. The subject is read as JSON with `jq` and printed as an argument,
never interpolated into a shell, and a `|` in it is escaped so the table survives.
