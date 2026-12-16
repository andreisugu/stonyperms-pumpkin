# Configuration reference

The adapter reads a single TOML file:

```text
<pumpkin>/plugins/data/stonyperms-pumpkin/config.toml
```

It is created with defaults on first load and never rewritten afterwards. The
on-disk shape intentionally mirrors `stonyperms-bridge` so bridge-mode settings
can be copied between Paper, Fabric, and Pumpkin with minimal edits.

Behaviour worth knowing before reading the tables:

- Every key is optional. Missing keys fall back to the default below; unknown
  keys are ignored, so typos fail silently. Compare against a fresh file.
- `mode` accepts `bridge` or `standalone` (lowercase).
- The base URL is trimmed and a single trailing `/` is removed.
- Credentials are resolved in the order described in
  [Credential resolution order](#credential-resolution-order).

## Top level

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `mode` | string | `"bridge"` | `bridge` evaluates snapshots served by Gate. `standalone` is recognised but not implemented in this release: the plugin refuses to load. |
| `server_name` | string | `"pumpkin"` | Backend name sent as the `server` context and shown by `/spb status`. Must not be empty. Use the same value as the backend name in the Gate network. |

## `[api]`

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `base_url` | string | `"http://127.0.0.1:8737"` | Gate API root. Must start with `http://` or `https://`. A trailing `/` is stripped. |
| `token` | string | `""` | Inline read-tier bearer token. Highest precedence, lowest hygiene. |
| `token_file` | string | `""` | Path to a single-line read-token file. Relative paths resolve against the config file's directory. Trailing whitespace/CRLF is trimmed. |
| `write_enabled` | bool | `false` | Unlocks the write tier in the API client. Requires a distinct write token; no `/spb` subcommand uses writes yet. |
| `write_token` | string | `""` | Inline write-tier token. Must differ from the read token. |
| `write_token_file` | string | `""` | Path to a single-line write-token file, resolved like `token_file`. |
| `connect_timeout_ms` | integer | `1500` | TCP/TLS connect timeout. Values below `250` are clamped to `250` by the transport. |
| `request_timeout_ms` | integer | `2500` | First-byte and between-bytes timeout for a request. Values below `250` are clamped to `250`. |
| `sse_enabled` | bool | `true` | Reserved for the `/v1/events` subscription. The parser and the streaming transport are implemented in `stonyperms-core`, but no subscription is opened: a scheduled task that never completes stops the host's tick loop. See [parity.md](parity.md). |

Read requests send `authorization: Bearer <read token>`, `accept: application/json`,
and `user-agent: stonyperms-pumpkin`.

## `[bridge]`

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `fail_closed` | bool | `true` | Deny bridge-managed nodes when no usable snapshot exists. `true` answers `false` from `bridge:unavailable`; `false` leaves Pumpkin's own default in place. Matches `BridgeService.resolve` in the Paper/Fabric bridge. |
| `use_stale_on_error` | bool | `true` | Serve a snapshot that outlived its TTL but is still inside the stale grace window. When `false`, an expired entry is treated as missing. |
| `refresh_seconds` | integer | `30` | Period of the full refresh task and the TTL granted on a `304 Not Modified` reply. Clamped to a minimum of `5`. |
| `stale_grace_seconds` | integer | `300` | Extra window after the TTL during which a snapshot may still be served when `use_stale_on_error` is on. |
| `apply_to_ops` | bool | `true` | Break-glass: players at Pumpkin permission level 3 or 4 pass `stonyperms-pumpkin:admin` (legacy `stonyperms.bridge.admin` is also honoured) even without a snapshot value. |
| `default_actor` | string | `"pumpkin"` | `x-stonyperms-actor` value used for programmatic writes that do not pass an actor. |

Effective TTL for a cached entry is `snapshot.ttl_seconds` (floor `5`), plus
`stale_grace_seconds` before the entry is discarded.

## `[standalone]`

Consumed only when `mode = "standalone"`. `storage_type` is validated in **both**
modes, so a leftover value from a bridge config still fails fast.

Standalone records carry expiry: a parent link written with a duration (`parent addtemp`,
`accumulate`) and a metadata priority are stored exactly as given, and a record whose
expiry has passed is ignored by evaluation. The typed write client still cannot express
a duration for the permission, metadata, or affix routes, so `permission settemp` and the
temporary metadata and affix verbs are refused with an explicit message in both modes
instead of silently dropping the duration.

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `storage_type` | string | `"json"` | Backend selector. Only `json` is accepted; `sqlite`, `mysql`, `mariadb`, and `postgresql` fail with `Unsupported`. |
| `storage_dir` | string | `"data"` | Storage directory. Relative paths resolve against the plugin data folder; absolute paths are used as-is. |
| `default_group` | string | `"default"` | Fallback group for users without a stored one. |
| `primary_group_calculation` | string | `"stored"` | `stored`, `parents-by-weight`, or `all-parents-by-weight`, matching `spec/SPEC.md` section 6.3. |
| `stack.prefix_enabled` | bool | `true` | Enable stacked prefixes (spec/SPEC.md section 7.2). |
| `stack.prefix_start_spacer` | string | `""` | Text before the first prefix. |
| `stack.prefix_mid_spacer` | string | `""` | Text between prefixes. |
| `stack.prefix_end_spacer` | string | `""` | Text after the last prefix. |
| `stack.suffix_enabled` | bool | `true` | Enable stacked suffixes. |
| `stack.suffix_start_spacer` | string | `" "` | Text before the first suffix. |
| `stack.suffix_mid_spacer` | string | `" "` | Text between suffixes. |
| `stack.suffix_end_spacer` | string | `""` | Text after the last suffix. |
| `stack.deduplicate` | bool | `true` | Drop identical affix values, keeping the first occurrence. |

## `[chat]`

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `enabled` | bool | `false` | Intent: rewrite chat messages with resolved prefixes/suffixes. Parsed but no chat handler is registered yet. |
| `format` | string | `"{prefix}{name}{suffix}"` | Format template (`{prefix}`, `{name}`, `{suffix}`, `{message}`). |
| `display` | bool | `false` | Intent: update the player-list display name. Not applied yet. |
| `contexts` | table | `{}` | Static contexts injected into **every** player evaluation, in addition to `server` and `world`. |

`chat.contexts` is the only way to add context keys beyond the two built-in
ones. Keys are normalised to lowercase and trimmed; blank keys or values are
dropped. The Gate API bounds a context set to 16 entries, keys of 1-32
characters (`a-z`, `0-9`, `_`, `-`), and values of at most 128 bytes.

## Bridge vs standalone

| Aspect | `bridge` (implemented) | `standalone` (not implemented) |
| :--- | :--- | :--- |
| Source of truth | Gate, over `GET /v1/players/{uuid}` and `POST /v1/players/batch` | Local JSON storage under `storage_dir` |
| Evaluation | Gate pre-evaluates; the adapter only resolves within the snapshot | Local engine mirroring `spec/SPEC.md` |
| Network | Required; failures fall back to cache or Pumpkin defaults | None |
| Read token | Required (16+ characters) | Unused |
| Write token | Optional, `write_enabled` | Enabled by default in the Java bridge; not wired here |
| Plugin load | Succeeds | Fails with `standalone mode is not wired yet` |

## Credential resolution order

Read token, first non-empty value wins:

1. `api.token` (inline)
2. `api.token_file` (relative to the config file's directory; empty file is an error)
3. Environment `STONYPERMS_PUMPKIN_TOKEN`
4. Environment `STONYPERMS_BRIDGE_TOKEN`

Write token, only when `api.write_enabled = true`:

1. `api.write_token` (inline)
2. `api.write_token_file`
3. Environment `STONYPERMS_PUMPKIN_WRITE_TOKEN`
4. Environment `STONYPERMS_BRIDGE_WRITE_TOKEN`

Validation after resolution:

- bridge mode requires a read token of at least 16 characters;
- `write_enabled = true` requires a write token of at least 16 characters;
- the write token must differ from the read token;
- `server_name` must not be empty;
- `standalone.storage_type` must be `json`.

Numeric floors applied at runtime: `connect_timeout_ms >= 250`,
`request_timeout_ms >= 250`, `refresh_seconds >= 5`, snapshot TTL `>= 5`.

## Security notes

- Prefer `token_file` or the environment over inline `token`. The inline value
  lands in backups and in `/spb status`-adjacent output habits.
- Token files should be `0600` and owned by the Pumpkin service account. The
  component cannot chmod them; that is the operator's job.
- Use **different** tokens for read and write. Configuration validation rejects
  equality, and Gate rejects a write call signed with the read token.
- Keep `write_enabled = false` unless a write path is actually needed; this
  release has no write subcommand at all, so the safest setting is the default.
- Gate traffic is bearer-authenticated but not encrypted unless `base_url` uses
  `https://`. On a single host, bind Gate's API to loopback rather than exposing
  plaintext HTTP on a public interface.
- The adapter never logs tokens. It does log transport errors, which can include
  the request URL (host and port, not the token).
- `apply_to_ops = true` is a deliberate break-glass path: an operator keeps `/spb`
  access even when StonyPerms data is unavailable. Set it to `false` when
  permission data must be the only authority.
- Cached snapshots are trusted as Gate output. Treat the Gate API as a trusted
  peer and do not point `base_url` at an untrusted host.

## Minimal example

```toml
mode = "bridge"
server_name = "pumpkin"

[api]
base_url = "http://127.0.0.1:8737"
token_file = "/etc/stonyperms/read.token"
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

[chat.contexts]
network = "main"
```
