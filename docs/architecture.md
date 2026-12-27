# Architecture

The adapter is a Pumpkin plugin compiled as a **WebAssembly component** for
`wasm32-wasip3`. It keeps Gate as the single writer and only answers permission
questions from snapshots that Gate has already evaluated.

## Components

```text
                 Pumpkin server (WASM component host)
+-----------------------------------------------------------------+
|  events                commands              scheduler           |
|  PlayerPermissionCheck /stonyperms           repeating 30s job   |
|  Event                 (admin-gated)         join +1 tick warm-up |
+--------------+---------------+---------------+-----------------+
               |               |               |
+--------------v---------------v---------------v-----------------+
|  stonyperms-pumpkin  (cdylib, this crate)                       |
|    lib.rs       plugin entry, metadata, handler registration     |
|    runtime.rs   one backend (bridge | standalone) + dispatch      |
|    events.rs    permission answers, join warm-up                 |
|    commands.rs  /stonyperms tree                                 |
|    wasi_http.rs wstd HTTP transport                              |
+--------------+--------------------------------------------------+
               |  Rust calls (rlib, same address space)
+--------------v--------------------------------------------------+
|  stonyperms-core  (rlib, platform neutral)                       |
|    model.rs     wire models, Tri, node matching (spec section 4) |
|    resolver.rs  snapshot-ordered resolution (sections 5-7)       |
|    cache.rs     revision-aware cache + stale grace               |
|    api.rs       /v1 client, ETag, batch, read and write tier     |
|    config.rs    TOML, validation, credential resolution          |
|    context.rs   normalisation, bounds, cache keys                |
|    error.rs     error taxonomy                                   |
|    local/        canonical JSON storage + Gate evaluation engine  |
|    sse.rs        /v1/events parser and reconnect policy           |
|    command_args.rs, duration.rs                                   |
+--------------+--------------------------------------------------+
               |  wasi:http/outgoing-handler
+--------------v--------------------------------------------------+
|  Gate proxy - stonyperms-gate scoped API v0.2                    |
|    GET  /v1/players/{uuid}?server=&world=                        |
|    POST /v1/players/batch        (up to 100 per call)            |
|    POST /v1/check                (authoritative, uncached)       |
|    GET  /v1/health, GET /v1/revision                             |
|    write tier: /v1/users, /v1/groups, /v1/tracks, ...            |
|    SSE: GET /v1/events           (bounded poll when sse_enabled) |
+-----------------------------------------------------------------+
```

`stonyperms-core` deliberately has no WASI or Pumpkin dependency, so `cargo test`
runs on the host with an in-memory transport.

## Startup

1. Pumpkin calls `Plugin::on_load` with a `Context`.
2. The data folder is `<pumpkin>/plugins/data/stonyperms-pumpkin/`.
3. `Config::ensure_file` writes defaults when `config.toml` is missing, then loads,
   resolves credentials, and validates.
4. `Runtime::new` builds exactly one backend: the WASI transport and API client in
   bridge mode, or `local::JsonStorage` plus `LocalEngine` under
   `[standalone] storage_dir` in standalone mode.
5. The `stonyperms-pumpkin:admin` node is registered (default: operator level 3).
6. The `/stonyperms` command tree is registered against that node (plus `/sp` as an alias in standalone mode).
7. Event handlers are registered (`PlayerPermissionCheckEvent`, `PlayerJoinEvent`, `PlayerChatEvent`, `PlayerChangeWorldEvent`, and `PlayerLeaveEvent`).
8. Repeating tasks refresh online players (every `bridge.refresh_seconds`, min 5s), optionally poll `/v1/events` when `api.sse_enabled = true`, and re-report `POST /v1/backends/catalog` every 15 minutes in bridge mode.

## Request and permission flow

```text
Pumpkin permission check
        |
        v
PlayerPermissionCheckEvent (priority High)
        |
        +- node == "stonyperms-pumpkin:admin"
        |     and bridge.apply_to_ops
        |     and player level in {3, 4}  --> result = true (break-glass)
        |
        v
contexts = chat.contexts + server=<server_name> + world=<player world>
        |
        v
SnapshotCache.lookup(uuid, cache_key(contexts))
        |
        +- Fresh  -------------------------+
        +- Stale and use_stale_on_error ---+
        |                                  v
        |                 resolver::resolve(snapshot, permission, contexts)
        |                                  |
        |                 Tri::True/False --+--> set permission_result
        |                 Tri::Undefined ------> leave the event untouched
        |
        +- Missing / stale rejected --------> if bridge.fail_closed: set false (bridge:unavailable);
                                              else leave the event untouched
```

Two rules matter operationally:

- **Fail-closed on cache miss by default.** `Tri::Undefined` from an available
  snapshot leaves Pumpkin's default intact, while a missing/expired snapshot
  denies (`false` from `bridge:unavailable`) when `bridge.fail_closed = true`
  (the default), or falls through when `bridge.fail_closed = false`.
