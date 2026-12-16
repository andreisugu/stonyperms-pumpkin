<div align="center">

# 🎃 StonyPerms Pumpkin

**StonyPerms adapter for [PumpkinMC](https://pumpkinmc.org) — answer Pumpkin permission checks from Gate over HTTP, with the canonical JSON backend planned for standalone use.**

<p>
  <a href="https://github.com/andreisugu/stonyperms-pumpkin/actions/workflows/ci.yml"><img src="https://github.com/andreisugu/stonyperms-pumpkin/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/andreisugu/stonyperms-pumpkin/releases"><img src="https://img.shields.io/github/v/release/andreisugu/stonyperms-pumpkin?style=flat-square&label=Release" alt="Latest Release" /></a>
  <img src="https://img.shields.io/badge/Rust-2024-000000?style=flat-square&logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/Pumpkin-26.4–26.70-orange?style=flat-square" alt="Pumpkin 26.4–26.70" />
  <img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg?style=flat-square" alt="Apache 2.0" />
  <a href="https://discord.gg/hMpK3QpXKn"><img src="https://img.shields.io/badge/Discord-Join_the_community-5865F2?style=flat-square&logo=discord&logoColor=white" alt="Discord" /></a>
</p>

</div>

---

## Status

This repository is the Pumpkin member of the StonyPerms family:

| Repository | Platform | Runtime |
| :--- | :--- | :--- |
| [`gate-stonyperms`](https://github.com/andreisugu/gate-stonyperms) | Minekube Gate | Go plugin, source of truth |
| [`stonyperms-bridge`](https://github.com/andreisugu/stonyperms-bridge) | Paper / Fabric | Java 25 |
| **`stonyperms-pumpkin`** | **PumpkinMC** | **Rust → WebAssembly component** |

The adapter is intentionally a **WASM component**, matching Pumpkin's plugin ABI
(`pumpkin:plugin@0.2.x`). It requests only `http.outbound`, `fs.read.data`, and
`fs.write.data`.

## Documentation

| Document | Contents |
| :--- | :--- |
| [docs/install.md](docs/install.md) | Install the `.wasm`, requested permissions, config location, token provisioning, verification, troubleshooting |
| [docs/configuration.md](docs/configuration.md) | Every config key with type/default/meaning, bridge vs standalone, credential resolution order, security notes |
| [docs/architecture.md](docs/architecture.md) | Component diagram, request/permission flow, cache and stale policy, command flow, limitations |
| [docs/parity.md](docs/parity.md) | Capability matrix against the Paper/Fabric bridge, including every current gap |

## Bridge mode

```toml
# <pumpkin>/plugins/data/stonyperms-pumpkin/config.toml
mode = "bridge"
server_name = "pumpkin"

[api]
base_url = "http://127.0.0.1:8737"
token_file = "/etc/stonyperms/read.token"   # or token = "..."
write_enabled = false

[bridge]
fail_closed = true
use_stale_on_error = true
refresh_seconds = 30
stale_grace_seconds = 300
apply_to_ops = true
default_actor = "pumpkin"

[chat]
enabled = false
format = "{prefix}{name}{suffix}"
display = false
```

The adapter subscribes to no Gate-owned files and never reads StonyPerms storage
in bridge mode. It caches evaluated snapshots per **player UUID + context set**
(`server`, `world`) and overrides Pumpkin's `PlayerPermissionCheckEvent` only for
nodes with a defined value. Unmanaged nodes keep Pumpkin's own defaults.

## Standalone mode

`mode = "standalone"` runs the canonical engine and JSON storage in-process, with
no Gate and no HTTP: permission checks, `/spb check`, and every `user`/`group`/
`track` read and write answer from the files below. `Runtime` owns one backend, so
the command surface is identical in both modes — see
[crates/stonyperms-pumpkin/src/runtime.rs](crates/stonyperms-pumpkin/src/runtime.rs).

A write against a name that has no record answers `user_not_found`, exactly like the
Paper/Fabric bridge (`withOnlineAutoEnsure` only creates a record for a player who is
online). Offline pre-creation is available through `POST /v1/users` with
`createOffline`; the local store reproduces Gate's identifier for it (UUID v3 over
`OfflinePlayer:<name>` in the DNS namespace) but the console surface does not expose it.

Records written in standalone mode carry expiry: parent links, permission nodes,
metadata, and affixes all store the duration the temp verb passes, `unsettemp` removes
only a temporary permission node and leaves a permanent one alone, metadata priority is
stored and used for tie-breaking, and a record whose expiry has passed is ignored by
evaluation. `unsettemp` applies to permission nodes and metadata alike, removing only an
expiring value and leaving a permanent one in place instead of
being stored without the duration. StonyPermsWeb sessions need a Gate instance, so
`/spb editor`, `/spb tree`, and `/spb applyedits` answer `Unsupported` here.

The layout is the canonical atomic JSON used by Gate and the Java bridge:

```text
data/
  groups.json
  tracks.json
  logs.json
  users/<uuid>.json
```

`storage_type` other than `json` is rejected in both modes: a `wasm32-wasip3`
component has no sockets and cannot link a C SQLite.

## Commands

Both modes register `/spb` and `/stonyperms`; neither claims `/sp`. The tree is
gated on the `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also
honoured) node, with operators at permission level 3 or 4 passing as a break-glass
fallback when `apply_to_ops = true`:

```text
/spb status | info | health | help                 connection, revision, policy
/spb refresh [player]                              re-fetch evaluated snapshots
/spb check <player|uuid> <permission>              authoritative single check
/spb reload [remote] | sync | networksync          cache or Gate reload
/spb search <query> [page]                         matching nodes and parents
/spb bulkupdate <scope> <update|delete> ...        mass edit, preview by default
/spb verbose [record|stop|show]                    why a node resolved the way it did
/spb export [name] | import <name>                 back up or restore the local store
/spb log [limit] [targetType=|target=|actor=]      audit trail
/spb editor | tree [root] | applyedits <code>      StonyPermsWeb sessions (bridge only)
/spb user <target> ...                             info|groups|parents|perms|permission|
                                                   parent|meta|prefix|suffix|add|remove|
                                                   setprimary|promote|demote|clear
                                                   (parent also takes settrack|cleartrack)
/spb group <list|name> ...                         info|members|create|delete|setweight|
                                                   displayname|permission|parent|meta|
                                                   prefix|suffix
/spb track <list|name> ...                         info|create|delete|set
```

Writes need `api.write_enabled` plus a write token distinct from the read token.
Durations (`30d`, `12h`, `30d12h`, `permanent`) and contexts (`server=lobby`) are
accepted wherever the Paper/Fabric bridge accepts them. Parent links store expiry in
both modes; the temporary permission, metadata, and affix verbs are still refused
because the typed write client cannot express their duration, as described above.

## Parity summary

| Area | Pumpkin | Paper / Fabric bridge |
| :--- | :--- | :--- |
| Permission evaluation, contexts, ETag caching, credential model | Yes | Yes |
| `fail_closed` / stale-grace policy | Yes | Yes |
| `/spb` diagnostics and the full `user`/`group`/`track` trees | Yes | Yes |
| Write tier | Yes, `api.write_enabled` plus a `stonyperms-pumpkin:write` veto | Yes, plus a `stonyperms.bridge.write` node |
| Standalone JSON storage | Yes, with expiry | Yes, with expiry |
| Editor / tree sessions, audit log, chat output | Yes in bridge mode; `Unsupported` standalone | Yes |
| Live SSE updates (`/v1/events`) | Parser and streaming transport only — see [docs/parity.md](docs/parity.md) | Yes |
| Standalone SQL, web viewer, placeholders | No | Yes (SQL, PAPI) |
| Vault, PlaceholderAPI | Not applicable on Pumpkin | Yes |

The full matrix, per-item reasoning, and the ordered gap list live in
[docs/parity.md](docs/parity.md).

## Build

```bash
rustup target add wasm32-wasip3
cargo build -p stonyperms-pumpkin --release --target wasm32-wasip3
cp target/wasm32-wasip3/release/stonyperms_pumpkin.wasm <pumpkin>/plugins/
```

Run host-side tests with `cargo test --workspace`. The conformance fixtures in
`spec/` are shared with `gate-stonyperms` and `stonyperms-bridge`; keep
`spec/SHA256SUMS` verified in CI.

CI (`.github/workflows/ci.yml`) enforces `cargo fmt --check`,
`cargo clippy -p stonyperms-core -p stonyperms-pumpkin --all-targets -- -D warnings`,
`cargo test --workspace`, the `wasm32-wasip3` release build, and
`sha256sum -c spec/SHA256SUMS`. `scripts/sync-spec.sh` mirrors the canonical spec
from `gate-stonyperms` and regenerates `spec/SHA256SUMS`; a `v*` tag runs
`.github/workflows/release.yml`, which publishes the `.wasm` and a `SHA256SUMS`
manifest to GitHub Releases.

## Layout

| Crate | Purpose |
| :--- | :--- |
| `crates/stonyperms-core` | Models, resolver, snapshot cache, HTTP client, config, standalone engine/storage |
| `crates/stonyperms-pumpkin` | Pumpkin plugin, WASI transport, events, `/spb` commands |

## Community

Setup questions, bug reports, and feature requests are welcome on Discord:
**[discord.gg/hMpK3QpXKn](https://discord.gg/hMpK3QpXKn)**

## License

Apache-2.0. See [LICENSE](LICENSE).
