# Configuration reference

The adapter reads a single TOML file:

```text
<pumpkin>/plugins/data/stonyperms-pumpkin/config.toml
```

It is created with defaults on first load and never rewritten afterwards. The
on-disk shape intentionally mirrors `stonyperms-java` so bridge-mode settings
can be copied between Paper / Folia, Fabric / Quilt, NeoForge, and Pumpkin with minimal edits.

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
| `mode` | string | `"standalone"` | `standalone` (default on fresh installs) evaluates locally against JSON or SQLite storage under `[standalone]`. `bridge` evaluates snapshots served by Gate or Velocity. Existing configs that omit `mode` keep `bridge` for backwards compatibility. |
| `server_name` | string | `"pumpkin"` | Backend name sent as the `server` context and shown by `/stonyperms status`. Must not be empty. Use the same value as the backend name in the Gate network. |

## `[api]`

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `base_url` | string | `"http://127.0.0.1:8737"` | Gate API root. Must start with `http://` or `https://`. A trailing `/` is stripped. |
| `token` | string | `""` | Inline read-tier bearer token. Lowest precedence (after env and `token_file`), lowest hygiene. |
| `token_file` | string | `""` | Path to a read-token rotation file (one token per line, comments/blanks skipped, at most 4 like Gate). Relative paths resolve against the config file's directory. On `401` the client retries with the next token. |
| `write_enabled` | bool | `false` | Bridge mode only: unlocks the write tier in the API client. Requires a distinct write token; every mutating `/stonyperms` subcommand needs it. Standalone mode ignores this key and writes directly to the local store. |
| `write_token` | string | `""` | Inline write-tier token. Must differ from the read token. |
| `write_token_file` | string | `""` | Path to a write-token rotation file, resolved like `token_file`. |
| `connect_timeout_ms` | integer | `1500` | TCP/TLS connect timeout. Values below `250` are clamped to `250` by the transport. |
| `request_timeout_ms` | integer | `2500` | First-byte and between-bytes timeout for a request. Values below `250` are clamped to `250`. |
| `sse_enabled` | bool | `false` | Read `GET /v1/events` once per `sse_poll_seconds` and refresh as soon as Gate's revision moves, instead of waiting for `refresh_seconds`. Off by default: the periodic refresh stays the whole story unless this is set. See [parity.md](parity.md) gap 1 for what was measured. |
| `sse_poll_seconds` | integer | `5` | Period of the bounded event read, floored at `1`. Ignored unless `sse_enabled = true`. Each read stops after 250 ms at the latest, whatever this and `request_timeout_ms` say, because a held response body blocks the plugin's own command and permission dispatch. |

Read requests send `authorization: Bearer <read token>`, `accept: application/json`,
and `user-agent: stonyperms-pumpkin`.

## `[bridge]`

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `fail_closed` | bool | `true` | Deny bridge-managed nodes when no usable snapshot exists. `true` answers `false` from `bridge:unavailable`; `false` leaves Pumpkin's own default in place. Matches `BridgeService.resolve` in the Paper/Fabric bridge. |
| `use_stale_on_error` | bool | `true` | Serve a snapshot that outlived its TTL but is still inside the stale grace window. When `false`, an expired entry is treated as missing. |
| `refresh_seconds` | integer | `30` | Period of the full refresh task and the TTL granted on a `304 Not Modified` reply. Clamped to a minimum of `5`. |
| `stale_grace_seconds` | integer | `300` | Extra window after the TTL during which a snapshot may still be served when `use_stale_on_error` is on. |
| `apply_to_ops` | bool | `true` | Operator break-glass: players at Pumpkin permission level 3 or 4 pass `stonyperms-pumpkin:admin` and `stonyperms-pumpkin:write` even without matching nodes. With `false`, ordinary permission checks skip StonyPerms enforcement for operators (the admin/write operator fallback remains). |
| `require_write_node` | bool | `true` | A player sender must hold the command's permission node, its subtree node, or write/admin before a `/stonyperms` mutation is accepted. Operators at permission level 3 or 4 pass as break-glass. Set to `false` for veto-only generic-write behaviour, where only an explicit write denial stops a non-operator player who lacks another required node. A console sender has no player to evaluate and stays gated by `api.write_enabled`. |
| `default_actor` | string | `"pumpkin"` | `x-stonyperms-actor` value used for programmatic writes that do not pass an actor. |

