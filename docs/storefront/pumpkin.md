![StonyPerms Pumpkin](https://raw.githubusercontent.com/andreisugu/stonyperms-pumpkin/main/docs/assets/storefront-banner-pumpkin.png)

[![Pumpkin Host](https://img.shields.io/badge/Pumpkin-0.3.1%2B26.4.1--26.70-f97316?style=flat-square)](https://pumpkinmc.org/)
[![WIT API](https://img.shields.io/badge/WIT_API-0.2.1-f59e0b?style=flat-square)](https://docs.pumpkinmc.org/plugin-dev/introduction)
[![Rust SDK](https://img.shields.io/badge/Rust_SDK-0.3.1%2B26.4.1--26.70-ea580c?style=flat-square)](https://docs.pumpkinmc.org/plugin-dev/introduction)
[![Rust](https://img.shields.io/badge/Rust_2024-1.100.1-000000?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![WASM Target](https://img.shields.io/badge/Target-wasm32--wasip3-7c3aed?style=flat-square)](https://docs.pumpkinmc.org/plugin-dev/introduction)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue?style=flat-square)](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/LICENSE)

**StonyPerms Pumpkin** is an Apache-2.0 WebAssembly permissions plugin (`wasm32-wasip3`, verified on Pumpkin `0.3.1+26.4.1-26.70` / v0.2 WIT / `pumpkin-plugin-api 0.3.1+26.4.1-26.70`) for **[PumpkinMC](https://pumpkinmc.org/)**. It runs standalone with zero proxy requirement or bridges to a Gate/Velocity hub in mixed Pumpkin + Java server networks, paired with a port-free encrypted web editor.

**Try the browser UI right now:** [Launch StonyPermsWeb Live Demo](https://stonyperms.192015145.xyz/editor?demo=1)

[![StonyPermsWeb Editor](https://raw.githubusercontent.com/andreisugu/stonyperms-gate/main/docs/assets/stonyperms-web-editor.png)](https://stonyperms.192015145.xyz/editor?demo=1)

---

## Gate-Centered Mixed-Network Operations

- **One Gate/Velocity Hub for Mixed Networks:** Serve **PumpkinMC, Paper/Folia, Fabric/Quilt, and NeoForge** backends from an authoritative **StonyPerms Gate** or **Velocity** permission store over HTTP (`ETag` caching, optional bounded `/v1/events` polling, and explicit `fail_closed` / stale-grace policies). Checks Pumpkin's native `minecraft:command.<cmd>` node first and fall back to `minecraft.command.<cmd>` when undefined so one shared network rule works across Rust and Java servers.
- **Port-Free, Relay-Optional Web Sessions (`StonyPermsWeb` + `SP1E`):** `/sp editor`, `/sp tree`, and `/sp verbose paste` work without opening a port on the Pumpkin host. Bridge mode uses Live Save (`sp_` codes) through the configured hub; standalone mode encrypts sessions locally with **AES-256-GCM (`SP1E`)** and keeps the 256-bit key strictly in the browser URL `#fragment`. Short `p1_` apply codes use the configurable relay; set `[standalone] web_paste_url = ""` for relay-free inline `#data=sp1_`/`sp2_` links and `.spedit` files (64 KiB inline and 128 KiB file limits).
- **Shared Cross-Language Contract:** The same evaluation semantics, storage schema, conformance vectors, and import/export rules are exercised across the Go, Java, and Rust implementations.
- **LuckPerms Compatibility & Admin Tooling:** Import LuckPerms exports and use the shared LuckPerms-style command tree, conditional bulk-update previews, interactive help, interactive permission tree, and verbose viewer.

### Download & Storage Matrix

| Build / deployment | Local storage | Network behavior |
| :--- | :--- | :--- |
| **Pumpkin Market standard WASM** | Standalone JSON (default) or bridge to Gate/Velocity | WASI HTTP only; no local TCP database driver |
| **SQLite WASM from GitHub Releases** | Standalone SQLite plus bridge to Gate/Velocity | Source-build SQLite feature; not the Market upload |
| **Direct MariaDB / MySQL / PostgreSQL** | Not embedded in Pumpkin WASM | Use an external Gate or Velocity hub backed by that database and bridge Pumpkin to it |

---

## Two Operating Modes & In-Game UX

| Mode | Best For | Storage / Source of Truth |
| :--- | :--- | :--- |
| **`standalone`** *(default)* | Single PumpkinMC servers with zero proxy requirement | Canonical in-process engine backed by pure-Rust **JSON** (default Market build) |
| **`bridge`** | Multi-server networks behind **StonyPerms Gate** or **StonyPerms Velocity** | Evaluated snapshots over Bearer HTTP with `ETag` caching, observed-permission catalog sync, optional bounded `/v1/events` polling, and `fail_closed` / stale-grace policies |

- **Interactive `/stonyperms` & `/sp` CLI:** 4-page / 9-topic clickable help (`/sp help <topic>`), runnable error hints, inline clickable pagination & `bulkupdate` confirm buttons, token-aware tab-completion, full `user` / `group` / `track` / `log` management, and built-in chat prefix/suffix formatting with no extra chat plugin required (proxies use `/spg` on Gate and `/spv` on Velocity so `/sp` always reaches your game server).

---

## Installation & Quick Start

1. Download the standard `stonyperms-pumpkin-<version>.wasm` from the **Download / Versions** tab above (Market artifact: standalone JSON or Gate/Velocity bridge). The SQLite variant is attached to **GitHub Releases** as `stonyperms-pumpkin-<version>-sqlite.wasm`.
2. Copy the chosen `.wasm` file into your Pumpkin server's `plugins/` directory.
3. On Pumpkin `0.3.1+` / headless servers, pre-approve the plugin's three minimal WASI capabilities in `pumpkin.toml` so startup does not pause on an interactive prompt:

```toml
[plugins.overrides."stonyperms-pumpkin"]
allowed_permissions = ["http.outbound", "fs.read.data", "fs.write.data"]
```

4. Start Pumpkin once to generate `plugins/data/stonyperms-pumpkin/config.toml`.

### Bridge Example (`plugins/data/stonyperms-pumpkin/config.toml`)

```toml
mode = "bridge"
server_name = "pumpkin"

[bridge]
url = "http://127.0.0.1:8737" # use HTTPS or a private tunnel for non-local hubs
token_file = "read.token" # inside plugins/data/stonyperms-pumpkin/ (or set STONYPERMS_TOKEN)
write_enabled = false
fail_closed = true
use_stale_on_error = true
refresh_seconds = 30
stale_grace_seconds = 300
sse_enabled = false
sse_poll_seconds = 5
```

With this example, snapshots refresh every 30 seconds and event polling is off (`sse_enabled = false`); setting `sse_enabled = true` adds a bounded `/v1/events` read every 5 seconds. The 30-second snapshot refresh remains the fallback, so propagation timing depends on these settings and the hub connection rather than a zero-delay guarantee.

### Standalone Example (`plugins/data/stonyperms-pumpkin/config.toml`)

```toml
mode = "standalone"

[standalone]
storage_type = "json"
storage_dir = "data"
web_base_url = "https://stonyperms.192015145.xyz"
web_paste_url = "https://stonyperms-paste.192015145.xyz" # set "" to disable relay and use relay-free #data=sp1_ URLs
```

### Permissions & First-Time Setup

- **Initial access:** The server console and operators (OP level 3+) have break-glass access to `/stonyperms` / `/sp` immediately on a fresh install.
- **Permission nodes:** Admin and write nodes work in either spelling (`stonyperms.admin` / `stonyperms-pumpkin:admin` and `stonyperms.write` / `stonyperms-pumpkin:write`). Fine-grained Gate nodes such as `stonyperms.info`, `stonyperms.check`, `stonyperms.user`, and `stonyperms.group` authorize their corresponding commands and subtrees. Mutating routes require write access to be enabled plus the matching command/subtree node or generic write/admin; operators pass as break-glass. `stonyperms.import` is intentionally sufficient without also granting generic `stonyperms.write`, so treat import as highly privileged.
- **Destructive actions:** Group/user clears, deletes, bulk updates, imports with `--replace`, and apply codes can substantially change or erase permission data. Use dry-run previews and confirmation prompts where offered and keep backups before destructive operations.
- **Command-list refresh:** The adapter resends command trees after snapshot changes, failed refreshes or interrupted event reads, and context-changing `reloadconfig` runs, so permission changes update client tab-completion without reconnecting.

---

## Migrating from LuckPerms

Export from LuckPerms (`/lp export lp-migration`), copy `lp-migration.json.gz` into `plugins/data/stonyperms-pumpkin/exports/`, and run `/stonyperms import luckperms lp-migration.json.gz --replace`. Groups, weights, prefixes/suffixes, contexts, regex `r=` nodes, temporary expiries, tracks, and users import natively.

> **Supported Versions Policy:** StonyPerms targets the modern Minecraft era: **PumpkinMC 0.3.1+26.4.1-26.70** on `26.4.1` Java / `1.26.70` Bedrock (following Pumpkin's host WIT version), plus **Minecraft 26.4.1+ / Java 25+** on Paper/Folia, Fabric/Quilt, and NeoForge, with Minekube Gate and Velocity following their own host versions. Legacy Minecraft `1.8`–`1.21` backports are not supported today and are not a committed roadmap item; a low-priority Paper/Folia compatibility investigation is tracked internally. If you need older versions today, LuckPerms remains the right tool for that line.

---

## Privacy, Security & Network Access

- **Open source, sandboxed & zero telemetry:** Licensed under Apache-2.0, compiled to sandboxed `wasm32-wasip3`. Requests only 3 Pumpkin host permissions (`http.outbound`, `fs.read.data`, `fs.write.data`, strictly scoped to `plugins/data/stonyperms-pumpkin/`) and reads only explicit bridge-token environment variables (`STONYPERMS_TOKEN`, `STONYPERMS_WRITE_TOKEN`, and `STONYPERMS_PUMPKIN_*` / `STONYPERMS_BRIDGE_*` aliases via `wasi:cli/environment`; remaining WASI/WIT imports are standard Rust `wasip3` / `pumpkin-plugin-api` bindings). Zero analytics, zero background update checks, zero obfuscation, and zero dynamic code downloads.
- **Explicit, admin-controlled network access only:**
  - Optional `bridge` mode connects solely to the server admin's own configured Gate or Velocity hub URL (fetching permission snapshots and periodically reporting registered and observed permission node names for web autocomplete and tree views).
  - In standalone mode, an administrator must explicitly run `/sp editor`, `/sp tree`, or `/sp verbose paste`; there are no background uploads. The session payload (group/track/user records including usernames/UUIDs/contexts, permission/meta nodes, or recorded verbose check traces and call stacks) is encrypted **locally** with AES-256-GCM — the 256-bit key stays strictly in the URL `#fragment`, never sent to any server — and only ciphertext is uploaded to the [open-source SP1E relay](https://github.com/andreisugu/stonyperms-gate/tree/main/relay) at `https://stonyperms-paste.192015145.xyz`. The public relay's [health endpoint](https://stonyperms-paste.192015145.xyz/v1/health) reports `ttlSeconds=3600` and in-memory storage; apply payloads are deleted on apply and expired session blobs are unavailable after TTL. Set `[standalone] web_paste_url = ""` to opt out completely across all three commands (emitting relay-free `#data=sp1_` URLs instead) or point it at your own self-hosted relay.

---

## StonyPerms Family

| Variant | Platform | Source & Docs |
| :--- | :--- | :--- |
| **StonyPerms Pumpkin** *(this listing)* | PumpkinMC (`0.3.1+26.4.1-26.70`, Rust WASM) | [GitHub](https://github.com/andreisugu/stonyperms-pumpkin) |
| **StonyPerms Gate** | Minekube Gate Proxy Hub (Go) | [GitHub](https://github.com/andreisugu/stonyperms-gate) |
| **StonyPerms Velocity** | Velocity Proxy Hub & Bridge (Java) | [GitHub](https://github.com/andreisugu/stonyperms-java) |
| **StonyPerms Paper** | Paper / Folia Server (Vault + PlaceholderAPI) | [GitHub](https://github.com/andreisugu/stonyperms-java) |
| **StonyPerms Fabric** | Fabric / Quilt Server (`fabric-permissions-api`) | [GitHub](https://github.com/andreisugu/stonyperms-java) |
| **StonyPerms NeoForge** | NeoForge Server (`PermissionAPI`) | [GitHub](https://github.com/andreisugu/stonyperms-java) |

---

## Links & Support

- **Web Editor & Wiki:** [stonyperms.192015145.xyz](https://stonyperms.192015145.xyz/)
- **Source & Docs:** [github.com/andreisugu/stonyperms-pumpkin](https://github.com/andreisugu/stonyperms-pumpkin)
- **Install & Parity Matrix:** [docs/install.md](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/docs/install.md) · [docs/parity.md](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/docs/parity.md)
- **Community Discord:** [discord.gg/hMpK3QpXKn](https://discord.gg/hMpK3QpXKn)
