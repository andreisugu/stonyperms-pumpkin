# Standalone SQL for the Pumpkin adapter — research dossier

**What this file is.** Everything that has to be answered before `storage_type =
sqlite | mysql | mariadb | postgres` can be implemented in `stonyperms-pumpkin`,
a Rust WebAssembly plugin. It is written for a reader with web access and no
access to this machine: every fact it depends on is either stated here or quoted.

**How to use it.** All twelve are answered in §0. §5 keeps the questions and the
search strings for re-verification, §4a holds the measurements, and §8 is the
filled-in template. Each one says why it matters,
what to search, what a "yes" unlocks and what a "no" kills. Fill in the template
in §8. Cite a URL and a date for every answer — version-specific claims about
WASI decay fast, and this file will be wrong about something within a year.

**Do not restate what is already settled in §4.** Those are measured or quoted
facts about this specific host and repository, not assumptions.

---

## 0. Verdict — all twelve questions are answered

Measured on this machine unless marked "research".

| Q | Answer | How |
| :-- | :--- | :--- |
| 1 | **Yes.** wasi-sdk-35 compiles C for `wasm32-wasip3`. | measured: clang produced an object |
| 2 | **Yes.** `rusqlite --features bundled` builds *and links* for wasip3. | measured: 9.0 MB cdylib |
| 3 | **No.** `turso_core` is blocked on `getrandom` 0.3.4's wasip3 error. | measured |
| 4 | **Yes.** Random-access `std::fs` works inside the Pumpkin plugin. | measured in-plugin |
| 5 | **Yes.** `journal_mode=DELETE` + `locking_mode=NORMAL`; fcntl locks work. | measured under wasmtime 51 |
| 6 | **No.** The p3 artifact imports no `wasi:sockets`, so no network I/O. | measured: imports |
| 7 | **Postgres only.** PostgREST is a live option; no MySQL equivalent found. | research |
| 8 | **No.** No thread-spawn import; `std::thread` cannot work. | measured: imports |
| 9 | **Moot.** Approach E is dead, so TLS in-guest is irrelevant. | follows from 6, 8 |
| 10 | **Fails parity.** GlueSQL does not read or write SQLite files. | research |
| 11 | **No.** `prsqlite` and `sqlite-rs` are unfinished hobby crates. | research |
| 12 | **Yes.** Java and Go emit the same 16 `CREATE TABLE IF NOT EXISTS`. | measured locally |

**Conclusion: `storage_type = "sqlite"` is implementable, and the research question
is closed.** The route is `rusqlite` with the `bundled` feature, built against
wasi-sdk-35, with `journal_mode=DELETE` and `locking_mode=NORMAL` set on open. It
produces ordinary SQLite files, so Gate and the Java bridge can read the same
database. §4a has the measured run.

**Two constraints that follow, and that belong in any implementation plan:**

1. **wasi-sdk becomes a build prerequisite.** The `CC`/`AR`/`CFLAGS` triple in §4a
   must be supplied or the C build fails, and the SDK is a 559 MB download. That
   argues for an optional cargo feature so the default build stays pure Rust and
   CI stays cheap.
2. **`mysql`, `mariadb` and `postgres` cannot be done in this component.** Not for
   lack of a driver: the artifact cannot import a socket, so no TCP is possible on
   any host. They would need an HTTP SQL gateway that Gate deployment provides,
   and only PostgREST (Postgres) exists for that.

---

## 1. The decision this feeds

StonyPerms is a Minecraft permission system. A Go process called **Gate** is the
single source of truth and stores users, groups, tracks, and an audit log behind
`storage_type`, which today can be `json` (files), `sqlite`, `mysql`, `mariadb`,
or `postgres`.

This repository is the **PumpkinMC adapter**: a Rust plugin compiled to a
`wasm32-wasip3` component that runs inside the Pumpkin server's plugin host. It
has two modes:

- **bridge** — mirrors Gate over HTTP. Complete, shipped, no SQL involved.
- **standalone** — evaluates the canonical JSON storage in-process, with no Gate.
  Complete, shipped, and it is the mode this question is about.

The gap: standalone mode can only use JSON. Gate and the Java sibling
(`stonyperms-bridge`, HikariCP) also support SQL. Matching that means adding `sqlite`,
`mysql`, `mariadb`, and `postgres` to a component that has no sockets.

