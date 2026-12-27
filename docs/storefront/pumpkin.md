![StonyPerms Pumpkin](https://raw.githubusercontent.com/andreisugu/stonyperms-pumpkin/main/docs/assets/storefront-banner-pumpkin.png)

[![Latest Release](https://img.shields.io/github/v/release/andreisugu/stonyperms-pumpkin?style=flat-square&label=Release)](https://github.com/andreisugu/stonyperms-pumpkin/releases/latest)
[![Pumpkin Host](https://img.shields.io/badge/Pumpkin-0.3.1%2B26.4.1--26.70-f97316?style=flat-square)](https://pumpkinmc.org/)
[![Pumpkin API](https://img.shields.io/badge/Plugin_API-0.3.0%2B26.4--26.70-ea580c?style=flat-square)](https://docs.pumpkinmc.org/plugin-dev/introduction)
[![Rust](https://img.shields.io/badge/Rust_2024-1.100.1-000000?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![WASM Target](https://img.shields.io/badge/Target-wasm32--wasip3-7c3aed?style=flat-square)](https://docs.pumpkinmc.org/plugin-dev/introduction)
[![StonyPermsWeb](https://img.shields.io/badge/StonyPermsWeb-Live_Demo-94df03?style=flat-square&logoColor=181a1f)](https://stonyperms.192015145.xyz/)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue?style=flat-square)](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join_Support-5865F2?style=flat-square&logo=discord&logoColor=white)](https://discord.gg/hMpK3QpXKn)

**StonyPerms Pumpkin** is a WebAssembly permissions plugin (`wasm32-wasip3`, smoke-tested on Pumpkin `0.3.1+26.4.1-26.70` using v0.2 WIT / `pumpkin-plugin-api 0.3.0+26.4-26.70`) for **[PumpkinMC](https://pumpkinmc.org/)**. Run it **standalone** with canonical JSON or SQLite storage, or connect it in **bridge mode** to **StonyPerms Gate** or **StonyPerms Velocity** over HTTP.

[![StonyPermsWeb Editor](https://raw.githubusercontent.com/andreisugu/stonyperms-gate/main/docs/assets/stonyperms-web-editor.png)](https://stonyperms.192015145.xyz/editor?demo=1)

---

## Migrating from LuckPerms

Export from LuckPerms (`/lp export lp-migration`), copy `lp-migration.json.gz` into `plugins/data/stonyperms-pumpkin/exports/`, and run `/stonyperms import luckperms lp-migration.json.gz --replace`. Groups, weights, prefixes/suffixes, contexts, regex `r=` nodes, temporary expiries, tracks, and users import natively, and `/stonyperms` mirrors LuckPerms' full CLI command tree.

> **Supported Versions Policy:** StonyPerms targets the modern Minecraft era: **PumpkinMC 0.3.1+26.4.1-26.70** on `26.4.1` Java / `1.26.70` Bedrock (following Pumpkin's host WIT version), plus **Minecraft 26.4.1+ / Java 25+** on Paper/Folia, Fabric/Quilt, and NeoForge, with Minekube Gate and Velocity following their own host versions. Legacy Minecraft `1.8`–`1.21` backports are not supported today and are not a committed roadmap item; a low-priority Paper/Folia compatibility investigation is tracked internally. If you need older versions today, LuckPerms remains the right tool for that line.

---

## Two Operating Modes

| Mode | Best For | Storage / Source of Truth |
| :--- | :--- | :--- |
| **`standalone`** *(default)* | Single PumpkinMC servers with zero proxy requirement | Canonical in-process engine backed by **JSON** (default, pure Rust) or **SQLite** (optional `stonyperms-pumpkin-<version>-sqlite.wasm` artifact) |
| **`bridge`** | Multi-server networks behind **StonyPerms Gate** or **StonyPerms Velocity** | Fetches evaluated snapshots over Bearer HTTP with `ETag` caching, optional bounded `/v1/events` polling, and `fail_closed` / stale-grace policies |

---

## Key Features

- **Native Pumpkin WASM Component:** Built cleanly for `wasm32-wasip3` against `pumpkin-plugin-api 0.3.0+26.4-26.70` and verified on Pumpkin `0.3.1+26.4.1-26.70` (Minecraft `26.4.1` Java / `1.26.70` Bedrock). Requests only minimal host capabilities: `http.outbound`, `fs.read.data`, and `fs.write.data`.
- **Full Spec Conformance:** Evaluates exact nodes, wildcards (`*`, `prefix.*`), explicit denials, shorthand expansion, regex (`r=...`), per-server/world contexts, inheritance weights, expiry, and tracks — verified against the shared cross-language conformance spec in CI.
- **Complete `/stonyperms` & `/sp` CLI:** Registers `/stonyperms` and `/sp` in both standalone and bridge modes (Gate uses `/spg`, Velocity uses `/spv`). Includes diagnostics (`status`, `info`, `health`, `check`, `verbose`, `search`), full `user` / `group` / `track` management, `bulkupdate` with preview, `log` audit trail, and `export` / `import` (`.json` & `.json.gz`) interchangeable with Gate and Java.
- **StonyPermsWeb Integration (Bridge & Standalone):** `/stonyperms editor`, `/stonyperms tree`, `/stonyperms verbose paste`, and `/stonyperms applyedits` open [StonyPermsWeb](https://stonyperms.192015145.xyz/) with clickable chat buttons — using Live Save through your Gate or Velocity hub in bridge mode, or **SP1E zero-knowledge AES-256-GCM encrypted links** (short `p1_` apply codes, key kept strictly in the browser `#fragment`, self-hostable or opt-out via `web_paste_url = ""`) with automatic offline `sp1_`/`sp2_` + `.spedit` fallback in standalone mode.
- **Two Ready-to-Drop Artifacts (Versioned & Nightly):**
  - `stonyperms-pumpkin-<version>.wasm` (nightly: `stonyperms_pumpkin.wasm`) — pure Rust, supports `bridge` and `standalone` JSON.
  - `stonyperms-pumpkin-<version>-sqlite.wasm` (nightly: `stonyperms_pumpkin-sqlite.wasm`) — adds `standalone.storage_type = "sqlite"` using Gate's exact 16-table schema.

---

## Installation & Quick Start

1. Download `stonyperms-pumpkin-<version>.wasm` (or `stonyperms-pumpkin-<version>-sqlite.wasm` if you want standalone SQLite) from [GitHub Releases](https://github.com/andreisugu/stonyperms-pumpkin/releases/latest) (or the [rolling nightly](https://github.com/andreisugu/stonyperms-pumpkin/releases/tag/nightly)).
2. Copy the `.wasm` file into your Pumpkin server's `plugins/` directory.
3. Start Pumpkin once to generate `plugins/data/stonyperms-pumpkin/config.toml`.

### Bridge Example (`plugins/data/stonyperms-pumpkin/config.toml`)

```toml
mode = "bridge"
server_name = "pumpkin"

[bridge]
url = "http://127.0.0.1:8737"
token_file = "/etc/stonyperms/read.token"
write_enabled = false
fail_closed = true
use_stale_on_error = true
refresh_seconds = 30
stale_grace_seconds = 300
sse_enabled = false
sse_poll_seconds = 5
```

### Standalone Example (`plugins/data/stonyperms-pumpkin/config.toml`)

```toml
mode = "standalone"

[standalone]
storage_type = "json" # or "sqlite" with stonyperms-pumpkin-<version>-sqlite.wasm
storage_dir = "data"
```

---

## StonyPerms Family

| Variant | Platform | Downloads |
| :--- | :--- | :--- |
| **StonyPerms Pumpkin** *(this listing)* | PumpkinMC (`0.3.1+26.4.1-26.70`, Rust WASM) | [Latest](https://github.com/andreisugu/stonyperms-pumpkin/releases/latest) · [Nightly](https://github.com/andreisugu/stonyperms-pumpkin/releases/tag/nightly) |
| **StonyPerms Gate** | Minekube Gate Proxy Hub (Go) | [Latest](https://github.com/andreisugu/stonyperms-gate/releases/latest) |
| **StonyPerms Velocity** | Velocity Proxy Hub & Bridge (Java) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) |
| **StonyPerms Paper** | Paper / Folia Server (Vault + PlaceholderAPI) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) |
| **StonyPerms Fabric** | Fabric / Quilt Server (`fabric-permissions-api`) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) |
| **StonyPerms NeoForge** | NeoForge Server (`PermissionAPI`) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) |

---

## Links & Support

- **Web Editor & Wiki:** [stonyperms.192015145.xyz](https://stonyperms.192015145.xyz/)
- **Source & Docs:** [github.com/andreisugu/stonyperms-pumpkin](https://github.com/andreisugu/stonyperms-pumpkin)
- **Install & Parity Matrix:** [docs/install.md](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/docs/install.md) · [docs/parity.md](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/docs/parity.md)
- **Community Discord:** [discord.gg/hMpK3QpXKn](https://discord.gg/hMpK3QpXKn)
