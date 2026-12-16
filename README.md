<div align="center">

# 🎃 StonyPerms Pumpkin

**Bridge and standalone StonyPerms adapter for [PumpkinMC](https://pumpkinmc.org) — answer Pumpkin permission checks from Gate over HTTP, or load the canonical JSON backend locally.**

<p>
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

Standalone mode reads the canonical atomic JSON layout used by Gate and the Java
bridge:

```text
data/
  groups.json
  tracks.json
  logs.json
  users/<uuid>.json
```

SQLite, MariaDB/MySQL, and PostgreSQL are planned for a later release; the
current release deliberately fails closed when `storage_type != "json"`.

## Commands

Bridge mode registers `/spb` and `/stonyperms`; it never claims `/sp`. The first
release exposes `status`, `refresh [player]`, and `check <player> <permission>`.
Administration subcommands follow the Paper/Fabric bridge semantics and require
the `stonyperms.bridge.admin` node (operators pass as a break-glass fallback when
`apply_to_ops = true`).

## Build

```bash
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/stonyperms_pumpkin.wasm <pumpkin>/plugins/
```

Run host-side tests with `cargo test --workspace`. The conformance fixtures in
`spec/` are shared with `gate-stonyperms` and `stonyperms-bridge`; keep
`spec/SHA256SUMS` verified in CI.

## Layout

| Crate | Purpose |
| :--- | :--- |
| `crates/stonyperms-core` | Models, resolver, snapshot cache, HTTP client, config, standalone engine/storage |
| `crates/stonyperms-pumpkin` | Pumpkin plugin, WASI transport, events, `/spb` commands |

## License

Apache-2.0. See [LICENSE](LICENSE).