**Parity has a specific meaning here.** The value is not "the adapter can speak
SQL". It is: *the operator sets `storage_type = "sqlite"`, and Gate, the Java
bridge, and this adapter can all open the same database file.* A store that
speaks SQL but writes a file the other two cannot read is a different product
wearing the same config value, and would be rejected.

---

## 2. The system in one diagram

```
        ┌────────────────────┐        ┌───────────────────────────┐
        │  Gate (Go)         │◄──/v1──┤ Pumpkin adapter (this)    │
        │  storage_type =    │  HTTP  │  mode = bridge            │
        │  json|sqlite|      │        └───────────────────────────┘
        │  mysql|mariadb|    │
        │  postgres          │        ┌───────────────────────────┐
        │                    │   ✗    │ Pumpkin adapter (this)    │
        │  storage/sql.go    │◄──────►│  mode = standalone        │
        └────────────────────┘  none  │  wants the same SQL file  │
                                       └───────────────────────────┘
```

The adapter in standalone mode never talks to Gate. It must therefore own the
database file or connection itself — from inside a WebAssembly component.

---

## 3. The schema (verbatim, the compatibility contract)

20 statements. This is the exact DDL from `gate-stonyperms/storage/sql.go`,
`SchemaVersion = 1`. `%s` are Go `fmt` substitutions: a table prefix, a column
type (`BOOLEAN` vs `TINYINT(1)` vs `SMALLINT` depending on dialect), and a
per-dialect suffix (engine/charset for MySQL, nothing elsewhere). Any
implementation must produce a database these statements describe, byte-compatible
enough that Go's `database/sql` and Java's HikariCP can open and read it.

```sql
CREATE TABLE IF NOT EXISTS %sschema_meta (
			version INTEGER PRIMARY KEY,
			applied_at BIGINT NOT NULL
		)%s

CREATE TABLE IF NOT EXISTS %sgroups (
			name VARCHAR(64) PRIMARY KEY,
			display_name VARCHAR(255) NOT NULL DEFAULT '',
			weight INTEGER NOT NULL DEFAULT 0
		)%s

CREATE TABLE IF NOT EXISTS %sgroup_nodes (
			group_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			perm_key VARCHAR(255) NOT NULL,
			value %s NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, position),
			FOREIGN KEY (group_name) REFERENCES %sgroups(name) ON DELETE CASCADE%s
		)%s

CREATE TABLE IF NOT EXISTS %sgroup_parents (
			group_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			parent_group VARCHAR(64) NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, position),
			FOREIGN KEY (group_name) REFERENCES %sgroups(name) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %sgroup_affixes (
			group_name VARCHAR(64) NOT NULL,
			kind VARCHAR(8) NOT NULL,
			position INTEGER NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			value TEXT NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, kind, position),
			FOREIGN KEY (group_name) REFERENCES %sgroups(name) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %sgroup_meta (
			group_name VARCHAR(64) NOT NULL,
			meta_key VARCHAR(128)%s NOT NULL,
			meta_value TEXT NOT NULL,
			PRIMARY KEY (group_name, meta_key),
			FOREIGN KEY (group_name) REFERENCES %sgroups(name) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %sgroup_meta_entries (
			group_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			meta_key VARCHAR(128) NOT NULL,
			meta_value TEXT NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, position),
			FOREIGN KEY (group_name) REFERENCES %sgroups(name) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %susers (
			uuid CHAR(36) PRIMARY KEY,
			username VARCHAR(64) NOT NULL DEFAULT '',
			primary_group VARCHAR(64) NOT NULL DEFAULT 'default'%s
		)%s

CREATE TABLE IF NOT EXISTS %suser_nodes (
			user_uuid CHAR(36) NOT NULL,
			position INTEGER NOT NULL,
			perm_key VARCHAR(255) NOT NULL,
			value %s NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, position),
			FOREIGN KEY (user_uuid) REFERENCES %susers(uuid) ON DELETE CASCADE%s
		)%s

CREATE TABLE IF NOT EXISTS %suser_parents (
			user_uuid CHAR(36) NOT NULL,
			position INTEGER NOT NULL,
			parent_group VARCHAR(64) NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, position),
			FOREIGN KEY (user_uuid) REFERENCES %susers(uuid) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %suser_affixes (
			user_uuid CHAR(36) NOT NULL,
			kind VARCHAR(8) NOT NULL,
			position INTEGER NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			value TEXT NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, kind, position),
			FOREIGN KEY (user_uuid) REFERENCES %susers(uuid) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %suser_meta (
			user_uuid CHAR(36) NOT NULL,
			meta_key VARCHAR(128)%s NOT NULL,
			meta_value TEXT NOT NULL,
			PRIMARY KEY (user_uuid, meta_key),
			FOREIGN KEY (user_uuid) REFERENCES %susers(uuid) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %suser_meta_entries (
			user_uuid CHAR(36) NOT NULL,
			position INTEGER NOT NULL,
			meta_key VARCHAR(128) NOT NULL,
			meta_value TEXT NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, position),
			FOREIGN KEY (user_uuid) REFERENCES %susers(uuid) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %stracks (
			name VARCHAR(64) PRIMARY KEY
		)%s

CREATE TABLE IF NOT EXISTS %strack_groups (
			track_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			group_name VARCHAR(64) NOT NULL,
			PRIMARY KEY (track_name, position),
			FOREIGN KEY (track_name) REFERENCES %stracks(name) ON DELETE CASCADE
		)%s

CREATE TABLE IF NOT EXISTS %slogs (
			id %s,
			timestamp BIGINT NOT NULL,
			actor VARCHAR(128) NOT NULL,
			target_type VARCHAR(32) NOT NULL,
			target VARCHAR(128) NOT NULL,
			action TEXT NOT NULL%s
		)%s

CREATE INDEX IF NOT EXISTS idx_%sgroup_nodes_key ON %sgroup_nodes (perm_key)

CREATE INDEX IF NOT EXISTS idx_%suser_nodes_key ON %suser_nodes (perm_key)

CREATE INDEX IF NOT EXISTS idx_%susers_username ON %susers (username)

CREATE INDEX IF NOT EXISTS idx_%slogs_ts_id ON %slogs (timestamp, id)
```

