# Architecture

The adapter is a Pumpkin plugin compiled as a **WebAssembly component** for
`wasm32-wasip3`. It keeps Gate as the single writer and only answers permission
questions from snapshots that Gate has already evaluated.

## Components

```text
                 Pumpkin server (WASM component host)
+-----------------------------------------------------------------+
|  events                commands              scheduler           |
|  PlayerPermissionCheck /spb, /stonyperms     repeating 30s job   |
|  Event                 (admin-gated)         join +1 tick warm-up |
+--------------+---------------+---------------+-----------------+
               |               |               |
+--------------v---------------v---------------v-----------------+
|  stonyperms-pumpkin  (cdylib, this crate)                       |
|    lib.rs       plugin entry, metadata, handler registration     |
|    runtime.rs   one backend (bridge | standalone) + dispatch      |
|    events.rs    permission answers, join warm-up                 |
|    commands.rs  /spb tree                                        |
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
|  Gate proxy - gate-stonyperms scoped API v0.2                    |
|    GET  /v1/players/{uuid}?server=&world=                        |
|    POST /v1/players/batch        (up to 100 per call)            |
|    POST /v1/check                (authoritative, uncached)       |
|    GET  /v1/health, GET /v1/revision                             |
|    write tier: /v1/users, /v1/groups, /v1/tracks, ...            |
|    SSE: GET /v1/events           (parser ready, not scheduled)   |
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
5. The `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also honoured) node is registered (default: operator level 3).
6. The `/spb` + `/stonyperms` command tree is registered against that node.
7. Two event handlers are registered: `PlayerPermissionCheckEvent` (priority
   `High`, result-modifying) and `PlayerJoinEvent` (priority `Normal`).
8. A repeating task refreshes every online player: first run after 100 ticks
   (5s), then every 600 ticks (30s).

## Request and permission flow

```text
Pumpkin permission check
        |
        v
PlayerPermissionCheckEvent (priority High)
        |
        +- node == "stonyperms.bridge.admin"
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
        +- Missing / stale rejected --------> leave the event untouched
```

Two rules matter operationally:

- **Only defined nodes are overridden.** `Undefined` and cache misses fall
  through to Pumpkin's own defaults, so the adapter never invents a denial.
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
- There is no LRU bound. The cache holds one entry per online player per distinct
  context set and is not evicted except by revision replacement.

## Refresh flow

```text
scheduler (every 30s)          PlayerJoinEvent (+1 tick)        /spb refresh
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
`status.last_error`, which `/spb status` surfaces. A single successful refresh
clears it.

## Command flow

```text
/spb | /stonyperms      (root, printed help)
  status                mode, server, base URL, revision, write state,
                        cached player count, last error
  refresh               refresh_all for every online player
  refresh <player>      refresh one online player
  check <player> <perm> POST /v1/check (authoritative, bypasses the cache)
```

- The admin node gates the whole tree, so subcommands never re-check permissions.
- `/sp` is never registered: Gate keeps ownership of the admin tree.
- `check` is the only command that talks to Gate on demand; a failure returns a
  command error and does not touch the cache.
- Commands emit legacy `&`-code text through `TextComponent::from_legacy_string_with_code(..., '&')`.

## Conformance surface

`spec/` is the shared canonical specification (engine semantics, JSON layout,
SQL schema v1) copied from `gate-stonyperms`; `spec/SHA256SUMS` is verified in CI
and regenerated by `scripts/sync-spec.sh`. The adapter consumes Gate's
*evaluated* snapshots, so the resolver only needs section 3-7 behaviour, not the
mutation and storage rules in sections 8 and 10.

## Limitations

- **Standalone mode is not wired.** `Runtime::new` returns `Unsupported`; `local/`
  is being implemented by another workstream. JSON, SQLite, MariaDB/MySQL, and
  PostgreSQL backends are not reachable from the plugin.
- **No SSE subscription, only a bounded poll.** Holding a `wasi:http` response
  body open across host ticks stops this plugin's own dispatch, so
  `stonyperms-core` performs one `GET /v1/events` request per
  `api.sse_poll_seconds` and drops the body after at most 250ms
  (`BoundedSseReader`). Off unless `api.sse_enabled` is set; the 30s refresh stays
  the default path. Measured propagation is 0.55-1.1s at a 1s poll and
  2.4-2.9s at 5s, against 28-29s for polling alone (see `parity.md` gap 1).
- **`bridge.fail_closed` is not enforced.** A missing snapshot leaves Pumpkin's
  default in place rather than denying.
- **No write subcommands.** The API client implements the write tier, but no
  `/spb` subcommand calls it and no `stonyperms.bridge.write` node exists.
- **No chat or display formatting.** `chat.enabled`, `chat.format`, and
  `chat.display` are parsed but no chat handler is registered.
- **Online players only.** Checks are answered from `PlayerPermissionCheckEvent`,
  which only fires for an online player.
- **No third-party API.** There is no service handle equivalent to
  `StonyPermsBridgeAPI`.
- **Context depth.** Only `server`, `world`, and static `chat.contexts` are sent;
  there is no per-region or per-world configuration override.
- **Tick constants are hard-coded** (5s/30s job, 1 tick join delay).