- **Resolution is snapshot-ordered.** Gate has already sorted nodes by source and
  specificity; the resolver preserves that order, filters expired and
  context-mismatched nodes, and takes the first match per source. It does not
  re-derive inheritance.

## Cache and stale policy

Each entry is keyed by `(player UUID, context set)`, where the context key is the
sorted `key=value` pairs joined with `&` (for example `server=lobby&world=hub`).

| Field | Source |
| :--- | :--- |
| `expires_at` | store time + `max(snapshot.ttl_seconds, 5)` |
| `stale_until` | `expires_at` + `bridge.stale_grace_seconds` |
| `etag` | `ETag` response header |
| `revision` | snapshot revision, kept monotonically increasing |

- A snapshot whose revision is lower than the highest seen revision is discarded,
  so an out-of-order reply cannot roll the cache back.
- Refreshes send `If-None-Match` with the cached ETag. `304 Not Modified` renews
  the TTL without re-reading the body; `200` replaces the entry.
- Lookup results: `Fresh` (inside TTL), `Stale` (inside grace), `Missing`.
  `Stale` is served only when `use_stale_on_error = true`.
- `invalidate_user` and `invalidate_all` exist on the runtime but no command calls
  them yet; invalidation currently happens through refresh cycles.
- The cache is bounded to 4,096 entries (dropping expired entries first and then
  the oldest entries by fetch time) and cleans up entries when players leave.

## Refresh flow

```text
scheduler (every 30s)          PlayerJoinEvent (+1 tick)  /stonyperms refresh
        |                              |                            |
        v                              v                            v
refresh_all(server)        refresh_uuid(uuid, contexts)   refresh_all / refresh_player
        |                                                           |
        +- group online players by context key                      |
        +- chunk each group into 100 UUIDs                          |
        +- POST /v1/players/batch per chunk                         |
                                                                    |
              GET /v1/players/{uuid}?<contexts> with If-None-Match
                                    |
                       304 --> touch (renew TTL)
                       200 --> store (revision guard, TTL from payload)
```

The first failure in a batch cycle aborts the cycle and records
`status.last_error`, which `/stonyperms status` surfaces. A single successful
refresh clears it.

## Command flow

```text
/stonyperms             (root, printed help)
  status                mode, server, base URL, revision, write state,
                        cached player count, last error
  refresh               refresh_all for every online player
  refresh <player>      refresh one online player
  check <player> <perm> POST /v1/check (authoritative, bypasses the cache)
```

- The admin node gates the whole tree, so subcommands never re-check permissions.
- Both `/stonyperms` and `/sp` are registered in standalone and bridge modes (Gate uses `/spg` and Velocity uses `/spv` so proxy commands never shadow backends).
- `check` is the only command that talks to Gate on demand; a failure returns a
  command error and does not touch the cache.
- In standalone mode `/stonyperms editor` and `/stonyperms tree` put a portable `sp1_`
  snapshot in a static StonyPermsWeb URL; `/stonyperms applyedits <code|file <name>>`
  decodes `sp1_`/`sp2_` (or `imports/<name>.spedit`) and applies it locally.
- Commands emit legacy `&`-code text through `TextComponent::from_legacy_string_with_code(..., '&')`.

## Conformance surface

`spec/` is the shared canonical specification (engine semantics, JSON layout,
SQL schema v1) copied from `stonyperms-gate`; `spec/SHA256SUMS` is verified in CI
and regenerated by `scripts/sync-spec.sh`. The adapter consumes Gate's
*evaluated* snapshots, so the resolver only needs section 3-7 behaviour, not the
mutation and storage rules in sections 8 and 10.

## Limitations

Claims about what this adapter supports live in [`parity.toml`](../parity.toml)
and are rendered into `parity.md`. That is the only place to make one, because a
test fails when the rendered document and its source disagree. This section keeps
only structural notes about how the code is shaped.

- **Online players only.** Checks are answered from `PlayerPermissionCheckEvent`,
  which fires only for a connected player. Pumpkin's plugin API exposes no player
  lookup by UUID or name, so an offline subject cannot even be named, let alone
  answered for.
- **A held response body blocks this plugin's own dispatch.** Holding a
  `wasi:http` response body open across host ticks stops this plugin's command
  handling, so `stonyperms-core` performs one `GET /v1/events` request per
  `api.sse_poll_seconds` and drops the body after at most 250ms
  (`BoundedSseReader`). Off unless `api.sse_enabled` is set; the 30s refresh stays
  the default path. Measured propagation is 0.55-1.1s at a 1s poll and 2.4-2.9s at
  5s, against 28-29s for polling alone. The host bug is reported in
  `docs/upstream/sse-stalls-tick-loop.md`.
- **Context depth.** Only `server`, `world`, and static `chat.contexts` are sent;
  there is no per-region or per-world configuration override, in this adapter or
  in the siblings.
- **Tick constants are hard-coded** (5s/30s job, 1 tick join delay).
