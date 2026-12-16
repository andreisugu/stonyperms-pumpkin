# Parity with the Paper / Fabric bridge

`stonyperms-pumpkin` exists so a Pumpkin backend in a StonyPerms network answers
the same questions as a Paper or Fabric backend. This document is the honest
comparison, including what is **not** there yet.

Two things limit what "parity" can mean:

1. **Gate evaluates, the adapter renders.** In bridge mode both adapters receive
   snapshots that Gate has already evaluated, so permission *semantics* are
   identical by construction. What can diverge is the host integration: which
   checks get answered, with which contexts, and how fresh the data is.
2. **Pumpkin is not Bukkit.** There is no Vault, no PlaceholderAPI, and no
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
| Offline players | Not answered (no event) | Fabric answers offline checks from cached snapshots | **Gap** |
| Periodic refresh | 30s repeating task, per-context batching | `refresh-seconds` (30) polling | **Yes** |
| Conditional requests | `If-None-Match` / `304`, revision guard | `ETag` / `304`, revision guard | **Yes** |
| Batch snapshots | `POST /v1/players/batch`, <=100 per call, grouped by context set | Yes | **Yes** |
| Live updates (SSE) | Not subscribed; `api.sse_enabled` parsed only | `GET /v1/events` with 1s-30s backoff | **Gap** — propagation is polling-only |
| Join warm-up | Refresh scheduled +1 tick after join | Yes | **Yes** |
| `/spb` command tree | `status`, `refresh [player]`, `check <player> <permission>` | `status`, `info`, `refresh`, `check`, `search`, `reload`, `user`/`group`/`track` info | **Gap** — read-only subset |
| `/sp` command | Never claimed | Never claimed in bridge mode | **Yes** |
| Admin permission | `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also honoured), default operator level 3 | `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also honoured), default op | **Yes** |
| Operator break-glass | `bridge.apply_to_ops` for levels 3-4 | `apply-to-ops` | **Yes** |
| Write tier (`write`) | Client implemented, no command path | `stonyperms.bridge.write` + full mutations | **Gap** |
| Standalone JSON storage | Plugin rejects `mode = "standalone"`; engine exists in `stonyperms-core` but is not dispatched | Full JSON engine | **Gap** |
| Standalone SQL (SQLite, MariaDB/MySQL, PostgreSQL) | Rejected (`storage_type != json`) | All three via HikariCP | **Gap** |
| Editor sessions (`/spb editor`, `/spb applyedits`) | None | `POST /v1/editor/sessions`, `sp1_` codes, StonyPermsWeb | **Gap** |
| Tree sessions (`/spb tree`) | None | `POST /v1/tree/sessions` | **Gap** |
| Audit log (`/spb log`) | None | `/spb log`, `GET /v1/logs` | **Gap** |
| Bulk update / search / export-import | None | `bulkupdate`, `search`, `export`/`import`, `networksync` | **Gap** |
| Chat formatting | Parsed config, no handler | Chat + tablist formatting, nickname support | **Gap** |
| Placeholders | None | `%stonyperms_*%` (PlaceholderAPI) | **Gap** (no PAPI on Pumpkin) |
| Vault provider | None | Vault `Permission` / `Chat` | **N/A** |
| Third-party API surface | None | `StonyPermsBridgeAPI`, `ServicesManager`, Fabric `StonyPermsBridgeMod.api()` | **Gap** |
| Update events to plugins | None | `StonyPermsUserUpdateEvent`, `StonyPermsEvents.CHANGE_RECEIVED` | **Gap** |
| Failure policy | `fail_closed` parsed but unenforced; stale grace honoured | `fail-closed` enforced, stale grace honoured | **Partial** |
| Credential model | Inline / file / env, read + distinct write token, 16-char floor | Same model, same env names (`STONYPERMS_*`) | **Yes** |

## Gaps, in the order they matter

1. **SSE is not subscribed.** Permission changes land within one refresh cycle
   (30s) instead of immediately. `api.sse_enabled` is parsed and the SSE parser is
   being written in `stonyperms-core`; nothing opens the stream yet.
2. **No write path.** The API client can mutate users, groups, tracks, parents,
   permissions, meta, affixes, and reload; no `/spb` subcommand calls it, and no
   `stonyperms.bridge.write` node exists. Administration happens in Gate's `/sp`
   or StonyPermsWeb from a proxy console.
3. **Standalone mode is disabled.** The canonical JSON engine and storage landed
   in `stonyperms-core` (`local/engine.rs`, `local/storage.rs`), but
   `crates/stonyperms-pumpkin/src/runtime.rs` still returns `Unsupported` for
   `mode = "standalone"` and nothing constructs the engine. A Pumpkin backend
   without Gate is not usable yet.
4. **Standalone SQL is absent.** `storage_type` other than `json` is rejected in
   both modes, and the crate has no database dependency.
5. **Editor and tree sessions.** No `/spb editor` or `/spb applyedits`, so the
   browser-based visual permission editor has no Pumpkin entry point and
   `sp1_` portable codes cannot be applied from a Pumpkin console.
6. **Offline permission checks.** Answers come only from
   `PlayerPermissionCheckEvent`, which fires for online players. Commands or
   plugins that resolve another player's node will get Pumpkin's default.
7. **No chat, tablist, or placeholder output.** Prefix/suffix data is fetchable
   but not rendered. Pumpkin has no PlaceholderAPI; a placeholder surface would
   have to be Pumpkin-native.
8. **`fail_closed` is not enforced.** On a cache miss the event is left untouched
   rather than denied, so a Pumpkin backend keeps its own defaults when Gate is
   unreachable and the grace window has expired. Operators who need hard denial
   should keep Gate reachable and watch for the `Last error:` line in
   `/spb status`.

## What is genuinely at parity

- **Evaluation**: the same snapshots, resolved with Gate's own source and
  specificity ordering (`spec/SPEC.md` section 5), including wildcards, shorthand,
  `r=` regex, explicit denials, context specificity, and expiration.
- **Context matching**: identical normalisation and bounds for `server`, `world`,
  and custom keys.
- **Caching semantics**: TTL from the payload, ETag revalidation, monotonic
  revision guard, stale grace window.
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
```

On a Paper or Fabric backend pointing at the same Gate instance:

```text
/spb check <player> gate.command.server
```

The `permission = value (source)` lines must match. If they do not, compare the
context sets first (`server`/`world` must name the same backend), then the cache
age — the Pumpkin adapter may simply be one refresh cycle behind.

## Status note

This matrix describes the code in this repository, not an intended roadmap. Gaps
listed above are open work in the `stonyperms-core` and `stonyperms-pumpkin`
crates; when one lands, update this file in the same pull request.