Effective TTL for a cached entry is `snapshot.ttl_seconds` (floor `5`), plus
`stale_grace_seconds` before the entry is discarded.

**Upgrading:** `require_write_node` defaulted to `false` before this. An install
where non-operator players write through `/stonyperms` will now deny them until they
are granted `stonyperms-pumpkin:write` or `stonyperms-pumpkin:admin`; operators keep
passing via break-glass, matching the siblings. Either grant a node or set the key to
`false` to keep the old behaviour.

**Upgrading:** `stonyperms.bridge.admin` is not accepted. Grant either
`stonyperms.admin` or `stonyperms-pumpkin:admin`; both spellings are honored.

## `[standalone]`

Consumed only when `mode = "standalone"`. `storage_type` is validated in **both**
modes, so a leftover value from a bridge config still fails fast.

Standalone records carry full expiry support: parent links (`parent addtemp` /
`accumulate`), permission nodes (`permission settemp` / `unsettemp`), metadata, and
affixes store expiry timestamps, and expired records are ignored during evaluation.
Metadata priorities are stored and honoured during evaluation.

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `storage_type` | string | `"json"` | Backend selector. `json` or `sqlite`; `sqlite` needs a build with the `sqlite` cargo feature, and `mysql`, `mariadb`, `postgres`, and `postgresql` fail with `Unsupported` because the component has no sockets. Spellings are canonicalised on load. |
| `storage_dir` | string | `"data"` | Storage directory. Relative paths resolve against the plugin data folder; absolute paths are used as-is. |
| `storage_file` | string | `"stonyperms.db"` | SQLite database file. Relative paths resolve against `storage_dir`; an empty value uses Gate's default name. Unused when `storage_type = "json"`. |
| `table_prefix` | string | `"stonyperms_"` | SQLite table prefix, matching Gate's `table_prefix` (`^[a-zA-Z0-9_]{0,32}$`). Unused when `storage_type = "json"`. |
| `default_group` | string | `"default"` | Fallback group for users without a stored one. |
| `primary_group_calculation` | string | `"stored"` | `stored`, `parents-by-weight`, or `all-parents-by-weight`, matching `spec/SPEC.md` section 6.3. |
| `write_enabled` | bool | `true` | Accept local writes in standalone mode. Set to `false` for a read-only standalone server; bridge mode uses `api.write_enabled` instead. |
| `web_base_url` | string | `"https://stonyperms.192015145.xyz"` | Static StonyPermsWeb origin used for `/stonyperms editor`, `/stonyperms tree`, and `/stonyperms verbose paste` links in standalone mode. Must be an absolute `http(s)` URL with no query or fragment; a trailing slash is stripped. Hot-reloadable via `/stonyperms reloadconfig`. |
| `web_paste_url` | string | `"https://stonyperms-paste.192015145.xyz"` | Ephemeral zero-knowledge `SP1E` paste relay origin (self-hostable). Non-empty values must be `https://` (or loopback `http://127.0.0.1`, `localhost`, `[::1]`) with no credentials, query, fragment, whitespace, or control characters; trailing `/` is stripped. Set to `""`, `"disabled"`, `"none"`, or `"off"` (case-insensitive) to opt out and always emit inline `#data=sp1_...` links. Hot-reloadable via `/stonyperms reloadconfig`. |
| `stack.prefix_enabled` | bool | `false` | Enable stacked prefixes (spec/SPEC.md section 7.2). |
| `stack.prefix_start_spacer` | string | `""` | Text before the first prefix. |
| `stack.prefix_mid_spacer` | string | `" "` | Text between prefixes. |
| `stack.prefix_end_spacer` | string | `""` | Text after the last prefix. |
| `stack.suffix_enabled` | bool | `false` | Enable stacked suffixes. |
| `stack.suffix_start_spacer` | string | `""` | Text before the first suffix. |
| `stack.suffix_mid_spacer` | string | `" "` | Text between suffixes. |
| `stack.suffix_end_spacer` | string | `""` | Text after the last suffix. |
| `stack.deduplicate` | bool | `true` | Drop identical affix values, keeping the first occurrence. |

