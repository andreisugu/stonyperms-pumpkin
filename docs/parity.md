# Parity with StonyPerms Java adapters

> **Generated file — do not edit by hand.** Every row below comes from
> [`parity.toml`](../parity.toml), the machine-readable claim list, and
> `cargo test -p stonyperms-core --test parity` fails when this file differs from
> what that source renders or when an evidence pointer stops resolving. Change a
> claim in `parity.toml`, then run
> `REGENERATE=1 cargo test -p stonyperms-core --test parity` to rewrite this file.

`stonyperms-pumpkin` exists so a Pumpkin backend in a StonyPerms network answers
the same questions as a Paper / Folia, Fabric / Quilt, or NeoForge backend, with
or without a Gate or Velocity proxy hub in front of it. This document is the
honest comparison, including what is **not** there yet.

Three things bound what "parity" can mean:

1. **The hub evaluates, the adapter renders.** In bridge mode both adapters receive
   snapshots that Gate or Velocity has already evaluated, so permission *semantics*
   are identical by construction. What can diverge is the host integration: which
   checks get answered, with which contexts, and how fresh the data is.
2. **Standalone mode evaluates locally.** `stonyperms-core` carries the canonical
   JSON and SQLite storage and the Gate evaluation engine, so a Pumpkin backend
   without a proxy answers from `plugins/data/stonyperms-pumpkin/data/` directly.
3. **Pumpkin is not Bukkit.** There is no Vault, no PlaceholderAPI, and no
   permission attachment mechanism. Pumpkin asks the plugin through
   `PlayerPermissionCheckEvent`, so a direct feature-for-feature port is neither
   possible nor desirable.