---

## 4. Fixed facts (measured or quoted — do not re-litigate)

| Fact | Value | Source |
| :--- | :--- | :--- |
| Plugin language / target | Rust, `wasm32-wasip3` | `rust-toolchain.toml`, `Cargo.toml` |
| Toolchain pinned | Rust `1.100.1` | `rust-toolchain.toml` |
| Host | Pumpkin server, wasmtime, **WASI 0.3 / component model (p3)** | `docs/architecture.md`, `pumpkin-plugin-api 0.3.0` |
| Permissions the plugin declares | `http.outbound`, `fs.read.data`, `fs.write.data` | `crates/stonyperms-pumpkin/src/lib.rs` |
| Sockets available to the plugin | **None granted**; the host cannot be changed | measured, above |
| Filesystem use today | whole-file read/write of JSON via `std::fs` — **no seek has ever been proven** | `local/storage.rs` |
| Gate's SQL drivers | `modernc.org/sqlite` (**pure Go, no cgo**), `go-sql-driver/mysql`, `jackc/pgx/v5` | `storage/sql.go` imports |
| Schema version | `1` | `storage/sql.go` |
| HTTP from the component | works, including streaming response bodies | `wasi_http.rs`, live tests |

**One hard-won host measurement, because it constrains any async design:**

> A scheduled task that *sleeps* for 20 seconds is harmless — commands still
> answer. A scheduled task that holds a **`wasi:http` response body open** kills
> command dispatch entirely, even for a single connection whose window is capped
> at 20 seconds. 0 of 4 commands answered with one held-open stream.

So this host tolerates suspended tasks but not long-lived body reads. Any design
that assumes "just use async I/O, it will yield" is wrong here.

---

## 4a. Spike result — Approach A is blocked (2026-12-16)

The verdict's cheapest experiment was run: a throwaway crate with
`cargo add turso_core` (resolved **0.8.4**, 214 packages) built for
`wasm32-wasip3` on Rust 1.100.1.

**It does not compile.** Verbatim:

```
error: Unknown version of WASI (only previews 1 and 2 are supported) or Rust version older than 1.80 was used
   --> .../getrandom-0.3.4/src/backends.rs:164:17
    |
164 | /                 compile_error!(
165 | |                     "Unknown version of WASI (only previews 1 and 2 are supported) \
```

`turso_core` pulls three `getrandom` versions (0.2.17, 0.3.4, 0.4.4). The failure
is inside **0.3.4**, which hard-errors on `wasm32-wasip3` rather than selecting a
backend.

