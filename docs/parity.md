# Parity with the Paper / Fabric bridge

`stonyperms-pumpkin` exists so a Pumpkin backend in a StonyPerms network answers
the same questions as a Paper or Fabric backend, with or without a Gate proxy in
front of it. This document is the honest comparison, including what is **not**
there yet.

Three things bound what "parity" can mean:

1. **Gate evaluates, the adapter renders.** In bridge mode both adapters receive
   snapshots that Gate has already evaluated, so permission *semantics* are
   identical by construction. What can diverge is the host integration: which
   checks get answered, with which contexts, and how fresh the data is.
2. **Standalone mode evaluates locally.** `stonyperms-core` carries the canonical
   JSON storage and the Gate evaluation engine, so a Pumpkin backend without a
   proxy answers from `plugins/data/stonyperms-pumpkin/data/` directly.
3. **Pumpkin is not Bukkit.** There is no Vault, no PlaceholderAPI, and no
   permission attachment mechanism. Pumpkin asks the plugin through
   `PlayerPermissionCheckEvent`, so a direct feature-for-feature port is neither
   possible nor desirable.

The comparison target is [`stonyperms-bridge`](https://github.com/andreisugu/stonyperms-bridge)
in **bridge mode**, as documented in its README.

Legend: **Yes** implemented | **Partial** works with limits | **Gap** not
implemented here | **N/A** no equivalent on Pumpkin.

## Matrix

| Capability | Pumpkin (bridge mode) | Paper / Fabric bridge (bridge mode) | Assessment |
| :--- | :--- | :--- | :--- |
| Permission source of truth | Gate snapshots over `/v1` | Gate snapshots over `/v1` | **Yes** — identical |
| Check hook | `PlayerPermissionCheckEvent` (priority `High`, result-overriding) | Bukkit `PermissionAttachment` / `fabric-permissions-api` provider | **Yes** — adapted to the host API |
| Evaluation semantics | Snapshot-ordered resolver; spec sections 3-7 | Snapshot-ordered resolver; spec sections 3-7 | **Yes** — same ordering rules |
| Undefined nodes | Event left untouched -> Pumpkin default | Node not attached -> server default | **Yes** |
| Explicit denials (`false`) | Applied | Applied | **Yes** |
| Contexts sent | `server`, `world`, static `chat.contexts` | `server`, `world`, configurable contexts | **Partial** — no per-world or per-region config blocks |
| Context bounds | 16 entries, key <=32 chars, value <=128 bytes | Same Gate API bounds | **Yes** |
| Offline players | `check`/`refresh` resolve a stored UUID or name through the API | Fabric answers offline checks from cached snapshots | **Partial** — diagnostics only, no offline check hook |
| Periodic refresh | 30s repeating task, per-context batching | `refresh-seconds` (30) polling | **Yes** |
| Conditional requests | `If-None-Match` / `304`, revision guard | `ETag` / `304`, revision guard | **Yes** |
| Batch snapshots | `POST /v1/players/batch`, <=100 per call, grouped by context set | Yes | **Yes** |
| Live updates (SSE) | Parser and streaming transport exist in `stonyperms-core`; not wired | `GET /v1/events` with 1s-30s backoff | **Partial** — see below |
| Join warm-up | Refresh scheduled +1 tick after join | Yes | **Yes** |
| `/spb` command tree | `status`, `info`, `health`, `help`, `refresh`, `check`, `reload`, `sync`, `log`, `search`, `editor`, `tree`, `applyedits`, and the `user`/`group`/`track` trees | Same list minus `health` | **Yes** |
| `/sp` command | Never claimed | Never claimed in bridge mode | **Yes** |
| Admin permission | `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also honoured), default operator level 3 | `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also honoured), default op | **Yes** |
| Operator break-glass | `bridge.apply_to_ops` for levels 3-4 | `apply-to-ops` | **Yes** |
| Write tier | Full; gated on `api.write_enabled` plus a distinct write token | `stonyperms.bridge.write` node plus `write.enabled` | **Partial** — config gate only, no per-sender node |
| Standalone JSON storage | `mode = "standalone"`, canonical layout, full command surface | Full JSON engine | **Yes** |
| Standalone SQL (SQLite, MariaDB/MySQL, PostgreSQL) | Rejected (`storage_type != json`) | All three via HikariCP | **Gap** — a WASI component has no sockets or C SQLite |
| Offline user creation | Store reproduces Gate's `createOffline` identifier; the console still needs an existing record, like `withOnlineAutoEnsure` | Same | **Yes** |
| Temporary records in standalone | Parent links, permission nodes, metadata, and affixes all store expiry, and `unsettemp` clears temporary nodes and metadata | Stored with expiry | **Yes** |
| Meta priority in standalone | Stored and used to order entries that match equally well | Stored | **Yes** |
| Editor sessions (`/spb editor`, `/spb applyedits`) | Opened through Gate; refused in standalone | `POST /v1/editor/sessions`, `sp1_` codes, StonyPermsWeb | **Yes** in bridge mode |
| Tree sessions (`/spb tree`) | Opened through Gate; refused in standalone | `POST /v1/tree/sessions` | **Yes** in bridge mode |
| Backend catalog | `POST /v1/backends/catalog` at load: the adapter's nodes and contexts feed autocomplete and the tree viewer | Not needed (Gate knows its own state) | **Yes** |
| Track assignment (`settrack`, `cleartrack`) | Bridge mode; a local backend answers `Unsupported` | Yes | **Partial** |
| Audit log (`/spb log`) | `GET /v1/logs`, and the local audit trail in standalone | `/spb log`, `GET /v1/logs` | **Yes** |
| Mass update / delete (`/spb bulkupdate`) | Bridge mode: preview by default, `--confirm` to apply; standalone answers `Unsupported` | `bulkupdate` with a confirmation code | **Partial** — same safety shape, a flag instead of a code |
| Export / import | None | file-based export and import | **Gap** |
| Chat formatting | `[chat] enabled/format/display`, prefix and suffix from the resolver | Chat + tablist formatting, nickname support | **Yes** |
| Placeholders | None | `%stonyperms_*%` (PlaceholderAPI) | **Gap** (no PAPI on Pumpkin) |
| Vault provider | None | Vault `Permission` / `Chat` | **N/A** |
| Third-party API surface | None | `StonyPermsBridgeAPI`, `ServicesManager`, Fabric `StonyPermsBridgeMod.api()` | **Gap** |
| Update events to plugins | None | `StonyPermsUserUpdateEvent`, `StonyPermsEvents.CHANGE_RECEIVED` | **Gap** |
| Failure policy | `fail_closed` enforced: `bridge:unavailable` is an explicit deny when set, `undefined` otherwise | `fail-closed` enforced | **Yes** |
| Credential model | Inline / file / env, read + distinct write token, 16-char floor | Same model, same env names (`STONYPERMS_*`) | **Yes** |

