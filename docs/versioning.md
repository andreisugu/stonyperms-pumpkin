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
