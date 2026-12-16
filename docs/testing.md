# Testing

Most of the suite runs with `cargo test --workspace`, and `cargo test --workspace --features
sqlite` adds the store that compiles SQLite. One property is not reachable from Rust at all:
that `gate-stonyperms`, the Go reference implementation, can still read what this repository
writes. `scripts/interop-check.sh` is where that is checked.

## The interop check

Two interchange formats are exercised against Gate's own code:

| Format | Written by | Read back by |
| :--- | :--- | :--- |
| Export bundle (`.json` and `.json.gz`) | `crates/stonyperms-core/src/local/bundle.rs` | `manager.ImportFromFile` |
| SQLite database behind `storage_type = "sqlite"` | `crates/stonyperms-core/src/local/sqlite.rs` | `storage.NewSQLStorage` + `manager.New` |

The bytes are produced by two examples, `interop_export` and `interop_sqlite`, which both
seed the same fixture from `crates/stonyperms-core/examples/interop/fixture.rs`. `interop/`
is a separate Go module — not a workspace member, not built by `cargo build` — that links
against a checkout of Gate and prints one record per line. The script diffs that output
against the expected records below, so a wrong or missing value fails with a diff naming the
record, and an accidental change to the export format fails here rather than on a user's
server.

What is asserted, from either the bundle or the database:

- `group interop` with `weight=40` and `displayName=Interop Team`;
- its node `interop.command.use=true`;
- its static metadata `interop.rank=gold` and its prioritized metadata entry
  `interop.tier=gold priority=7` carrying the `world=lobby` context;
- its prefix at `priority=50`, value `&6[Interop&r]`;
- `group interop-vip` at `weight=90`, inheriting from `interop`;
- the track `interop-track`, whose groups come back as `interop,interop-vip`, in that order;
- the user `00000000-0000-4000-8000-0000000000a1`, `primaryGroup=interop`.

The import summary (`groups=2 tracks=1 users=1 replaced=true`) is asserted for the plain and
the gzipped bundle separately, because gzip is a distinct code path on both sides. That pair
proves the compression and Gate's decompression, not the field values; the values are checked
through the plain bundle and the database. Gate's `revision` is printed and not asserted: it
is an internal counter of the Go manager.

The check stops at reading. It does not assert how Gate *evaluates* imported permissions
beyond the stored records; that is `spec/`'s job.

## Running it locally

```sh
GATE_DIR=/path/to/gate-stonyperms ./scripts/interop-check.sh --require
```

`GATE_DIR` defaults to `../gate-stonyperms` next to this repository. Go is taken from `PATH`,
or from `$HOME/go-1.26.9/bin/go`. The script builds both fixtures in a temporary directory,
builds the checker with a scratch `go.mod` that rewrites the `replace` directive to
`GATE_DIR`, and removes everything on exit, so repeated runs are safe and the worktree is
never modified.

## Skipping instead of failing

Without Go or without the checkout, the script prints what is missing and exits 0:

```text
interop-check: SKIPPED - missing the gate-stonyperms checkout at /src/gate-stonyperms
```

That keeps a Rust-only machine from being blocked by a prerequisite it does not need. A
missing directory is treated as absent even when it exists, because presence means the
directory holds a `go.mod` declaring `module github.com/andreisugu/gate-stonyperms`.

CI passes `--require`, which turns the same condition into a failure. The `interop` job in
`.github/workflows/ci.yml` clones `andreisugu/gate-stonyperms` and reads the Go version from
its `go.mod` with `actions/setup-go`, so no version is pinned twice and no secret is needed.
The job neither needs nor is needed by the build jobs: a Gate-side change fails this check
alone, and nothing it does gates a release artifact.
