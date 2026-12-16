<div align="center">

# 🎃 StonyPerms Pumpkin

**StonyPerms adapter for [PumpkinMC](https://pumpkinmc.org) — answer Pumpkin permission checks from Gate over HTTP, with the canonical JSON backend planned for standalone use.**

<p>
  <a href="https://github.com/andreisugu/stonyperms-pumpkin/actions/workflows/ci.yml"><img src="https://github.com/andreisugu/stonyperms-pumpkin/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/andreisugu/stonyperms-pumpkin/releases"><img src="https://img.shields.io/github/v/release/andreisugu/stonyperms-pumpkin?style=flat-square&label=Release" alt="Latest Release" /></a>
  <img src="https://img.shields.io/badge/Rust-2024-000000?style=flat-square&logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/Pumpkin-26.4–26.70-orange?style=flat-square" alt="Pumpkin 26.4–26.70" />
  <img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg?style=flat-square" alt="Apache 2.0" />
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

**Not enabled in this release.** The canonical engine and JSON storage exist in
`crates/stonyperms-core/src/local/`, but the Pumpkin plugin does not dispatch to
them yet: `mode = "standalone"` fails at load with `standalone mode is not wired
yet`. Status is tracked in [docs/parity.md](docs/parity.md).

The planned layout is the canonical atomic JSON used by Gate and the Java bridge:

```text
data/
  groups.json
  tracks.json
  logs.json
  users/<uuid>.json
```

SQLite, MariaDB/MySQL, and PostgreSQL are planned after that; this release
rejects any `storage_type` other than `json`.

## Commands

Bridge mode registers `/spb` and `/stonyperms`; it never claims `/sp`. This
release exposes `status`, `refresh [player]`, and `check <player> <permission>`,
gated on the `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also honoured) node (operators at permission level 3 or 4
pass as a break-glass fallback when `apply_to_ops = true`). The remaining
Paper/Fabric administration subcommands, including the whole write tier, are not
implemented yet — see [docs/parity.md](docs/parity.md).

## Parity summary

| Area | Pumpkin | Paper / Fabric bridge |
| :--- | :--- | :--- |
| Permission evaluation, contexts, ETag caching, credential model | Yes | Yes |
| `/spb` diagnostics (`status`, `refresh`, `check`) | Yes | Yes |
| Live SSE updates (`/v1/events`) | No — 30s polling | Yes |
| Write tier (`/spb` mutations, `stonyperms.bridge.write`) | No | Yes |
| Standalone JSON / SQL storage | No | Yes (JSON, SQLite, MariaDB/MySQL, PostgreSQL) |
| Editor / tree sessions, audit log, chat and placeholder output | No | Yes |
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

## License

Apache-2.0. See [LICENSE](LICENSE).