Workarounds tried, both failed:

- `getrandom@0.4 --features custom` — 0.4 accepts it, 0.3.4 still fails.
- `getrandom@0.3 --features custom` — 0.3.4 still fails: the `compile_error!` sits
  in backend selection ahead of the `custom` branch, so the feature cannot rescue
  it.

**What would unblock A:** a pinned fork or `[patch.crates-io]` entry for
`getrandom 0.3.4` that removes the `compile_error!` and adds a `wasi:random`
backend, or an upstream release supporting preview 3. Neither exists today as far
as this spike can tell. Note this is *our* measurement, not a claim about Turso's
roadmap — re-check before writing it off permanently.

**Q4 answered here too (2026-12-16), and positively.** A temporary probe inside the
plugin exercised `std::fs` through Pumpkin's preopens on `wasm32-wasip3`:

```
open=ok write=ok flush=ok seek=ok read=ok readbuf=[5, 6, 7] set_len=ok sync=ok len=Some(3) remove=ok
```

Seek to offset 4 returned the bytes written there, `set_len(3)` truncated the
file, `sync_all` succeeded, `remove` cleaned up. So **random-access file I/O is
available**, which is the assumption both SQLite approaches rest on. A custom
SQLite VFS is therefore viable in principle; only the engine is missing.

**Q12 answered from the local Java sources.** `stonyperms-bridge`'s
`SqlLocalStorage.java` and Gate's `storage/sql.go` both emit **16**
`CREATE TABLE IF NOT EXISTS` statements, with the same base table names
(`groups`, `group_nodes`, `group_parents`, `group_meta`, `group_meta_entries`,
`group_affixes`, `users`, `user_*`, `tracks`, `track_groups`, `logs`,
`schema_meta`), the same `prefix + name` scheme, and identical columns where
spot-checked. The three-way contract is real.

**Q1 and Q2 answered locally: approach B compiles.** Measured, not reported:

- **wasi-sdk-35** (installed at `~/wasi-sdk-35`, 559 MB extracted) compiles C for
  `wasm32-wasip3`: `clang --target=wasm32-wasip3` produced a 484-byte object.
- `rusqlite` with `--features bundled` builds for `wasm32-wasip3`. It produced
  `libsqlite3.a` (4.5 MB) and compiled a crate calling
  `Connection::open_in_memory()`.

The recipe, as environment variables or `~/.cargo/config.toml`:

```
CC_wasm32_wasip3=$HOME/wasi-sdk-35/bin/clang
AR_wasm32_wasip3=$HOME/wasi-sdk-35/bin/llvm-ar
CFLAGS_wasm32_wasip3="--sysroot=$HOME/wasi-sdk-35/share/wasi-sysroot"
```

Note that `wasm32-wasip3` is not in rustup's default target list; it needs an
explicit `rustup target add wasm32-wasip3`.

**Linking is now proven too (2026-12-16).** A `crate-type = ["cdylib"]` crate with
`rusqlite --features bundled` and a `#[unsafe(no_mangle)]` export calling
`Connection::open_in_memory()`, `execute_batch` and `query_row` linked cleanly to
a 9.0 MB `sq_spike.wasm`. So no unresolved WASI symbol blocks SQLite at build
time, and `fcntl`/`F_SETLK` do exist in wasi-libc's headers (`fcntl.h:37`,
`__header_fcntl.h:53`), which is why the unix VFS compiles at all.

**Runtime behaviour is now proven outside Pumpkin**
(2026-12-16). A release-mode `bin` probe (`rusqlite` 0.44 bundled, 2.0 MB
component) was run under **wasmtime 51.0.1** with `/tmp/sqdata` preopened at
`/data`, and it produced:

```
open=ok
journal_mode=ok delete
locking_mode=ok normal
temp_store=ok set
ddl=ok 1
insert=ok 1
select=ok version=1,written=2026-12-16 21:11:25
second_conn=ok rows=2
RESULT=PASS
```

So, on `wasm32-wasip3`:

- SQLite creates and writes a **real 12,288-byte database file** on the host.
- `journal_mode=DELETE` is accepted, so the rollback journal works and WAL is
  never needed — important, because WAL would require `mmap` on a `-shm` file.
- `locking_mode=NORMAL` works, which means **wasi-libc's `fcntl` locks are
  functional**, not stubs. A second connection in the same process opens the
  same database successfully (`second_conn=ok rows=2`).