## Gaps, in the order they matter

1. **Live updates stop at the parser.** `stonyperms-core` holds a working
   `SseSubscription` and `WasiTransport` streams the `wasi:http` body, but a task
   that opens `GET /v1/events` never completes, and a never-completing scheduled
   task stops the host's tick loop: command dispatch dies while the stream is
   open. Propagation therefore stays at one polling cycle (`refresh_seconds`)
   until the host can await such a task cooperatively.
2. **The write client cannot express every temporary form.** Standalone storage now
   models expiry for permission nodes, parent links, metadata, and affixes, and honours
   metadata priority, so `parent addtemp` and `parent accumulate` work in both modes.
   `StonyPermsClient` still has no duration field on the permission, metadata, and affix
   routes, so those verbs answer with an explicit refusal rather than dropping the
   duration. Bridge mode is unaffected.
3. **Standalone SQL is absent, by construction.** A `wasm32-wasip3` component has
   no sockets and cannot link a C SQLite, so `storage_type` other than `json` is
   rejected in both modes.
4. **Web sessions need Gate.** `/spb editor`, `/spb tree`, and `/spb applyedits`
   call Gate's session endpoints; in standalone mode there is no web server to
   serve the page, so they answer `Unsupported`.
5. **The write gate is a config flag.** `api.write_enabled` plus a distinct write
   token guard mutations. The bridge also checks a `stonyperms.bridge.write` node
   per sender; a Pumpkin console may have no player behind it, so the adapter
   keeps the config-level gate and documents it.
6. **Track assignment needs Gate.** `parent settrack` and `parent cleartrack` call
   the `/v1/{users,groups}/{id}/tracks/{track}` routes; the local backend has no
   track-assignment model, so standalone answers `Unsupported` and points at
   `promote`, `demote`, and a plain parent write instead.
7. **No `export` or `import`.** Gate's export and import are file-based and there is
   no command path to them yet. `bulkupdate` is wired in bridge mode; a local backend
   has no equivalent, so standalone answers `Unsupported`.
## What is genuinely at parity

- **Evaluation**: the same snapshots, resolved with Gate's own source and
  specificity ordering (`spec/SPEC.md` section 5), including wildcards, shorthand,
  `r=` regex, explicit denials, context specificity, and expiration.
- **Standalone evaluation**: `local/engine.rs` reproduces gate's inheritance
  ordering, primary-group modes, affix stacking, and metadata resolution, checked
  against the canonical fixtures in `spec/`.
- **Context matching**: identical normalisation and bounds for `server`, `world`,
  and custom keys.
- **Caching semantics**: TTL from the payload, ETag revalidation, monotonic
  revision guard, stale grace window.
- **Failure policy**: `fail_closed` and `use_stale_on_error` follow
  `BridgeService.resolve` case for case, including the `bridge:unavailable` label.
- **Credential model**: same precedence rules, same environment variable names,
  same distinct-write-token requirement.
- **Command contract**: `/spb` and `/stonyperms` are registered, `/sp` is never
  claimed, and the admin node is identical.

## Verifying parity yourself

On a Pumpkin backend with a Gate snapshot available:

```text
/spb status
/spb check <player> gate.command.server
/spb refresh <player>
/spb search <permission>
```

On a Paper or Fabric backend pointing at the same Gate instance:

```text
/spb check <player> gate.command.server
```

The `permission = value (source)` lines must match. If they do not, compare the
context sets first (`server`/`world` must name the same backend), then the cache
age — the Pumpkin adapter may simply be one refresh cycle behind.

For standalone mode, stop Gate and compare against its own `/sp` console:

```text
/spb status                     # Mode: standalone, Source: data/data
/spb group list
/spb group <name> permission set <node> true
/spb check <uuid> <node>        # answered by the local engine
/spb log
```

## Status note

This matrix describes the code in this repository, not an intended roadmap. Gaps
listed above are open work in the `stonyperms-core` and `stonyperms-pumpkin`
crates; when one lands, update this file in the same pull request.