The comparison target is [`stonyperms-java`](https://github.com/andreisugu/stonyperms-java)
(Paper / Folia, Fabric / Quilt, and NeoForge in **bridge mode**, plus Velocity as
a proxy hub), as documented in its README.

Legend: **Yes** implemented | **Partial** works with limits | **Gap** not
implemented here | **N/A** no equivalent on Pumpkin.

## Matrix

| Capability | Pumpkin (bridge mode) | `stonyperms-java` adapters (bridge mode) | Assessment |
| :--- | :--- | :--- | :--- |
| Permission source of truth | Gate snapshots over `/v1` | Gate snapshots over `/v1` | **Yes** — identical |
| Check hook | `PlayerPermissionCheckEvent` (priority `High`, result-overriding) | Bukkit `PermissionAttachment` / `fabric-permissions-api` provider | **Yes** — adapted to the host API |
| Evaluation semantics | Snapshot-ordered resolver; spec sections 3-7 | Snapshot-ordered resolver; spec sections 3-7 | **Yes** — same ordering rules |
| Undefined nodes | Event left untouched -> Pumpkin default | Node not attached -> server default | **Yes** |
| Explicit denials (`false`) | Applied | Applied | **Yes** |
| Contexts sent | `server` from config, `world` + `dimension-type` + `gamemode` per player (refreshed on world and gamemode changes), plus static `chat.contexts` | `server` from `server-name`; Paper/Fabric/NeoForge derive `world`, `dimension-type`, and `gamemode` per player; callers pass whatever else they need | **Yes** — matches the Java adapters' per-player context set, including dimension-type (`overworld`/`the_nether`/`the_end`) and gamemode (`survival`/`creative`/`adventure`/`spectator`), and refreshes the snapshot when a world or gamemode change alters them; the catalog advertises both vocabularies |
| Context bounds | 16 entries, key <=32 chars, value <=128 bytes | Same Gate API bounds | **Yes** |
| Offline players | `check`/`refresh` resolve a stored UUID or name through the API | Fabric answers offline checks from cached snapshots | **Parity as far as the host allows, and the difference is host-side** — Pumpkin offers no offline surface at all: the only permission hook is `player-permission-check-event`, which carries a live `player` handle (`pumpkin-plugin-api/wit/event.wit:77`); `register-permission` declares nodes rather than registering a resolver (`context.wit:55`); and `context.wit` exposes no player lookup by UUID or name, so a plugin cannot even name an offline subject. Fabric answers offline checks because it has a snapshot cache and a resolver registry Pumpkin does not. `/stonyperms check` against a stored record remains the only offline path, and it is diagnostics by construction |
| Periodic refresh | 30s repeating task, per-context batching | `refresh-seconds` (30) polling | **Yes** |
| Conditional requests | `If-None-Match` / `304`, revision guard | `ETag` / `304`, revision guard | **Yes** |
| Batch snapshots | `POST /v1/players/batch`, <=100 per call, grouped by context set | Yes | **Yes** |
| Live updates (SSE) | One bounded `GET /v1/events` read per `api.sse_poll_seconds` (default 5s, off unless `api.sse_enabled`), body dropped after at most 250ms; no subscription is ever held open | `GET /v1/events` with 1s-30s backoff | **Partial, and a workaround rather than parity** — measured in the Pumpkin host: propagation 0.55-1.1s at a 1s poll and 2.4-2.9s at a 5s poll against 28-29s for the 30s polling baseline, with console commands still 4 of 4. The host bug that makes a subscription impossible is unchanged. See gap 1 |
| Join warm-up | Refresh scheduled +1 tick after join | Yes | **Yes** |
| Mid-session command-tree resync (`0x11`) | `reload-commands-for-everyone` after a refresh stores a new or changed snapshot, after a snapshot becomes usable again, after failed refreshes or interrupted SSE reads, and after context-changing config reloads (even if the following data reload fails), so root literals filtered from the spawn-time `CCommands` packet reappear without reconnecting | Paper/Folia `player.updateCommands()` and Fabric/NeoForge `sendCommands(player)` on snapshot change and on unavailable apply; Velocity and Gate re-evaluate per keystroke and need no resync call | **Yes** — Pumpkin evaluates root requirements while building the one-shot spawn packet, before the delayed join refresh lands; without the resend a fail-closed miss hides permitted roots (e.g. `/sws`) for the whole session |
| `/stonyperms` command tree | `status`, `info`, `health`, `help`, `refresh`, `check`, `reload`, `reloadconfig`, `sync`, `log`, `search`, `editor`, `tree`, `applyedits`, and the `user`/`group`/`track` trees | Same list minus `health` | **Yes** |
| `/sp` command | Registers `/stonyperms` and `/sp` in both standalone and bridge modes | Paper, Fabric, NeoForge, and Pumpkin register `/stonyperms` and `/sp` in both modes; Gate uses `/spg`/`/stonypermsgate` and Velocity uses `/spv`/`/stonypermsvelocity` | **Yes** |
| Admin permission | `stonyperms.admin` or `stonyperms-pumpkin:admin`, default operator level 3; either spelling is honored. The legacy bridge-era node (`stonyperms.bridge.admin`) is not honoured | `stonyperms.admin`, default op — the same node in Gate (`command/command.go:34`) and in the Java adapter (`plugin.yml:14`). Neither has ever accepted a `stonyperms-pumpkin:*` node; this cell previously repeated this adapter's own value | **Yes** |
| Operator break-glass | `bridge.apply_to_ops` for levels 3-4; operators also pass admin/write commands | `apply-to-ops` | **Yes** |
| Write tier | Full; bridge uses `api.write_enabled` plus a distinct write token, standalone uses `standalone.write_enabled`; mutating routes require the write tier plus the matching command/subtree node or write/admin (either spelling), with operators passing | `write.enabled` plus the matching Gate command/subtree node or `stonyperms.write` / `stonyperms.admin` | **Yes** — non-operator players need the matching command/subtree node or generic write/admin; admin implies write and operators bypass. `bridge.require_write_node = false` enables veto-only generic-write fallback without widening read access. Console exempt in all three. Standalone can be made read-only with `standalone.write_enabled = false` |
| Standalone JSON storage | `mode = "standalone"`, canonical layout, full command surface | Full JSON engine | **Yes** |
| Standalone SQL (SQLite) | `storage_type = "sqlite"` on Gate's exact 16-table schema, behind the optional `sqlite` feature | Via HikariCP | **Done** — the database file is interchangeable with Gate's in both directions: Gate's own `NewSQLStorage`/`manager.New` reads and writes a file this plugin created, and this plugin runs in the Pumpkin host against its own. Same DDL, columns and context encoding. Needs wasi-sdk at build time, and a file Gate left in WAL mode needs one `PRAGMA journal_mode=DELETE` first |
| Standalone SQL (MariaDB/MySQL, PostgreSQL) | Rejected with an explicit error | Both via HikariCP | **Gap, closed as impossible** — the component imports no `wasi:sockets` interface, so no TCP connection can exist on any host |
| Offline user creation | Store reproduces Gate's `createOffline` identifier; the console still needs an existing record, like `withOnlineAutoEnsure` | Same | **Yes** |
| Temporary records in standalone | Parent links, permission nodes, metadata, and affixes all store expiry, `unsettemp` clears temporary nodes and metadata, and a repeating task sweeps expired records every `standalone.expiry_cleanup_seconds` (default 60s) | Stored with expiry | **Yes** |
| Meta priority in standalone | Stored and used to order entries that match equally well | Stored | **Yes** |
| Editor sessions (`/stonyperms editor`, `/stonyperms applyedits`) | Bridge: live-save session through Gate or Velocity. Standalone: zero-knowledge `SP1E` `#p=...` links and short `p1_...` apply codes via `standalone.web_paste_url`, automatic `#data=sp1_...` fallback (up to 64 KiB) with clickable `[Open Web Editor] [Copy URL]` buttons, offline `sp1_`/`sp2_` codes, and `.spedit` files under `imports/` | `POST /v1/editor/sessions`, `SP1E` `#p=...` / `p1_...`, `sp1_` codes, StonyPermsWeb | **Yes** — live save through a hub in bridge mode; E2E-encrypted `SP1E` paste relay with automatic inline fallback and offline code/file apply in standalone mode |
| Tree sessions (`/stonyperms tree`) | Bridge: live session through Gate or Velocity. Standalone: zero-knowledge `SP1E` `#p=...` tree link with automatic `#data=sp1_...` fallback and optional per-player results | `POST /v1/tree/sessions` | **Yes** — live viewer through a hub in bridge mode; `SP1E` paste relay or inline portable payload in standalone mode |
| Backend catalog | `POST /v1/backends/catalog` at load: the adapter's nodes and contexts feed autocomplete and the tree viewer | Not needed (Gate knows its own state) | **Yes** |
| Track assignment (`settrack`, `cleartrack`) | Both modes: the local backend swaps track parents and moves the primary group exactly as `SetUserTrackGroup` does | Yes | **Yes** |
| Audit log (`/stonyperms log`) | `GET /v1/logs`, and the local audit trail in standalone | `/sp log`, `GET /v1/logs` | **Yes** |
| Mass update / delete (`/stonyperms bulkupdate`) | Both modes preview by default (issuing a 60s actor-bound one-time `confirm <code>` token) and write via `bulkupdate confirm <code>` or `--confirm`; standalone applies the same scopes, actions, fields, `where` operators, and counts, and a preview writes nothing. The preview is `POST /v1/bulkupdate` with `dryRun: true`, the write the same call with `dryRun: false` | `bulkupdate` previews with `dryRun: true`, then applies the same call with `dryRun: false`, and offers a 60s `confirm <code>` over it plus the same `--confirm` flag | **Yes** — full preview + actor-bound 60s `confirm <code>` + `--confirm` parity across both modes |
| Export / import | Standalone: `/stonyperms export [name]` and `/stonyperms import <name> [--replace]` write and read Gate's own `ExportBundle` — `schemaVersion`, `exportedAt`, `exportedBy`, `groups`, `tracks`, `users`, with `model/*.go` json tags — under `exports/`, as `.json` or `.json.gz`, with Gate's name rules; bridge mode has no API to call | `/sp export <file>` and `/sp import <file> [--replace]` | **Yes** — the files are interchangeable in both directions, and the direction that matters was executed: Gate's own `ImportFromFile` imported an export written here, plain and `.json.gz`, restoring groups, tracks, users, priority meta entries with contexts, and affixes with priorities. This adapter also defaults to a timestamped name where Gate requires one |
| Verbose (`/stonyperms verbose`) | A local ring buffer of resolved decisions: `record`, `stop`, `paste` (stops recording and emits a short zero-knowledge `SP1E` `/verbose#p=...` link via `standalone.web_paste_url`, falling back to `/verbose#data=sp1_...`), `show [n]`, `clear`, rendered with source and contexts, gated behind `allow_read` | Gate/Velocity recording plus the StonyPermsWeb verbose viewer | **Yes** — `verbose paste` stops recording and emits an `SP1E` `#p=...` link (or falls back to `#data=sp1_...`) that StonyPermsWeb opens in any browser, without needing a live HTTP server inside the WASI plugin |
| Chat formatting | `[chat] enabled/format/display`, prefix and suffix from the resolver | Chat + tablist formatting, nickname support | **Yes** |
| Placeholders | None | `%stonyperms_*%` (PlaceholderAPI) | **Gap** (no PAPI on Pumpkin) |
| Vault provider | None | Vault `Permission` / `Chat` | **N/A** |
| Third-party API surface | Allowlisted JSON IPC over `pumpkin:plugin/ipc@0.2.0` with separate read (`ipc.allowed_plugins`) and write (`ipc.write_plugins`) consent, both empty by default: subject reads (`check`, `snapshot`, `primaryGroup`, `groups`, `inGroup`, `prefix`, `suffix`, `meta`, `allMeta`, `fetchSnapshot`, `checkAuthoritative`), admin reads (`health`, `status`, `search`, `listUsers`, `user`, `resolveUser`, `listGroups`, `group`, `groupMembers`, `listTracks`, `track`, `logs`), and opt-in mutations across users/groups/tracks plus `bulkUpdate` and `reload` | `StonyPermsAPI`, `ServicesManager`, Fabric `StonyPermsFabricMod.api()` | **Partial** — request/response only: there is no in-process service to register into, so a caller must know the plugin id (`stonyperms-pumpkin`) and await a reply, and there is no push event (callers poll `revision`). Reads and writes require separate explicit allowlists, and network-backed ops await Gate/Velocity in bridge mode; editor/paste/export/import commands and placeholders are not exposed over IPC |
| Update events to plugins | None: a caller polls the `revision` every IPC response carries | `StonyPermsUserUpdateEvent`, `StonyPermsEvents.CHANGE_RECEIVED` | **Gap, host-blocked** — push needs the host to deliver an event another plugin wrote, and `register-event` subscribes only to the closed `pumpkin:plugin/event` union, which nothing outside the host can extend. `ipc.wit` has no subscription, no way to enumerate recipients, and no way to address anyone but a plugin id the caller already knows, so polling the revision is the only honest change signal |
| Failure policy | `fail_closed` enforced: `bridge:unavailable` is an explicit deny when set, `undefined` otherwise | `fail-closed` enforced | **Yes** |
| Credential model | Inline / file / env, read + distinct write token, 16-char floor, rotation files (up to 4 tokens per tier, next token retried on 401) | Same model, same env names (`STONYPERMS_*`) | **Yes** |

## Gaps, in the order they matter

1. **Live updates need a workaround for a host bug.** Holding a `wasi:http`
   response body open across host ticks stops this plugin's own dispatch: while
   the stream was open, `0` of `4` `/stonyperms` commands were answered, and every
   console command queued behind them was never read. The server's own commands
   still answered (`/list` in 19ms) when one was issued before the block, so what
   dies is plugin-level command and permission dispatch, not the whole tick loop
   (measured in this harness on Pumpkin `0.3.0+26.4-26.70`; the upstream issue is
   `docs/upstream/sse-stalls-tick-loop.md`). The long-lived subscription type is
   therefore gone from `stonyperms-core`.

   What ships instead is a **bounded read**: one `GET /v1/events` request per
   `api.sse_poll_seconds`, resuming with `Last-Event-ID`, keeping whatever frames
   arrive, and dropping the body after at most 250ms. Because a pending body read
   blocks the plugin's own dispatch for exactly as long as it is pending, the
   read budget is what bounds the delay a check can be made to wait:
   `/stonyperms status` answered in 0.65-0.74s under a 1s budget and 2.07-2.49s under a
   2.5s budget, so the shipped budget is 250ms (worst observed delay 196ms).

   Measured on the local harness with a mock Gate, `refresh_seconds = 30`, no
   player able to join (so the observable is the Gate revision the plugin acts
   on, which is what triggers the snapshot pull):

   | Scenario | Commands answered | Propagation |
   | :--- | :--- | :--- |
   | `sse_enabled = false`, 30s polling | 4 of 4, and 4 of 4 again 30s later | 28.11s and 29.2s over two runs (Gate's own revision poll 27.6s after the change) |
   | `sse_enabled = true`, `sse_poll_seconds = 1` | 4 of 4 and 4 of 4 | 0.55s and 1.1s over two runs |
   | `sse_enabled = true`, `sse_poll_seconds = 5` | 4 of 4 and 4 of 4 | 2.41s and 2.92s over two runs |
   | slow Gate: handshake then silence, `sse_poll_seconds = 5` | 4 of 4 and 4 of 4 | 2.91s (from the handshake revision) |
   | silent Gate: no bytes at all, `sse_poll_seconds = 1` | 4 of 4 and 4 of 4 | 27.50s (falls back to the polling cycle) |
   | control: body held open | **0 of 4** | n/a |

   So propagation is bounded by the poll period and no longer by
   `refresh_seconds`, and dispatch survives. It is still not parity with the
   Paper/Fabric bridge, which holds one subscription open: this adapter pays one
   request per poll and a subscription is not expressible on this host at all.
2. **SQLite is implemented behind a feature; the network databases stay impossible.**
   `storage_type = "sqlite"` writes Gate's relational schema — the same 16
   prefixed tables, columns, `position` ordering, and `{}`-or-JSON `contexts`
   encoding that `stonyperms-gate/storage/sql.go` and the Java `SqlLocalStorage`
   emit — so Gate and `stonyperms-java` can open the file this plugin wrote.
   The store is opened with `journal_mode=DELETE` and `locking_mode=NORMAL`
   (never WAL: WAL needs `mmap` on a `-shm` file, which a WASI guest does not
   have), which is the configuration measured in
   `docs/research/standalone-sql.md` §4a.

   It was also run in the real Pumpkin host: configured for `sqlite`, the plugin
   created a 155,648-byte database through its data preopen with all 16 Gate
   tables, `journal_mode=delete`, and `schema_meta` at version 1.

   Two limits are worth stating plainly. It lives behind the optional `sqlite`
   cargo feature because `rusqlite` with `bundled` compiles SQLite's C sources,
   which makes **wasi-sdk a build prerequisite** for that artifact; the default
   build stays pure Rust and needs no C toolchain. And the file must be opened by
   one process at a time: the `fcntl` locks `locking_mode=NORMAL` asks for are
   no-ops that report success inside a WASI guest, which is safe only because the
   plugin is a single instance in a single process.

   `mysql`, `mariadb` and `postgres` remain impossible by construction: a probe
   that calls `std::net::TcpStream::connect` compiles but the linked module
   imports **no `wasi:sockets` interface at all**, so it cannot express a socket
   on any host. Those engines would need an HTTP SQL gateway and Gate deployment
   would have to provide one.
3. **No placeholder or in-process service surface.** Pumpkin has no
   PlaceholderAPI, and there is no `ServicesManager`-style registry to publish
   into. What exists instead is IPC: `handle-ipc-message` receives the sender's
   plugin id, so a plugin that knows this one's id can read permissions and (with
   separate explicit write consent) mutate them over `pumpkin:plugin/ipc@0.2.0` —
   see `[ipc]` in [configuration.md](configuration.md). Reads require
   `ipc.allowed_plugins` and writes require `ipc.write_plugins`; both lists default
   empty and refuse every caller until they name plugins. Push events remain
   unavailable, so callers poll the `revision` in each response.

## What is genuinely at parity

- **Evaluation**: the same snapshots, resolved with Gate's own source and
  specificity ordering (`spec/SPEC.md` section 5), including wildcards, shorthand,
  `r=` regex, explicit denials, context specificity, and expiration.
- **Standalone evaluation**: `local/engine.rs` reproduces gate's inheritance
  ordering, primary-group modes, affix stacking, and metadata resolution, checked
  against the canonical fixtures in `spec/`.
- **SP1E and portable web editor and tree**: standalone mode emits zero-knowledge `SP1E` `#p=...` editor, tree, and verbose
  links (and short `p1_...` apply codes) via `standalone.web_paste_url`,
  automatically falling back to inline `#data=sp1_...` links (up to 64 KiB) and
  applying returned `p1_`/`sp1_`/`sp2_` codes (or `imports/<name>.spedit` files)
  locally; bridge mode keeps hub live save.
- **Context matching**: identical normalisation and bounds for `server`, `world`,
  and custom keys.
- **Caching semantics**: TTL from the payload, ETag revalidation, monotonic
  revision guard, stale grace window.
- **Failure policy**: `fail_closed` and `use_stale_on_error` follow
  `BridgeService.resolve` case for case, including the `bridge:unavailable` label.
- **Credential model**: same precedence rules, same environment variable names,
  same distinct-write-token requirement.
- **Command contract**: `/stonyperms` and `/sp` are registered in both modes. Admin and write
  nodes are honored in canonical dot and Pumpkin colon spellings, and
  Gate's fine-grained command nodes (info/check/search/sync/log/etc.)
  are honored for their corresponding commands.

## Verifying parity yourself

On a Pumpkin backend with a Gate or Velocity snapshot available:

```text
/stonyperms status
/stonyperms check <player> gate.command.server
/stonyperms refresh <player>
/stonyperms search <permission>
```

On a Paper / Folia, Fabric / Quilt, or NeoForge backend pointing at the same hub:

```text
/stonyperms check <player> gate.command.server
```

The `permission = value (source)` lines must match. If they do not, compare the
context sets first (`server`/`world` must name the same backend), then the cache
age — the Pumpkin adapter may simply be one refresh cycle behind.

For standalone mode, compare directly against Gate's or Velocity's `/sp` console:

```text
/stonyperms status                                  # Mode: standalone, Source: data/data
/stonyperms group list
/stonyperms group <name> permission set <node> true
/stonyperms check <uuid> <node>                     # answered by the local engine
/stonyperms log
```

## Status note

This matrix describes the code in this repository, not an intended roadmap. Gaps
listed above are open work in the `stonyperms-core` and `stonyperms-pumpkin`
crates; when one lands, update this file in the same pull request.
