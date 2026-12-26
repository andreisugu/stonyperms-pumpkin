# Testing

Most of the suite runs with `cargo test --workspace`, and `cargo test --workspace --features
sqlite` adds the store that compiles SQLite. Two properties are not reachable from Rust at
all: that `stonyperms-gate`, the Go reference implementation, can still read what this
repository writes, which `scripts/interop-check.sh` checks; and that the component loads and
answers inside a real Pumpkin host, which `scripts/live-check.sh` checks.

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
GATE_DIR=/path/to/stonyperms-gate ./scripts/interop-check.sh --require
```

`GATE_DIR` defaults to `../stonyperms-gate` next to this repository. Go is taken from `PATH`,
or from `$HOME/go-1.26.9/bin/go`. The script builds both fixtures in a temporary directory,
builds the checker with a scratch `go.mod` that rewrites the `replace` directive to
`GATE_DIR`, and removes everything on exit, so repeated runs are safe and the worktree is
never modified.

## Skipping instead of failing

Without Go or without the checkout, the script prints what is missing and exits 0:

```text
interop-check: SKIPPED - missing the stonyperms-gate checkout at /src/stonyperms-gate
```

That keeps a Rust-only machine from being blocked by a prerequisite it does not need. A
missing directory is treated as absent even when it exists, because presence means the
directory holds a `go.mod` declaring `module github.com/andreisugu/stonyperms-gate`.

CI passes `--require`, which turns the same condition into a failure. The `interop` job in
`.github/workflows/ci.yml` clones `andreisugu/stonyperms-gate` and reads the Go version from
its `go.mod` with `actions/setup-go`, so no version is pinned twice and no secret is needed.
The job neither needs nor is needed by the build jobs: a Gate-side change fails this check
alone, and nothing it does gates a release artifact.

## The live host check

Everything above runs in Rust against fixtures. None of it proves the component loads in
Pumpkin, and a component that fails to load fails completely: no commands, no events, no
checks. `scripts/live-check.sh` boots the real host and drives its console.

A run asserts five things:

| Claim | What has to appear |
| :--- | :--- |
| The component loads | `StonyPerms Pumpkin adapter loaded`, then `Loaded stonyperms-pumpkin` |
| `/stonyperms status` is usable | `Mode: <mode> \| Server: pumpkin-live-check \| Source: <source>` |
| A known group is visible | `StonyPerms groups (2):` and the group that mode must have |
| Gate is reachable | `Gate health: ok schema 1 revision 7 write false sse true` (bridge only) |
| The SQLite store is real | `<storage_dir>/stonyperms.db` with Gate's 16 prefixed tables, schema version 1 |

The console sequence is fixed, and every line is waited for rather than slept on:

```text
stonyperms status
stonyperms health   bridge mode only, the one command that asks Gate live
stonyperms group list
stop
```

In bridge mode the groups come from `scripts/harness/mock_gate.py`, a standard-library
stand-in that serves one fixed snapshot at revision 7: groups `vip` (weight 10, display VIP)
and `default`, the track `staff`, the user `Tester`, and `vip.fly` answering true. It has no
write endpoint and no control route, so a run either sees that snapshot or fails; its
docstring lists what it does not fake. In standalone mode the store opens empty and answers
with the two groups the seed writes, `admin` (weight 100) and `default`, which is what proves
the open, seed, and read-back path ran in that store rather than in memory.

Pumpkin's console only reads a TTY, so the host is started under `script` and fed through a
FIFO. Piping commands into the binary directly does not work: the console reads nothing and
no command is ever executed.

### The two prerequisites

The host binary: the Pumpkin `0.3.1+26.4.1-26.70` release (226 MB), placed as
`.test/pumpkin` next to a `server` directory that one run of it generated. `.test/` is
gitignored, so the binary and its world never enter the repository. Without it the check
skips.

The second one is only for `--storage sqlite`: [wasi-sdk](https://github.com/WebAssembly/wasi-sdk)
35 or newer, because `rusqlite` compiles SQLite's C sources for the target. The script exports
`CC_wasm32_wasip3`, `AR_wasm32_wasip3`, and `CFLAGS_wasm32_wasip3` from `$WASI_SDK` itself,
so nothing has to be exported by hand. `--storage json` builds the pure-Rust default and needs
no C toolchain.

### Running it

```sh
./scripts/live-check.sh                                      # bridge, against the mock Gate
./scripts/live-check.sh --mode standalone --storage json
./scripts/live-check.sh --mode standalone --storage sqlite --require
```

`PUMPKIN_BIN` defaults to `.test/pumpkin` at the repository root, and falls back to the main
clone's copy when this checkout is a git worktree, so a worktree run finds the one
installation on the machine. `PUMPKIN_SERVER` defaults to `<dir of PUMPKIN_BIN>/server`, and
`WASI_SDK` to `$HOME/wasi-sdk-35`.

A run installs its own `config.toml` and its own freshly built component, so it can never
pass against a stale `.wasm`. Both files are backed up first and restored from a trap that
runs on every exit path — success, failure, Ctrl-C — and the restore is compared byte for
byte before the backup is deleted. The standalone store is written to `storage_dir =
"live-check"`, a directory of its own that is removed afterwards, so a run never reads or
writes a store an operator already has. `--keep` leaves the work directory, with the console
logs, the config used, and the store in it, and prints where it is.

### Skipping instead of failing

Without the host binary there is nothing to boot, so the script says what is missing and exits
0:

```text
live-check: SKIPPED - missing the Pumpkin host binary at /src/.test/pumpkin
  this check boots the real host, so it needs the Pumpkin release binary;
  the 226 MB binary and its generated world are not in the repository.
  Place it at .test/pumpkin, or set PUMPKIN_BIN and PUMPKIN_SERVER, then
  re-run. Pass --require to fail instead of skipping.
```

`--require` turns the same condition into exit 1, for a machine where the check is supposed to
run. A missing wasi-sdk is treated the same way when `--storage sqlite` was asked for.

### Why CI does not run it

CI cannot obtain the binary. Pumpkin's release asset is 226 MB and the server directory holds
a generated world; neither is tracked here, and a workflow that downloaded and booted a full
Minecraft server to check one command would cost more than it proves. This is a local check by
design: run it before a release, or after a change to the command tree, the config schema, or
a store. `.github/workflows/ci.yml` has no job for it and is not expected to gain one.

### What it does not prove

No client connects, so it says nothing about how a joined player's permissions are evaluated.
The config leaves SSE off, so the event stream is not exercised. The mock has no write
surface, so no write reaches Gate over HTTP. World behaviour is not touched at all. Those
belong to `spec/` and the unit tests; this check stops at "the component is alive inside the
host and answers".