Standalone `/stonyperms editor`, `/stonyperms tree`, and `/stonyperms verbose paste`
prefer the zero-knowledge `SP1E` paste relay (`standalone.web_paste_url`): payloads are
gzip-compressed and AES-256-GCM encrypted before upload, and the key stays in the URL
`#fragment` (`#p={id}.{key}`). Saving in the browser returns a short
`/stonyperms applyedits p1_{id}.{key}` code. When the relay is disabled or unreachable,
links automatically fall back to inline `#data=sp1_...` URLs (up to 64 KiB decompressed)
with clickable `[Open Web Editor] [Copy URL]` buttons in-game. Offline `sp1_`/`sp2_`
codes and `imports/<name>.spedit` files (`/stonyperms applyedits file <name>`) remain
supported. Run `/stonyperms reloadconfig` to hot-reload `web_base_url` and
`web_paste_url`, chat/display settings, IPC allowlists, and bridge failure/stale/OP
policy in either mode. Connection, credential, storage, mode, actor, and scheduler
changes are reported as restart-required instead of being half-applied. Context
changes resend command trees even if the following data reload fails. Disabling
display formatting restores only names previously written by this adapter, leaving
other plugins' custom names untouched. Bridge mode still asks Gate or Velocity for
a live-save session instead.

`/stonyperms reload` reloads permission data only; `/stonyperms reloadconfig`
re-reads configuration and then reloads data; `/stonyperms sync` reloads the
authoritative store/hub and refreshes local snapshots.

### `storage_type = "sqlite"`

The SQLite backend is a drop-in alternative to the JSON directory, not a second
permission system: the same engine, validation, audit entries, and revision counter
run over both stores, and the only difference is where the records live. It writes
Gate's relational schema — `schema_meta`, `groups`, `group_*`, `users`, `user_*`,
`tracks`, `track_groups`, and `logs`, 16 tables behind `table_prefix` — with the same
columns, the same `position` ordering for child records, and the same `contexts`
encoding (`{}`, or a compact JSON object of trimmed, lowercased keys). A file written
here is meant to be opened by `stonyperms-gate` and `stonyperms-java` as well, so an
operator can stop Gate and let the plugin own the database, or the other way round.

```toml
mode = "standalone"

[standalone]
storage_type = "sqlite"
storage_dir = "data"             # <plugin data>/data/stonyperms.db
storage_file = "stonyperms.db"   # Gate's default name
table_prefix = "stonyperms_"     # Gate's default prefix
```

Four things to know before choosing it:

- **It needs the `sqlite` cargo feature.** The artifact is built with
  `cargo build -p stonyperms-pumpkin --release --target wasm32-wasip3 --features sqlite`,
  and because `rusqlite` compiles SQLite's C sources with `bundled`, that build needs
  [wasi-sdk](https://github.com/WebAssembly/wasi-sdk) 35 or newer and the
  `CC_wasm32_wasip3` / `AR_wasm32_wasip3` / `CFLAGS_wasm32_wasip3` variables from the
  README. The default build stays pure Rust and has no C toolchain requirement. A build
  without the feature rejects `storage_type = "sqlite"` with an error that names the
  feature.
- **One process at a time.** The database is opened with `journal_mode=DELETE` and
  `locking_mode=NORMAL`, never WAL: WAL keeps its index in a `-shm` file reached through
  `mmap`, which a WASI guest does not provide. The `fcntl` locks `NORMAL` relies on are
  no-ops that report success inside the component, which is safe only because the plugin
  is one instance in one process. Do not point a running Gate and a running Pumpkin at
  the same file.
- **A database Gate left in WAL mode must be switched over first.** Converting a WAL file
  to the rollback journal works anywhere SQLite has `mmap`, but a WASI guest does not, so
  a WAL file cannot be opened here at all and the plugin refuses to start. Gate's Go
  backend defaults to WAL, so a file created by it needs one `PRAGMA journal_mode=DELETE`
  — with a `sqlite3` client, or by letting Gate write it with
  `journal_mode=DELETE` — before the plugin is pointed at it. The store reads the file
  header and says so by name; it does not claim a permissions problem.
- **The audit log is unbounded on disk.** Like Gate's SQL backend, rows are never
  deleted; only reads are capped, at the newest 1000 entries (`MAX_LOG_ENTRIES`), the
  same bound the JSON store trims to.
- **Schema version 1 must match.** `schema_meta` records Gate's `SchemaVersion`; a
  database at another version is not migrated by this plugin.

Tests for it run on the host: `cargo test --workspace --features sqlite`.

## `[chat]`

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `enabled` | bool | `true` | Rewrite player chat messages with resolved prefixes and suffixes via `PlayerChatEvent` (untrusted message text is appended as plain text to prevent color-code injection). |
| `format` | string | `"{prefix}{name}{suffix}&r&7: &f{message}"` | Format template (`{prefix}`, `{name}`, `{suffix}`, `{message}`). Every `{message}` occurrence is expanded as plain player text. |
| `display` | bool | `true` | Update the player display name from resolved prefixes and suffixes on join and refresh. An explicitly configured `[display].enabled` value overrides this key; the generated file omits that section so `chat.display` can be edited directly. |
| `contexts` | table | `{}` | Static contexts injected into **every** player evaluation, in addition to the built-in `server`, `world`, `dimension-type`, and `gamemode` contexts. |

Per-player contexts are `server` (when configured), `world` (world name),
`dimension-type` (`overworld`, `the_nether`, `the_end`), and `gamemode`
(`survival`, `creative`, `adventure`, `spectator`) — the same set Paper, Fabric,
and NeoForge send. World-change and gamemode-change events refresh the player's
snapshot under the new context set. `chat.contexts` is the only way to add
context keys beyond those. Keys are normalised to lowercase and trimmed; blank keys or values are
dropped. The Gate API bounds a context set to 16 entries, keys of 1-32
characters (`a-z`, `0-9`, `_`, `-`), and values of at most 128 bytes. Configuration
loading therefore accepts at most **12 distinct non-built-in `chat.contexts` keys**;
`server`, `world`, `dimension-type`, and `gamemode` do not count toward that allowance.
Larger sets are rejected at startup instead of failing every player refresh.

## `[ipc]`

The adapter can answer another Pumpkin plugin over `pumpkin:plugin/ipc@0.2.0`.
A caller sends `send-ipc-message("stonyperms-pumpkin", <bytes>)` and awaits the
reply, and the host passes this adapter the sender's plugin id. Consent is
therefore a list of names, not a switch, and reads and writes have separate lists.

| Key | Type | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `allowed_plugins` | array of strings | `[]` | Plugin ids allowed to call read operations. **Empty refuses every read** with `forbidden`, and the refusal names the sender. Entries are trimmed and matched verbatim against the id the host reports. |
| `write_plugins` | array of strings | `[]` | Plugin ids allowed to call mutating operations. **Empty refuses every write** with `forbidden`, even if the sender is in `allowed_plugins`. Read consent never implies write consent. |

```toml
[ipc]
allowed_plugins = ["stonyperms-web", "my-chat-plugin"]
write_plugins = ["my-admin-plugin"]
```

Both lists are hot-reloadable through `/stonyperms reloadconfig`.

The wire is JSON, versioned in both directions (`v: 1`), with camelCase request
fields:

```json
{ "v": 1, "op": "check", "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5", "permission": "build.use" }
```

```json
{ "v": 1, "ok": true, "result": { "value": "true", "source": "group:builder" }, "revision": 42 }
```

**Read operations** (require `allowed_plugins`):

- Subject/snapshot: `check`, `snapshot`, `primaryGroup`, `groups`, `inGroup`,
  `prefix`, `suffix`, `meta`, `allMeta`, `fetchSnapshot`, `checkAuthoritative`.
- Administration/diagnostics: `health`, `status`, `search`, `listUsers`, `user`,
  `resolveUser`, `listGroups`, `group`, `groupMembers`, `listTracks`, `track`,
  `logs`.

**Write operations** (require `write_plugins` and an enabled write tier):

- Admin: `reload`.
- Users: `ensureUser`, `deleteUser`, `setPrimaryGroup`, `addParent`,
  `removeParent`, `setPermission`, `unsetPermission`, `setMeta`, `unsetMeta`,
  `setPrefix`, `addPrefix`, `removePrefix`, `setSuffix`, `addSuffix`,
  `removeSuffix`, `clearUser`, `promote`, `demote`, `setUserTrack`,
  `clearUserTrack`.
- Groups: `createGroup`, `patchGroup`, `deleteGroup`, `renameGroup`,
  `setGroupPermission`, `unsetGroupPermission`, `addGroupParent`,
  `removeGroupParent`, `setGroupMeta`, `unsetGroupMeta`, `setGroupPrefix`,
  `addGroupPrefix`, `removeGroupPrefix`, `setGroupSuffix`, `addGroupSuffix`,
  `removeGroupSuffix`, `setGroupTrack`, `clearGroupTrack`.
- Tracks/mass updates: `createTrack`, `putTrack`, `renameTrack`, `deleteTrack`,
  `bulkUpdate`.

Every operation answers from the same runtime path the `/stonyperms` command tree
uses, so the two cannot disagree. Every response, including a refusal, carries the
current `revision` (or the mutation's returned revision); a caller that needs
change detection polls that number, because the host cannot push an event to a
plugin.

Worth knowing before enabling it:

- **A snapshot is the whole permission map.** `snapshot` and `fetchSnapshot`
  return every resolved node for a subject, including inherited group nodes,
  earned and denied alike, with the source label of each. That is why the read
  allowlist starts empty: enabling it means naming every plugin you are willing
  to hand the full resolved permission state of a player. The write allowlist is
  separately empty because mutations carry full administrative authority.
- **Network-backed ops can block the caller.** Read snapshot ops and
  `fetchSnapshot` never touch the network, but admin reads and mutations in bridge
  mode await the configured hub through the same timeouts as commands. The
  sender is awaiting the reply, so slow hub calls delay that plugin.
- **Contexts come from the caller, on top of the adapter defaults for reads.**
  Omitting `contexts` on a read resolves with `server` plus every `chat.contexts`
  entry. A caller that wants a world-scoped answer sends
  `{"contexts": {"world": "lobby"}}`; keys are lowercased and blanks dropped, and
  the answer echoes the merged set. Writes use only the explicit contexts sent,
  matching the HTTP API. In bridge mode a subject is only answerable if a
  snapshot was cached for the same context set, because the cache is keyed by it.
- **Availability follows the check path.** `snapshot` and the single-value
  operations answer `unavailable` when a permission check would have nothing to
  resolve against — bridge mode with no cached entry, or one past
  `stale_grace_seconds`. `check` still answers, with the `bridge.fail_closed`
  policy and the `bridge:unavailable` source label.
- **Mutations fail closed when the write tier is off.** A disabled bridge write
  tier or read-only standalone store returns `write_disabled`; errors from the
  hub/local store are returned with their stable error code.
- **Scoped removals preserve contexts.** `clearUserTrack`, `clearGroupTrack`, and
  user/group prefix/suffix removals forward the normalized `contexts` (and
  `temporary` as `tempOnly` where supported); operations that cannot apply contexts
  reject a non-empty `contexts` map with `invalid_body`.
- **Not exposed over IPC:** editor/tree session links, paste/verbose commands,
  standalone export/import files, and placeholders. There is no push event
  either; callers poll `revision`.

## Bridge vs standalone

| Aspect | `bridge` | `standalone` |
| :--- | :--- | :--- |
| Source of truth | Gate or Velocity, over `GET /v1/players/{uuid}` and `POST /v1/players/batch` | Local storage under `storage_dir`: canonical JSON, or Gate's SQLite schema |
| Evaluation | Hub pre-evaluates; the adapter only resolves within the snapshot | Local engine mirroring `spec/SPEC.md` |
| Network | Required; failures fall back to cache or Pumpkin defaults | None |
| Read token | Required (16+ characters) | Unused |
| Write token | Optional (`api.write_enabled = true`) | Unused; `standalone.write_enabled` gates local writes |
| Plugin load | Succeeds | Succeeds |

## Credential resolution order

Read token, canonical family precedence (`ENV -> token_file -> inline`):

1. Environment `STONYPERMS_TOKEN`, `STONYPERMS_PUMPKIN_TOKEN`, or `STONYPERMS_BRIDGE_TOKEN`
2. `bridge.token_file` / `api.token_file` (relative to the config file's directory; missing or empty explicit file fails closed)
3. `bridge.token` / `api.token` (inline)

Write token, only when `bridge.write_enabled = true` (`api.write_enabled = true`):

1. Environment `STONYPERMS_WRITE_TOKEN`, `STONYPERMS_PUMPKIN_WRITE_TOKEN`, or `STONYPERMS_BRIDGE_WRITE_TOKEN`
2. `bridge.write_token_file` / `api.write_token_file` (missing or empty explicit file fails closed)
3. `bridge.write_token` / `api.write_token` (inline)

Validation after resolution:

- bridge mode requires a read token of at least 16 characters;
- `write_enabled = true` requires a write token of at least 16 characters;
- the write token must differ from the read token;
- `server_name` must not be empty;
- `standalone.storage_type` must be `json` or `sqlite`, and `sqlite` only on a build with
  the `sqlite` feature; `mysql`, `mariadb`, `postgres`, and `postgresql` are refused with
  the reason (no `wasi:sockets` in the component);
- `standalone.table_prefix`, when `storage_type = "sqlite"`, must match `^[a-zA-Z0-9_]{0,32}$`.

Numeric floors applied at runtime: `connect_timeout_ms >= 250`,
`request_timeout_ms >= 250`, `refresh_seconds >= 5`, `sse_poll_seconds >= 1`,
snapshot TTL `>= 5`.

## Security notes

- Prefer `token_file` or the environment over inline `token`. The inline value
  lands in backups and in `/stonyperms status`-adjacent output habits.
- Token files should be `0600` and owned by the Pumpkin service account. The
  component cannot chmod them; that is the operator's job.
- Use **different** tokens for read and write. Configuration validation rejects
  equality, and Gate rejects a write call signed with the read token.
- In bridge mode keep `api.write_enabled = false` unless a write path is actually
  needed. Writes are opt-in and default off, and enabling them opens the command tree
  without opening it to everyone: a non-operator player must also hold the command's
  node, its subtree node, or write/admin (`stonyperms.write` / `stonyperms.admin` or
  the Pumpkin colon spellings). Both gates have to be open; operators pass
  via break-glass. In standalone mode use `standalone.write_enabled = false` for a
  read-only server; when enabled, `require_write_node` and the node grants still
  control players.
- Gate traffic is bearer-authenticated but not encrypted unless `base_url` uses
  `https://`. On a single host, bind Gate's API to loopback rather than exposing
  plaintext HTTP on a public interface.
- The adapter never logs tokens. It does log transport errors, which can include
  the request URL (host and port, not the token).
- `apply_to_ops = true` is a deliberate break-glass path: an operator keeps
  `/stonyperms` admin and write access even when StonyPerms data is unavailable. Set it
  to `false` to make StonyPerms data authoritative for ordinary permission checks; the
  operator admin/write fallback remains.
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
format = "{prefix}{name}{suffix}&r&7: &f{message}"
display = false

[chat.contexts]
network = "main"
```