- Data **persists across process runs**: a later run read the row a previous run
  had written.

Two things the probe corrected along the way:

- `locking_mode=EXCLUSIVE` makes a second connection fail with `database is
  locked`. That is correct SQLite semantics, not a WASI defect, but it means a
  backend must either use `NORMAL` or hold exactly one connection. `NORMAL` is
  the better default, and it works.
- `PRAGMA temp_store=MEMORY` is a setter and returns no rows; query it with
  `execute_batch`, not `query_row`.

**Version note for reproducing**: wasmtime **35 does not work** — its prebuilt
binary reports "support for component-model-async was disabled at
compile-time", so it cannot run a p3 component at all. Use 51.0.1 or newer. Even
then, a p3 module needs `-W component-model-async=y -W
component-model-async-builtins=y -W component-model-async-stackful=y -W
stack-switching=y` on older 5x builds; 51 accepted the component directly.

**Pumpkin's own preopens are now verified too (2026-12-16).** The plugin was built
with `--features sqlite`, configured with `storage_type = "sqlite"` and
`table_prefix = "stonyperms_"`, and booted in the real Pumpkin host (which runs
wasmtime 51.0.1). On load it created a **155,648-byte `stonyperms.db`** inside its
`fs.write.data` preopen, containing:

- all **16** Gate tables under the prefix (plus SQLite's own `sqlite_sequence`);
- `PRAGMA journal_mode` reporting `delete`, as required — no WAL, no `-shm`;
- `schema_meta` holding version 1 and a creation timestamp;
- the default groups seeded (`admin` weight 100, `default` weight 0).

So the whole chain is measured end to end: C toolchain, build, link, runtime
file I/O and locking, and now the actual plugin host.

**And Gate's own code reads the file (2026-12-16).** With Go 1.26.9 installed,
`gate-stonyperms`'s own `storage.NewSQLStorage` plus `manager.New` were pointed at
the database the plugin had written, using `TablePrefix: "stonyperms_"`:

```
revision=2 groups=2
  group admin      weight=100  display="&cAdmin"
  group default    weight=0    display="&7Member"
users=0 total=0
```

Gate then wrote `gatevip` (weight 42, `&6Gate VIP`) and a user `GateMadeUser`
through that same handle, proving the file is interchangeable in both directions
rather than merely readable. This closes the "no real Gate round trip" gap.

**One interoperability trap, found this way, now handled.** Gate's Go backend
leaves SQLite in **WAL** mode. A WAL database cannot be opened in a WASI guest at
all — SQLite reaches the `-shm` index through `mmap` — and the failure surfaced as
`unable to open database file`, which reads like a permissions problem. The store
now reads header bytes 18 and 19 when the pragmas fail and names WAL and the
remedy. An existing Gate file needs one `PRAGMA journal_mode=DELETE` before the
plugin can use it.

**Q6 and Q8 answered locally, and the answers are structural.** Probes built for
`wasm32-wasip3` show that `std::net::TcpStream::connect` and
`std::thread::spawn` both *compile*, but the linked artifact contains **no
`wasi:sockets` import** and **no thread-spawn import** — its only imports are
the two clock interfaces (`wasi:clocks/monotonic-clock`,
`wasi:clocks/system-clock`). So the network and thread APIs are stubs that cannot
work regardless of host configuration. This upgrades Q6 from "Pumpkin documents
no sockets" to "the artifact cannot express a socket", which kills approach E
outright and makes D the only route to `mysql`/`mariadb`/`postgres`.

---

## 5. The twelve questions

Each: **why**, **search**, **yes unlocks**, **no kills**, **how to confirm**.
Answer them in order; Q1–Q5 decide SQLite, Q6–Q9 decide the network databases,
Q10–Q12 are the fallbacks.

### Q1. Can C be compiled to `wasm32-wasip3` today?

- **Why** — `rusqlite` with the `bundled` feature compiles SQLite's C source via
  the `cc` crate. If a `wasm32-wasip3` C toolchain exists, this is the only route
  to *genuine* SQLite semantics.
- **Search** — `wasi-sdk wasm32-wasip3 support`, `wasi-sdk release notes
  component model p3`, `clang target wasm32-wasip3`, `rust cc crate
  wasm32-wasip3`.
- **Yes unlocks** — `rusqlite` bundled, and by extension every C library
  (`sqlite3`, maybe `libsql`).
- **No kills** — Q2 outright. Everything C-based is then off the table.
- **Confirm** — a wasi-sdk release note naming `wasip3`, plus the exact `cc`
  crate version that passes `--target=wasm32-wasip3` to clang.

### Q2. Does `rusqlite --features bundled` build for `wasm32-wasip3`?

- **Why** — even with a toolchain, SQLite needs `fcntl`, `getpid`, `usleep`,
  `localtime` and friends from wasi-libc. Missing symbols fail at link time.
- **Search** — `rusqlite wasm32-wasi`, `sqlite3 wasm wasi build error`,
  `SQLITE_OS_OTHER`, `sqlite vfs wasm custom`.
- **Yes unlocks** — full SQLite, including WAL if mmap works.
- **No kills** — the C route; fall back to Q3.
- **Confirm** — a public CI log or issue showing a successful
  `cargo build --target wasm32-wasip3` for `rusqlite` with `bundled`.

### Q3. Turso / limbo (`turso_core`, formerly `limbo`): does it build for wasm, and can it open a normal SQLite file?

- **Why** — Turso is a pure-Rust SQLite rewrite. Gate uses the *pure-Go* SQLite
  (`modernc.org/sqlite`) for the same reason: no cgo. A pure-Rust equivalent is
  the symmetrical answer, and it reads/writes ordinary SQLite files.
- **Search** — `turso_core crate`, `limbo rust sqlite rewrite`, `turso wasm
  wasm32 target`, `turso core file backend`, `turso sqlite file compatibility`.
- **Yes unlocks** — `storage_type = "sqlite"` with real file compatibility, no C
  toolchain, plausibly small enough for a component.
- **No kills** — the elegant route; leaves Q1/Q2 or the fallbacks.
- **Confirm** — the crate's docs naming supported targets and storage backends,
  ideally a `wasm32` build in their CI. Distrust blog posts; the project renamed
  once already.

### Q4. On `wasm32-wasip3`, does Rust `std::fs::File` support `Seek`, `set_len`, `sync_all`, and reading a file that is open for writing?

- **Why** — every SQLite VFS needs random access. This repository has only ever
  written whole JSON files, so this is unproven for us.
- **Search** — `rust std fs wasm32-wasip3 Seek`, `wasi:filesystem seek wasip3`,
  `wasmtime preopen directory p3`.
- **Yes unlocks** — a custom VFS is writable, which is what Turso or a hand-rolled
  store needs.
- **No kills** — every file-based engine; only a network database could work.
- **Confirm** — `std` docs or a WASI spec section, plus a Pumpkin preopen note.

### Q5. Can SQLite run without `fcntl` locks and without `mmap`?

- **Why** — SQLite's default unix VFS uses POSIX advisory locks, and WAL needs
  shared memory. WASI has neither.
- **Search** — `sqlite locking_mode EXCLUSIVE`, `sqlite journal_mode DELETE vs
  WAL`, `sqlite custom vfs single process`, `sqlite without fcntl`.
- **Yes unlocks** — a single-process database is acceptable: one plugin owns the
  file. Rollback journal, `locking_mode=EXCLUSIVE`.
- **No kills** — SQLite is then unusable even if it compiles.
- **Confirm** — SQLite's own docs on `locking_mode` and which VFS calls are
  optional.

### Q6. Does the Pumpkin plugin host grant `wasi:sockets` (or any TCP), and is it configurable?

- **Why** — decides whether `mysql`/`mariadb`/`postgres` are conceivable at all.
- **Search** — `pumpkin mc plugin api sockets`, `pumpkin plugin permissions
  http.outbound`, `wasmtime wasi:sockets component`, `wasi 0.3 sockets tcp`.
- **Yes unlocks** — a direct driver becomes thinkable (still needs Q8, Q9).
- **No kills** — every direct network database; only a gateway (Q7) remains.
- **Confirm** — Pumpkin's plugin permission list or `pumpkin-plugin-api` docs
  naming a socket capability. Our plugin declares three permissions and none is
  a socket one.

### Q7. Is there an HTTP-to-Postgres/MySQL gateway that a component could call with plain `http.outbound`?

- **Why** — if sockets are unavailable, the only way to reach a database is a
  sidecar the operator runs on the host, speaking HTTP.
- **Search** — `postgres http api gateway`, `mysql rest gateway`, `postgrest`,
  `sql-over-http proxy`, `libsql http protocol`, `dolt sql server http`.
- **Yes unlocks** — `mysql`/`mariadb`/`postgres` via `http.outbound`, at the cost
  of an extra process and a config knob for its URL.
- **No kills** — those three stay unimplemented; document why.
- **Confirm** — a maintained project with a documented HTTP request/response
  shape and auth, not an abandoned wrapper.

### Q8. Do async database crates (`sqlx`, `tokio-postgres`, `mysql_async`) work on `wasm32-wasip3`?

- **Why** — they assume a reactor (epoll/kqueue/io_uring) and, usually, threads.
  WASI p3 has neither in the way tokio expects.
- **Search** — `sqlx wasm32 wasi`, `tokio wasm32-wasip3 support`, `tokio
  reactor wasi`, `blocking postgres client rust no threads`.
- **Yes unlocks** — reuse an existing driver over Q6 sockets.
- **No kills** — a hand-written protocol client over `wasi:sockets`, which is a
  large project.
- **Confirm** — a tokio issue or doc statement about `wasm32-wasip3`, not a
  `wasm32-unknown-unknown` browser note (different world).

### Q9. Does TLS work in a `wasm32-wasip3` component (rustls + pure-Rust crypto)?

- **Why** — managed MySQL/Postgres almost always require TLS; `ring` and
  `aws-lc` are C/asm, `RustCrypto` is pure Rust.
- **Search** — `rustls wasm32-wasip3`, `rustls rustcrypto backend`, `ring wasm32
  wasi support`.
- **Yes unlocks** — encrypted connections to a remote database.
- **No kills** — plaintext only, which is unacceptable for a remote database.
- **Confirm** — `rustls` docs on target support plus a pure-Rust provider.

### Q10. Does `gluesql` build for `wasm32-wasip3`, and does its dialect parse the DDL in §3?

- **Why** — a pure-Rust SQL engine with pluggable storage. It would give SQL
  *syntax* without SQLite *files*.
- **Search** — `gluesql wasm`, `gluesql storage backends`, `gluesql sql support`.
- **Yes unlocks** — an SQL-shaped local store. **Not parity** — see §3: a file
  Gate cannot open fails the actual requirement. Only interesting as a
  `storage_type = "json-sql"` experiment, which nobody asked for.
- **No kills** — nothing important; this is the weakest branch.
- **Confirm** — their docs on supported SQL surface, especially `FOREIGN KEY`
  and `VARCHAR(n)`.

### Q11. Are there other embedded engines that write genuine SQLite files?

- **Why** — widen the Q3 net: `libsql` (Turso's server flavour), `sqld`, `dqlite`,
  `sqlite3-worker`, `duckdb`'s SQLite extension direction.
- **Search** — `libsql embedded rust`, `rust crate write sqlite file pure rust`,
  `sqlite file format library rust`.
- **Yes unlocks** — a second candidate for the same goal.
- **No kills** — nothing; a survey question.
- **Confirm** — crate + a statement that files are interoperable with SQLite
  itself, not just "SQLite-compatible SQL".

### Q12. What does the Java bridge actually accept for SQL, and does it share Gate's schema exactly?

- **Why** — if the three implementations must open one database, the schema is a
  three-way contract, not a two-way one. `stonyperms-bridge` uses HikariCP.
- **Search** — `HikariCP sqlite support`, `stonyperms-bridge storage sql`
  (likely nothing public — this may only be answerable from the repo).
- **Yes unlocks** — confidence that "sqlite file compatibility" is the right
  target at all.
- **No kills** — nothing.
- **Confirm** — the Java project's storage classes. This one is probably
  unanswerable externally; mark it **Missing** rather than guessing.

---

## 6. Candidate approaches and what each proves

| # | Approach | Crates / versions to check | storage_type served | File-compatible with Gate? | Dies if |
| :-- | :--- | :--- | :--- | :--- | :--- |
| A | Turso / limbo in-process | `turso_core` 0.8.4 | `sqlite` | yes, if it writes standard files | **confirmed blocked**: getrandom 0.3.4 hard-errors on wasip3 (2026-12-16) |
| C | Custom VFS over our own btree | own code | `sqlite` | yes, if the format is exact | **viable now** that Q4 proved random access; months of work |
| B | `rusqlite` bundled | `rusqlite` + `cc`, wasi-sdk-35 | `sqlite` | yes | **compiles** (Q1, Q2 pass); dies only if linking or the no-fcntl runtime fails |
| C | Custom VFS on a pure-Rust engine | `sqlite3-parser` + own btree — unrealistic | — | — | out of scope |
| D | HTTP SQL gateway sidecar | gateway project + our `http.outbound` | `mysql`, `mariadb`, `postgres` | yes (gateway talks real protocol) | Q7 fails |
| E | Direct driver over `wasi:sockets` | `sqlx` / `tokio-postgres` / `mysql_async` | all three | yes | Q6, Q8 or Q9 fails |
| F | `gluesql` + JSON files under an SQL skin | `gluesql` | none honestly | **no** | always — not parity |
| G | Defer SQL entirely | — | — | — | never fails; just stays a gap |

Revised ranking after the spikes: **B** (rusqlite + wasi-sdk-35, now compiling;
one runtime experiment from done), then **D** (PostgREST for postgres only), then
**A** if someone pins a fork of `getrandom 0.3.4`, then **E** (dead: no sockets,
no tokio), with **G** as the honest default and **F** only if someone explicitly
wants a SQL-flavoured local store that Gate cannot read.

Must-do before B becomes a plan rather than a spike: add the three `CC`/`AR`/
`CFLAGS` entries to the workspace's `config.toml` as a `[target.wasm32-wasip3]`
block, or CI cannot reproduce the build. wasi-sdk is a 559 MB dependency, so the
build docs need it named as a prerequisite alongside the Rust target.

---

## 7. Out of scope — do not spend answers on these

- Changing the Pumpkin host or its permission set. Fixed constraint.
- Replacing the JSON backend. It ships and it works; SQL is additive.
- "Just run a real database server on the same machine" — that is what bridge
  mode already is; standalone mode exists for servers with no Gate.
- Pulling SQLite through a browser-oriented crate (`sqlite-wasm-rs`,
  `wasm-bindgen` wrappers). They target `wasm32-unknown-unknown` with JS glue,
  not a WASI component.

---

## 8. Answer template

Copy this and fill it in. One row per question.

| Q | Finding (one or two sentences) | Source URL + date | Confidence | Design impact |
| :-- | :--- | :--- | :--- | :--- |
| 1 | | | high / medium / low | |
| 2 | | | | |
| 3 | | | | |
| 4 | | | | |
| 5 | | | | |
| 6 | | | | |
| 7 | | | | |
| 8 | | | | |
| 9 | | | | |
| 10 | | | | |
| 11 | | | | |
| 12 | | | | |

Then one paragraph: **which approach survives**, **what it rests on**, and **the
single cheapest experiment** that would falsify it. That last one is what will
actually be run — for approach A it is a throwaway branch with
`cargo add turso_core` and `cargo build --target wasm32-wasip3`.

---

## 9. Ready-made search queries

```
wasi-sdk wasm32-wasip3 release
clang --target=wasm32-wasip3 support
rust cc crate wasm32-wasip3
rusqlite bundled wasm32-wasi
sqlite custom vfs wasm no fcntl
sqlite locking_mode EXCLUSIVE single process
turso_core crate wasm
limbo sqlite rust wasm32
turso sqlite file compatibility
wasi:filesystem seek wasm32-wasip3 rust std
rust std File seek wasm32-wasip3
wasi:sockets wasm32-wasip3 wasmtime
pumpkin mc plugin api permissions sockets
rustls wasm32-wasip3 rustcrypto
sqlx wasm32-wasip3 tokio reactor
postgres http api gateway self hosted
postgrest vs mysql rest gateway
gluesql wasm storage backends
```

---

## 10. What "done" looks like

The dossier is finished when every row in §8 has a source, and one of these is
true:

1. **A or B holds** — a spike branch builds for `wasm32-wasip3`, opens a database
   written by Gate's DDL, and reads one row. Then `storage_type = "sqlite"` is
   implemented and documented.
2. **D holds** — a gateway is chosen, its HTTP shape documented in
   `docs/configuration.md`, and the three network backends are implemented
   against it.
3. **None hold** — §3 of `docs/parity.md` gains a paragraph naming the missing
   primitive and the question that proved it. That is a legitimate outcome and
   better than a store wearing the wrong name.
