<div align="center">

<h1>
  <img src="docs/assets/golem-gem.svg" alt="StonyPerms golem gem" width="160" height="160" /><br />
  StonyPerms Pumpkin
</h1>

**StonyPerms adapter for [PumpkinMC](https://pumpkinmc.org) — answer Pumpkin permission checks from Gate or Velocity over HTTP, or from the canonical JSON or SQLite backend in standalone mode.**

<p>
  <a href="https://github.com/andreisugu/stonyperms-pumpkin/actions/workflows/ci.yml"><img src="https://github.com/andreisugu/stonyperms-pumpkin/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/andreisugu/stonyperms-pumpkin/releases"><img src="https://img.shields.io/github/v/release/andreisugu/stonyperms-pumpkin?style=flat-square&label=Release" alt="Latest Release" /></a>
  <img src="https://img.shields.io/badge/Rust-2024-000000?style=flat-square&logo=rust" alt="Rust 2024" />
  <a href="https://stonyperms.192015145.xyz/"><img src="https://img.shields.io/badge/StonyPermsWeb-Live_Demo-94df03?style=flat-square&logoColor=181a1f" alt="StonyPermsWeb" /></a>
  <img src="https://img.shields.io/badge/Pumpkin-0.3.1%2B26.4.1--26.70-orange?style=flat-square" alt="Pumpkin 0.3.1+26.4.1-26.70" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg?style=flat-square" alt="Apache 2.0" /></a>
  <a href="https://discord.gg/hMpK3QpXKn"><img src="https://img.shields.io/badge/Discord-Join_the_Suite-5865F2?style=flat-square&logo=discord&logoColor=white" alt="Discord" /></a>
</p>

<p>
  <a href="#-quick-start">Quick Start</a> •
  <a href="#-stonyperms-family">Family</a> •
  <a href="#documentation">Docs</a> •
  <a href="#bridge-mode">Bridge Mode</a> •
  <a href="#standalone-mode">Standalone Mode</a> •
  <a href="#commands">Commands</a> •
  <a href="#parity-summary">Parity</a> •
  <a href="#build">Build</a>
</p>

<a href="https://stonyperms.192015145.xyz/editor?demo=1">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/andreisugu/stonyperms-gate/main/docs/assets/stonyperms-web-editor-light.png" />
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/andreisugu/stonyperms-gate/main/docs/assets/stonyperms-web-editor.png" />
    <img src="https://raw.githubusercontent.com/andreisugu/stonyperms-gate/main/docs/assets/stonyperms-web-editor.png" alt="StonyPermsWeb Permissions Editor — click to try the interactive demo" width="880" />
  </picture>
</a>
<br />
<sub><em><strong>StonyPermsWeb</strong> Editor (available via <code>/stonyperms editor</code> with live save in bridge mode or portable snapshot codes in standalone mode) — <a href="https://stonyperms.192015145.xyz/editor?demo=1">launch interactive demo</a></em></sub>

</div>

---

## 🚀 Quick Start

Get StonyPerms running on **PumpkinMC `0.3.1+`** in 3 steps:

1. **Download the `.wasm` plugin**
   Grab `stonyperms-pumpkin-<version>.wasm` from [Releases](https://github.com/andreisugu/stonyperms-pumpkin/releases/latest) and drop it into `<pumpkin>/plugins/`.
   *(Want local SQLite instead of JSON? Download `stonyperms-pumpkin-<version>-sqlite.wasm` from the same [GitHub Release](https://github.com/andreisugu/stonyperms-pumpkin/releases/latest) or build with `--features sqlite`.)*
2. **Required extra step (Pumpkin `0.3.1+` / headless servers) — pre-approve plugin permissions**
   Add this to `pumpkin.toml` so Pumpkin loads the plugin automatically instead of pausing for a console prompt:
   ```toml
   [plugins.overrides."stonyperms-pumpkin"]
   allowed_permissions = ["http.outbound", "fs.read.data", "fs.write.data"]
   ```
3. **Start Pumpkin & verify**
   First boot creates `<pumpkin>/plugins/data/stonyperms-pumpkin/config.toml` in **`standalone`** mode (local JSON storage) — ready right away. Look for `StonyPerms Pumpkin adapter loaded` in the logs and run `/stonyperms status` (or `/sp status`) in console.
   *(Note: Both standalone and bridge modes register `/stonyperms` and `/sp` — Gate uses `/spg` and Velocity uses `/spv` so proxy and backend commands never collide. Operators at permission level 3–4 have automatic admin access.)*
- **Connecting to Gate or Velocity?** In `config.toml`, change `mode = "bridge"`, set `server_name`, `[api].base_url`, and `[api].token_file` (pointing to your hub's read token, or set env var `STONYPERMS_TOKEN`), and restart.

> Looking for **Gate**, **Velocity**, **Paper / Folia**, **Fabric / Quilt**, or **NeoForge**? See [`stonyperms-gate` Quick Start](https://github.com/andreisugu/stonyperms-gate#-quick-start) or [`stonyperms-java` Quick Start](https://github.com/andreisugu/stonyperms-java#-quick-start).

---

## 🔄 Migrating from LuckPerms

Moving an existing Minecraft community onto PumpkinMC? StonyPerms Pumpkin imports standard LuckPerms `/lp export` bundles (`.json` and `.json.gz`) natively in standalone mode — or syncs directly from an already-migrated Gate or Velocity hub:

```text
# 1. On your existing LuckPerms server:
/lp export lp-migration

# 2. Copy lp-migration.json.gz into plugins/data/stonyperms-pumpkin/exports/ and run:
/stonyperms import luckperms lp-migration.json.gz --replace
```

The `/stonyperms` CLI provides broad LuckPerms-style command compatibility for migration and common administration (`creategroup`, `listgroups`, `createtrack`, `user`/`group`/`track`/`log`, `settemp`, `addtemp`, `promote`/`demote`, `clone`, `clear`, `bulkupdate`, `verbose`, `tree`).

> **Supported Versions Policy:** StonyPerms targets the modern Minecraft era: **PumpkinMC 0.3.1+** on `26.4.1` Java / `1.26.70` Bedrock (following Pumpkin's host WIT version), plus **Minecraft 26.4.1+ / Java 25+** on Paper/Folia, Fabric/Quilt, and NeoForge, with **Minekube Gate** and **Velocity 4.4+** following their own host versions. Legacy Minecraft `1.8`–`1.21` backports are not supported today and are not a committed roadmap item; a low-priority Paper/Folia compatibility investigation is tracked internally. If you need older versions today, LuckPerms remains the right choice for that line.

---

## 💎 StonyPerms Family

StonyPerms is one unified permissions suite across proxies and Minecraft server platforms — sharing a single [specification](https://github.com/andreisugu/stonyperms-gate/tree/main/spec), interoperable `JSON` / `SQLite` / `MariaDB` / `PostgreSQL` storage, live HTTP + SSE sync, and the [**StonyPermsWeb**](https://stonyperms.192015145.xyz/) editor & wiki.

| Variant | Platforms | Role | Repository | Downloads & Listing |
| :--- | :--- | :--- | :--- | :--- |
| **StonyPerms Gate** | Minekube Gate (`Go 1.26`) | Proxy Hub, Reference Engine, Canonical `spec/` & `web/` | [`andreisugu/stonyperms-gate`](https://github.com/andreisugu/stonyperms-gate) | [Releases](https://github.com/andreisugu/stonyperms-gate/releases/latest) · [StoreFront](https://github.com/andreisugu/stonyperms-gate/blob/main/docs/storefront/gate.md) |
| **StonyPerms Velocity** | Velocity `4.4.x` (`Java 25`) | Proxy Hub (HTTP/SSE + Web UI) or Bridge | [`andreisugu/stonyperms-java`](https://github.com/andreisugu/stonyperms-java) (`:velocity`) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) · [Nightly](https://github.com/andreisugu/stonyperms-java/releases/tag/nightly) · [StoreFront](https://github.com/andreisugu/stonyperms-java/blob/main/docs/storefront/velocity.md) |
| **StonyPerms Paper** | Paper & **Folia** `26.4.1` (`Java 25`) | Bridge or Standalone (`Vault` + `PlaceholderAPI`) | [`andreisugu/stonyperms-java`](https://github.com/andreisugu/stonyperms-java) (`:paper`) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) · [Nightly](https://github.com/andreisugu/stonyperms-java/releases/tag/nightly) · [StoreFront](https://github.com/andreisugu/stonyperms-java/blob/main/docs/storefront/paper.md) |
| **StonyPerms Fabric** | Fabric & **Quilt** `26.4.1` (`Java 25`) | Bridge or Standalone (`fabric-permissions-api`) | [`andreisugu/stonyperms-java`](https://github.com/andreisugu/stonyperms-java) (`:fabric`) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) · [Nightly](https://github.com/andreisugu/stonyperms-java/releases/tag/nightly) · [StoreFront](https://github.com/andreisugu/stonyperms-java/blob/main/docs/storefront/fabric.md) |
| **StonyPerms NeoForge** | NeoForge `26.4.1` (`Java 25`) | Bridge or Standalone (`stonyperms:handler`) | [`andreisugu/stonyperms-java`](https://github.com/andreisugu/stonyperms-java) (`:neoforge`) | [Latest](https://github.com/andreisugu/stonyperms-java/releases/latest) · [Nightly](https://github.com/andreisugu/stonyperms-java/releases/tag/nightly) · [StoreFront](https://github.com/andreisugu/stonyperms-java/blob/main/docs/storefront/neoforge.md) |
| **StonyPerms Pumpkin** *(this repo)* | PumpkinMC `0.3.1` (`26.4.1` Java / `1.26.70` Bedrock, Rust WASM) | Bridge or Standalone (`JSON` / `SQLite`) | **[`andreisugu/stonyperms-pumpkin`](https://github.com/andreisugu/stonyperms-pumpkin)** | [Latest](https://github.com/andreisugu/stonyperms-pumpkin/releases/latest) · [Nightly](https://github.com/andreisugu/stonyperms-pumpkin/releases/tag/nightly) · [StoreFront](docs/storefront/pumpkin.md) |
| **StonyPermsWeb** | Browser (Embedded + GitHub Pages) | Live Permissions Editor, Verbose & Tree Viewer, Wiki | [`stonyperms-gate/web`](https://github.com/andreisugu/stonyperms-gate/tree/main/web) | [Open Live App](https://stonyperms.192015145.xyz/) |

---

## Status

The family's web suite — permissions editor, wiki, and interactive demo — is live at
[**stonyperms.192015145.xyz**](https://stonyperms.192015145.xyz/), served on GitHub Pages from
[`stonyperms-gate`'s `web/`](https://github.com/andreisugu/stonyperms-gate/tree/main/web) directory.
`/stonyperms editor` opens a session there in both modes. In bridge mode it asks the Gate or
Velocity hub at `bridge.url` for a live-save link. In standalone mode it uses zero-knowledge
`SP1E` E2E-encrypted ephemeral paste links (`#p={id}.{key}`) via `standalone.web_paste_url`
(default `https://stonyperms-paste.192015145.xyz`, self-hostable over `https://` or loopback
`http://`, or opted out with `""` / `"disabled"` / `"none"` / `"off"`): the AES-256-GCM key stays
in the URL `#fragment` (or the `p1_` code), so plaintext never hits the relay. Saving in the
browser yields a short `/stonyperms applyedits p1_{id}.{key}` code (or a portable `sp1_`/`sp2_`
code when the relay is disabled or unreachable). If the paste relay is disabled or unreachable,
sessions automatically fall back to inline `#data=sp1_...` links (up to 64 KiB decompressed),
rendered in-game with clickable `[Open Web Editor] [Copy URL]` buttons (and as a raw URL in
console). Long portable codes can still be saved as `imports/<name>.spedit` under the plugin data
folder and applied with `/stonyperms applyedits file <name>`. `/stonyperms tree` and
`/stonyperms verbose paste` use the same `SP1E` + inline fallback flow.

The adapter is intentionally a **WASM component**, matching Pumpkin's plugin ABI
(`pumpkin:plugin@0.2.x`). It requests only `http.outbound`, `fs.read.data`, and
`fs.write.data`.

## Documentation

| Document | Contents |
| :--- | :--- |
| [docs/install.md](docs/install.md) | Install the `.wasm`, requested permissions, config location, token provisioning, verification, troubleshooting |
| [docs/configuration.md](docs/configuration.md) | Every config key with type/default/meaning, bridge vs standalone, credential resolution order, security notes |
| [docs/architecture.md](docs/architecture.md) | Component diagram, request/permission flow, cache and stale policy, command flow, limitations |
| [docs/parity.md](docs/parity.md) | Capability matrix against the Paper / Folia, Fabric / Quilt, and NeoForge adapters, including every current gap |
| [docs/versioning.md](docs/versioning.md) | The one version number shared with `stonyperms-gate` and `stonyperms-java`: derived from the tag, never stored, and how to release it |
| [docs/storefront/README.md](docs/storefront/README.md) | Auto-updated Pumpkin Market / storefront description (`pumpkin.md`) and PNG icon/banner assets |

## Bridge mode

```toml
# <pumpkin>/plugins/data/stonyperms-pumpkin/config.toml
config_version = 2
mode = "bridge"
server_name = "pumpkin"
apply_to_ops = true
default_actor = "pumpkin"

[bridge]
url = "http://127.0.0.1:8737"
token_file = "/etc/stonyperms/read.token"   # or token = "..." / STONYPERMS_TOKEN
write_enabled = false
fail_closed = true
use_stale_on_error = true
refresh_seconds = 30
stale_grace_seconds = 300
sse_enabled = false          # bounded /v1/events poll, see docs/parity.md gap 1
sse_poll_seconds = 5

[chat]
enabled = false
format = "{prefix}{name}{suffix}&r&7: &f{message}"

[display]
enabled = false
```

The adapter subscribes to no Gate-owned files and never reads StonyPerms storage
in bridge mode. It caches evaluated snapshots per **player UUID + context set**
(`server`, `world`) and overrides Pumpkin's `PlayerPermissionCheckEvent` only for
nodes with a defined value. Unmanaged nodes keep Pumpkin's own defaults.
For PumpkinMC's built-in command nodes (`minecraft:command.<cmd>`, using a colon,
and `banip`/`pardonip` without hyphens), StonyPerms checks the exact
`minecraft:command.<cmd>` node first and falls back to `minecraft.command.<cmd>`
(dot, mapping `banip` → `ban-ip` and `pardonip` → `pardon-ip`) only when the exact
node evaluates to `undefined`, so shared cross-network rules work seamlessly
alongside Paper and Fabric `VanillaPermissions`. Because Pumpkin's plugin API exposes `Server::get_all_permissions()`
(WIT `get-all-permissions`), autocomplete suggests StonyPerms' own nodes, every
permission registered by Pumpkin or an installed plugin, nodes stored in your
groups/users (standalone), and nodes actually observed in
`PlayerPermissionCheckEvent` (use `/sp verbose record` to discover checks that
have not fired yet). The same merged vocabulary feeds editor/tree sessions and
backend catalog reports so plugin-registered nodes such as StonyObelisks'
`command.menu`/`command.warp` appear even when their manager short-circuits the
permission check. Pumpkin's WIT v0.2 API exposes `reload-commands-for-everyone` on the host context
(whole-server, no per-player variant), so the adapter resends command trees after snapshot
refreshes store new or changed data — and after failed refreshes — mirroring the Java
adapters' mid-session `updateCommands()` resync; root literals filtered from the
spawn-time packet reappear without reconnecting.

## Standalone mode

`mode = "standalone"` runs the canonical engine and JSON storage in-process, with
no Gate and no HTTP: permission checks, `/stonyperms check`, and every `user`/`group`/
`track` read and write answer from the files below. `Runtime` owns one backend, so
the command surface is identical in both modes — see
[crates/stonyperms-pumpkin/src/runtime.rs](crates/stonyperms-pumpkin/src/runtime.rs).

A write against a name that has no record answers `user_not_found`, exactly like the
Paper / Folia and Fabric / Quilt bridge (`withOnlineAutoEnsure` only creates a record for a player who is
online). Offline pre-creation is available through `POST /v1/users` with
`createOffline`; the local store reproduces Gate's identifier for it (UUID v3 over
`OfflinePlayer:<name>` in the DNS namespace) but the console surface does not expose it.

Records written in standalone mode carry expiry: parent links, permission nodes,
metadata, and affixes all store the duration the temp verb passes, `unsettemp` removes
only a temporary permission node and leaves a permanent one alone, metadata priority is
stored and used for tie-breaking, and a record whose expiry has passed is ignored by
evaluation. `unsettemp` applies to permission nodes and metadata alike, removing only an
expiring value and leaving a permanent one in place instead of
being stored without the duration. Standalone web sessions use the zero-knowledge `SP1E` paste relay by default:
`/stonyperms editor`, `/stonyperms tree`, and `/stonyperms verbose paste` upload an
AES-256-GCM-encrypted blob to `standalone.web_paste_url` (default
`https://stonyperms-paste.192015145.xyz`; opt out with `""` / `"disabled"` / `"none"` / `"off"`,
or point at a self-hosted relay) and keep the decryption key inside the URL `#fragment`
(`#p={id}.{key}`). `/stonyperms applyedits <p1_...|sp1_...|sp2_...|file <name>>` fetches and
decrypts short `p1_` codes locally, or applies portable `sp1_`/`sp2_` codes and
`imports/<name>.spedit` files offline. If the relay is disabled or unreachable, links
automatically fall back to inline `#data=sp1_...` URLs (up to 64 KiB decompressed) with clickable
`[Open Web Editor] [Copy URL]` buttons in-game. Run `/stonyperms reloadconfig` to hot-reload
web URLs, chat/display settings, IPC allowlists, and bridge failure/stale/OP policy without
restarting; structural changes are reported as restart-required.

The default layout is the canonical atomic JSON used by Gate and the Java bridge:

```text
data/
  groups.json
  tracks.json
  logs.json
  users/<uuid>.json
```

`/stonyperms export [name]` writes the whole store as Gate's own `ExportBundle` into
`exports/` —
`schemaVersion`, `exportedAt`, `exportedBy`, `groups`, `tracks`, `users`, with the records and
json tags Gate and the Java bridge already read from their files. The name follows Gate's
rules: `.json` is appended unless it already ends in `.json` or `.gz`, a `.gz` name is
gzip-compressed, and a name holding a path separator or `..` is refused.
`/stonyperms import <name> [--replace]` reads it back, trying `<name>`, `<name>.json`, then
`<name>.json.gz`. Without `--replace` the bundle merges over what is stored; with it, every
group, track, and user the file does not carry is deleted, and the `default` group always
survives. A backup therefore moves between Gate, the bridge, and this plugin with no
conversion step.

`standalone.storage_type` selects the store. `sqlite` writes Gate's relational schema —
the same 16 prefixed tables, columns, ordering, and `contexts` encoding — so Gate and the
Java bridge can open the file this plugin wrote:

```toml
mode = "standalone"

[standalone]
storage_type = "sqlite"          # requires a build with the `sqlite` cargo feature
storage_dir = "data"             # holds stonyperms.db unless storage_file overrides
storage_file = "stonyperms.db"   # Gate's default file name
table_prefix = "stonyperms_"     # Gate's default table prefix
```

The SQLite backend sits behind the optional `sqlite` feature because it compiles SQLite's C
sources: the default build stays pure Rust, needs no C toolchain, and keeps `cargo build`,
`cargo test`, and `cargo clippy` C-free. Either way the database is opened with
`journal_mode=DELETE` and `locking_mode=NORMAL` — never WAL, which would need `mmap` on a
`-shm` file that a WASI guest does not have — so one process must own the file.

`mysql`, `mariadb`, and `postgres`/`postgresql` are rejected with an explicit error: the
component imports no `wasi:sockets` interface, so no TCP connection is expressible on any
host. Run Gate with that backend and use `mode = "bridge"` instead.

## Commands

Both modes register `/stonyperms` and `/sp` (Gate uses `/spg`; Velocity uses `/spv`).
The tree is visible when the sender holds any Gate-compatible StonyPerms command node;
operators at permission level 3 or 4 always pass as a break-glass fallback. Admin and
write nodes work in either spelling (`stonyperms.admin` / `stonyperms-pumpkin:admin`,
likewise for write), and fine-grained nodes such as `stonyperms.info`, `stonyperms.check`,
or `stonyperms.user` authorize their corresponding commands. Mutating routes also
require the write tier to be enabled:

```text
/stonyperms status | info | health | help              connection, revision, policy
/stonyperms refresh [player]                           re-fetch evaluated snapshots
/stonyperms check <player|uuid> <permission>           authoritative single check
/stonyperms reload [remote]                            data/cache reload only (remote asks hub)
/stonyperms reloadconfig                               apply safe config changes, then reload data
/stonyperms sync | networksync                         authoritative store/hub reload + refresh
/stonyperms search <query> [page]                      matching nodes and parents
/stonyperms bulkupdate <scope> <update|delete> ...     mass edit, preview by default
/stonyperms verbose [record|stop|paste|show]           why a node resolved the way it did
/stonyperms export [name] | import <name> [--replace]  Gate-format backup and restore
/stonyperms log [limit] [targetType=|target=|actor=]   audit trail
/stonyperms editor | tree [root] | applyedits <code|file <name>>   StonyPermsWeb sessions (live, SP1E, or portable)
/stonyperms user <target> ...                          info|groups|parents|perms|permission|
                                                       parent|meta|prefix|suffix|add|remove|
                                                       setprimary|promote|demote|clear
                                                       (parent also takes settrack|cleartrack)
/stonyperms group <list|name> ...                      info|members|create|delete|setweight|
                                                       displayname|permission|parent|meta|
                                                       prefix|suffix
/stonyperms track <list|name> ...                      info|create|delete|set
```

In bridge mode, writes need `api.write_enabled` plus a write token distinct from the
read token. In standalone mode writes go directly to the local store and can be
disabled with `standalone.write_enabled = false`; non-operator players need the
matching command or subtree node (for example `stonyperms.user` for user mutations),
or generic write/admin in either spelling (`stonyperms.write` / `stonyperms.admin`
or `stonyperms-pumpkin:write` / `stonyperms-pumpkin:admin`). Operators pass.
Durations (`30d`, `12h`, `30d12h`, `permanent`) and contexts (`server=lobby`)
are accepted wherever the Paper / Folia and Fabric / Quilt bridge accepts them.
Parent links, permission nodes, metadata, and affixes all store expiry in standalone
mode.

## Parity summary

| Area | Pumpkin | Paper / Folia / Fabric / Quilt bridge |
| :--- | :--- | :--- |
| Permission evaluation, contexts, ETag caching, credential model | Yes | Yes |
| `fail_closed` / stale-grace policy | Yes | Yes |
| `/stonyperms` diagnostics and the full `user`/`group`/`track` trees | Yes | Yes |
| Write tier | Yes; bridge `api.write_enabled` + token, standalone `standalone.write_enabled`, plus the matching command/subtree node or write/admin in either spelling (operators pass) | Yes, plus matching Gate command/subtree nodes or `stonyperms.write` |
| Standalone JSON storage | Yes, with expiry | Yes, with expiry |
| Standalone SQLite storage (`sqlite` feature) | Yes, Gate's schema; `mysql`/`mariadb`/`postgres` refused | Yes, via HikariCP |
| Export / import | Yes, Gate's `ExportBundle` in `.json`/`.json.gz`, interchangeable both ways | Yes, same files |
| Editor / tree sessions (`editor`, `tree`, `applyedits`) | Yes — live save in bridge mode; zero-knowledge `SP1E` `#p=...` / `p1_...` codes with inline `#data=sp1_...` fallback, `sp1_`/`sp2_` codes, and `.spedit` files in standalone | Yes |
| Audit log and chat/display formatting | Yes in both modes | Yes |
| Third-party plugin API | Allowlisted IPC with separate read/write consent, admin reads, user/group/track mutations, `bulkUpdate`, and `reload`; no push events | In-process `StonyPermsAPI` + change listeners |
| Live SSE updates (`/v1/events`) | Yes, as a bounded poll: one request per `api.sse_poll_seconds`, body dropped after at most 250 ms, off by default — 0.55-1.1 s propagation at a 1 s poll against 28-29 s for polling alone. A held body stalls this plugin's dispatch, so the polling form is deliberate — see [docs/parity.md](docs/parity.md) | Yes |
| Standalone network SQL, placeholders | No | Yes (SQL, PAPI) |
| Vault, PlaceholderAPI | Not applicable on Pumpkin | Yes |

The full matrix, per-item reasoning, and the ordered gap list live in
[docs/parity.md](docs/parity.md), which is generated from [`parity.toml`](parity.toml).
`cargo test --workspace` fails when the document and its source disagree, or when a
claim points at a file, test, heading, or workflow job that is no longer there. Change a
claim in `parity.toml`, then run
`REGENERATE=1 cargo test -p stonyperms-core --test parity` to rewrite the document.

## Build

```bash
rustup target add wasm32-wasip3
cargo build -p stonyperms-pumpkin --release --target wasm32-wasip3
cp target/wasm32-wasip3/release/stonyperms_pumpkin.wasm <pumpkin>/plugins/
```

The command above builds the pure-Rust default. To include `storage_type = "sqlite"`, add
`--features sqlite` and point the `cc` crate at [wasi-sdk](https://github.com/WebAssembly/wasi-sdk)
(35 or newer), because SQLite is compiled from C for the target:

```bash
export CC_wasm32_wasip3=$HOME/wasi-sdk-35/bin/clang
export AR_wasm32_wasip3=$HOME/wasi-sdk-35/bin/llvm-ar
export CFLAGS_wasm32_wasip3="--sysroot=$HOME/wasi-sdk-35/share/wasi-sysroot"
cargo build -p stonyperms-pumpkin --release --target wasm32-wasip3 --features sqlite
```

Run host-side tests with `cargo test --workspace`, and add `--features sqlite` to exercise
the SQLite store against a real database file (bundled SQLite compiles for the host too). The conformance fixtures in
`spec/` are shared with `stonyperms-gate` and `stonyperms-java`; keep
`spec/SHA256SUMS` verified in CI.

CI (`.github/workflows/ci.yml`) enforces `cargo fmt --check`,
`cargo clippy -p stonyperms-core -p stonyperms-pumpkin --all-targets -- -D warnings`,
`cargo test --workspace`, the `wasm32-wasip3` release build, and
`sha256sum -c spec/SHA256SUMS`. `scripts/sync-spec.sh` mirrors the canonical spec
from `stonyperms-gate` and regenerates `spec/SHA256SUMS`; a `v*` tag runs
`.github/workflows/release.yml`, which publishes the `.wasm` and a `SHA256SUMS`
manifest to GitHub Releases.

Every successful `main` build also republishes the rolling
[`nightly`](https://github.com/andreisugu/stonyperms-pumpkin/releases/tag/nightly)
prerelease, carrying both components — the default `stonyperms_pumpkin.wasm` and
the `sqlite`-enabled `stonyperms_pumpkin-sqlite.wasm`. It is for testing the tip
of `main`, not for production; see [docs/install.md](docs/install.md#nightly-builds).

## Layout

| Crate | Purpose |
| :--- | :--- |
| `crates/stonyperms-core` | Models, resolver, snapshot cache, HTTP client, config, standalone engine/storage |
| `crates/stonyperms-pumpkin` | Pumpkin plugin, WASI transport, events, `/stonyperms` commands |

## Community

Setup questions, bug reports, and feature requests are welcome on Discord:
**[discord.gg/hMpK3QpXKn](https://discord.gg/hMpK3QpXKn)**

## License

Apache-2.0. See [LICENSE](LICENSE).
