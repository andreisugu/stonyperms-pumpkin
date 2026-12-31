# Installing StonyPerms Pumpkin

The adapter is a **WebAssembly component** loaded by [PumpkinMC](https://pumpkinmc.org).
It answers Pumpkin permission checks from a Gate snapshot cache and adds a
`/stonyperms` command for diagnostics.

## Requirements

| Requirement | Detail |
| :--- | :--- |
| Pumpkin server | Pumpkin `0.3.0+` / `0.3.1+26.4.1-26.70` with the WASM plugin host (v0.2 WIT) |
| Component target | `wasm32-wasip3` — the released `.wasm` is built for it |
| Gate or Velocity proxy | Optional for `bridge` mode: [`stonyperms-gate`](https://github.com/andreisugu/stonyperms-gate) or [`stonyperms-java`](https://github.com/andreisugu/stonyperms-java) Velocity with the HTTP API enabled |
| Network | Outbound HTTP from the Pumpkin host to the hub API (`http.outbound`) in bridge mode |
| Disk | Read/write access to the plugin data folder (`fs.read.data`, `fs.write.data`) |

Both `bridge` mode (backed by Gate or Velocity) and `standalone` mode (local JSON store, or local SQLite store with the `-sqlite` artifact) are supported. See [parity.md](parity.md).

## Permissions requested by the component

The component declares three host permissions in its plugin metadata:

| Permission | Why it is needed |
| :--- | :--- |
| `http.outbound` | `GET /v1/players/{uuid}`, `POST /v1/players/batch`, `POST /v1/check` against the Gate API in bridge mode, and optional zero-knowledge `SP1E` paste uploads/fetches against `standalone.web_paste_url` in standalone mode |
| `fs.read.data` | Read `config.toml` and, when configured, the token files |
| `fs.write.data` | Create `config.toml` with defaults on first start |

No other host capability is requested: there is no filesystem access outside the
plugin data folder and no inbound listener.

### Pre-approving permissions for headless servers (`pumpkin.toml`)

On Pumpkin `0.3.1+` (and headless `0.3.0+` servers without an interactive TTY), pre-approve the
plugin's permissions in `pumpkin.toml` so it loads without blocking on a console prompt:

```toml
[plugins.overrides."stonyperms-pumpkin"]
allowed_permissions = ["http.outbound", "fs.read.data", "fs.write.data"]
```

## Install

1. Download the release asset `stonyperms-pumpkin-<version>.wasm` (or
   `stonyperms-pumpkin-<version>-sqlite.wasm` if you want standalone SQLite
   storage; or build from source, see below) and place it in the Pumpkin plugin
   directory:

   ```bash
   cp stonyperms-pumpkin-<version>.wasm <pumpkin>/plugins/stonyperms-pumpkin.wasm
   ```

   The file name is free-form; Pumpkin reads the component metadata
   (`stonyperms-pumpkin`) from the artifact. The crate output is
   `stonyperms_pumpkin.wasm`; release assets are the same bytes renamed to
   `stonyperms-pumpkin-<version>.wasm` (and `stonyperms-pumpkin-<version>-sqlite.wasm`
   when built with `--features sqlite`).

2. Start Pumpkin once so the component can create its default configuration:

   ```text
   <pumpkin>/plugins/data/stonyperms-pumpkin/config.toml
   ```

3. Fresh installs default to `mode = "standalone"` and need no token. If you are
   connecting to Gate or Velocity in `mode = "bridge"`, provision a read token (see
   below), point `config.toml` at it, and restart. On success the server log contains:

   ```text
   StonyPerms Pumpkin adapter loaded
   ```

## Build from source

```bash
rustup target add wasm32-wasip3
cargo build -p stonyperms-pumpkin --release --target wasm32-wasip3
cp target/wasm32-wasip3/release/stonyperms_pumpkin.wasm <pumpkin>/plugins/
```

The workspace pins Rust `1.100.1` in `rust-toolchain.toml`, so a plain `cargo`
invocation installs the right toolchain automatically.

## Nightly builds

Every successful CI run on `main` republishes the rolling
[`nightly` release](https://github.com/andreisugu/stonyperms-pumpkin/releases/tag/nightly)
with the component built from that commit. Two assets are attached, so pick the
one that matches the features you need:

| Asset | Built with | Use it when |
| :--- | :--- | :--- |
| `stonyperms_pumpkin.wasm` | default, pure Rust | `storage_type = "json"`, or bridge mode |
| `stonyperms_pumpkin-sqlite.wasm` | `--features sqlite` | `storage_type = "sqlite"` |

Both are `wasm32-wasip3` components. The release body carries the commit short
SHA and subject, the UTC build date, a link to the workflow run, and the SHA-256
of each asset; a `SHA256SUMS` manifest is attached for `sha256sum -c`.

`nightly` is a **prerelease** and never the repository's latest release, and it
is not meant for production. The assets and the body are replaced in place on
every `main` build, so a commit that passes CI but is broken in the field can
show up there before any `v*` release exists. Pin a versioned release for
anything you depend on.

## Config location

| Item | Path |
| :--- | :--- |
| Config file | `<pumpkin>/plugins/data/stonyperms-pumpkin/config.toml` |
| Standalone data directory | `<pumpkin>/plugins/data/stonyperms-pumpkin/data/` |
| Token files | Any path readable by the server; relative paths resolve against the config file's directory |

The file is created with defaults if missing and is never rewritten afterwards,
so hand edits survive restart. Every key is documented in
[configuration.md](configuration.md).

## Token provisioning (Gate side)

The adapter is a read-tier client. Issue a dedicated token on the Gate host and
treat it as a secret:

```bash
# On the Gate host, next to the stonyperms-gate config.
umask 077
head -c 32 /dev/urandom | base64 | tr -d '\n' > config/stonyperms-api.token
chmod 600 config/stonyperms-api.token
```

Then enable the scoped read API in the Gate plugin config (see the
`stonyperms-gate` documentation for the exact key names) and copy the token to
the Pumpkin host:

```bash
install -m 0600 /dev/stdin /etc/stonyperms/read.token <<< '<token>'
```

Point the adapter at it:

```toml
[api]
base_url = "http://127.0.0.1:8737"
token_file = "/etc/stonyperms/read.token"
```

Environment variables take highest precedence, followed by `token_file`, then inline `token`;
the full order is in [configuration.md](configuration.md#credential-resolution-order).

A read token must be **at least 16 characters**; the adapter rejects shorter
values at startup. Writes are off by default and, when enabled, require a second
token that differs from the read token.

## Verification

| Check | Command / expectation |
| :--- | :--- |
| Plugin loaded | Log line `StonyPerms Pumpkin adapter loaded` |
| Connection and cache | `/stonyperms status` — shows mode, server name, API base URL, revision, write state, cached player count |
| Permission resolution | `/stonyperms check <player> <permission>` — authoritative `POST /v1/check`, not the cache |
| Cache refresh | `/stonyperms refresh` (all online players) or `/stonyperms refresh <player>` |
| API reachable | `curl -sf -H "Authorization: Bearer $(cat read.token)" http://127.0.0.1:8737/v1/health` |
| Artifact integrity | `sha256sum -c SHA256SUMS` next to the downloaded `.wasm` |

`/stonyperms check` output includes the resolution source, for example
`gate.command.server = true (group:admin)`. `undefined` means no node matched
and Pumpkin's own default applies.

## Standalone web editor & SP1E paste

In `mode = "standalone"`, `/stonyperms editor`, `/stonyperms tree`, and
`/stonyperms verbose paste` open [StonyPermsWeb](https://stonyperms.192015145.xyz/)
without requiring an inbound HTTP server on the Pumpkin host:

```toml
[standalone]
web_base_url = "https://stonyperms.192015145.xyz"
# Default public SP1E ephemeral paste relay. Self-hostable (https:// or loopback http://),
# or set to "" / "disabled" / "none" / "off" to disable external relay requests.
web_paste_url = "https://stonyperms-paste.192015145.xyz"
```

- **Zero-knowledge `SP1E` links (`#p={id}.{key}`):** Payloads are gzip-compressed and
  encrypted with AES-256-GCM (random 256-bit key and 96-bit nonce) before leaving the
  server. The decryption key stays inside the URL `#fragment` (which browsers never send
  to servers), so the relay only stores opaque ciphertext.
- **Short apply codes (`/stonyperms applyedits p1_{id}.{key}`):** Saving edits in the
  browser produces a short `p1_...` code that fits comfortably in Minecraft chat. The
  plugin downloads and decrypts the ciphertext locally, verifies purpose and integrity,
  and applies the edits.
- **Automatic `#data=sp1_...` fallback:** When `standalone.web_paste_url` is disabled
  or unreachable, session commands automatically fall back to inline `#data=sp1_...`
  links (up to 64 KiB decompressed). In-game players receive clickable
  `[Open Web Editor] [Copy URL]` buttons (with matching labels for tree and verbose
  views); console senders receive the raw URL. Offline `sp1_`/`sp2_` codes and
  `imports/<name>.spedit` files (`/stonyperms applyedits file <name>`) always work.
- **Hot-reloading configuration (`/stonyperms reloadconfig`):** Re-reads `config.toml`
  and applies web URLs, chat/display settings, IPC allowlists, and bridge
  failure/stale/OP policy without restarting Pumpkin, then reloads permission data.
  Invalid config leaves the active configuration untouched. Connection, credential,
  storage, mode, actor, and scheduler changes are reported as restart-required.

## Administration access

`/stonyperms` and `/sp` are registered in both modes (Gate uses `/spg` and Velocity
uses `/spv`, so `/sp` always reaches Pumpkin cleanly). The command tree is available
when the sender holds any Gate-compatible StonyPerms command node. Admin and write
nodes are accepted in either spelling: `stonyperms.admin` / `stonyperms-pumpkin:admin`
and `stonyperms.write` / `stonyperms-pumpkin:write`, with registered nodes defaulting
to **operator level 3**. Fine-grained nodes such as `stonyperms.info`, `stonyperms.check`,
`stonyperms.user`, and `stonyperms.group` authorize their corresponding commands.

**Upgrading:** the retired `stonyperms.bridge.admin` node is not accepted; grant
`stonyperms.admin` or `stonyperms-pumpkin:admin` instead.

Players at permission level 3 or 4 pass command gates as a break-glass path even if
StonyPerms data has no value for them. Non-operator players need the command's node,
the matching subtree node, or write/admin; mutating routes also require the write tier
to be enabled. `bridge.apply_to_ops = false` skips StonyPerms enforcement for operators'
ordinary permission checks, while the operator command fallback remains.

## Troubleshooting

| Symptom | Cause / fix |
| :--- | :--- |
| `standalone storage_type '...' needs a TCP connection` | `mysql`, `mariadb`, and `postgres` cannot be reached from a WASI component; run Gate with that backend and use `mode = "bridge"` |
| `standalone storage_type 'sqlite' is not available in this build` | The artifact was built without the `sqlite` cargo feature; rebuild with `--features sqlite` and wasi-sdk |
| `bridge mode requires a read token of at least 16 characters` | Token missing, too short, or the token file is unreadable |
| `read and write tokens must be distinct` | `write_enabled = true` with a copy of the read token |
| `api.base_url must start with http:// or https://` | Fix the URL; a trailing `/` is stripped automatically |
| `/stonyperms status` shows `Last error: ...` | Gate unreachable or rejecting the token; check the URL, token, and Gate API logs |
| Checks silently fall back to Pumpkin defaults | No usable snapshot for that player/context, or the snapshot result is `undefined` |
| Permission changes are slow to apply | The full refresh runs every `refresh_seconds` (default 30s). Set `api.sse_enabled = true` to poll `/v1/events` every `api.sse_poll_seconds` (default 5s) instead; that cut measured propagation from 28-29s to 0.6-1.1s at a 1s poll, at the cost of holding the plugin's own dispatch for up to 250ms per poll |

## Uninstall

Stop Pumpkin, delete `plugins/stonyperms-pumpkin.wasm` and the
`plugins/data/stonyperms-pumpkin/` folder, then restart. Pumpkin's own default
permission behavior applies again immediately.
