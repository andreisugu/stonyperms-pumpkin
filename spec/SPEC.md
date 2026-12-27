# StonyPerms Canonical Engine & Storage Conformance Specification (v1)

This specification defines the authoritative behavior shared across all three StonyPerms engines:
- **Go reference implementation:** `stonyperms-gate` (`model`, `engine`, `storage`, `manager`)
- **Java implementation:** `stonyperms-java:core` (`Node`, `LocalPermissionEngine`, `JsonLocalStorage`, `SqlLocalStorage`, `LocalPermissionManager`, `PortableWebCodec`)
- **Rust implementation:** `stonyperms-pumpkin` (`stonyperms-core`: `local::engine`, `local::storage`, `local::sqlite`, `local::backend`)

Any behavioral change to permission evaluation, inheritance, contexts, expiration, affixes,
metadata, mutations, JSON/SQL storage layout, or `sp1_`/`sp2_` portable web payloads MUST update
this directory (`spec/`), regenerate `spec/SHA256SUMS`, mirror into `stonyperms-java` and
`stonyperms-pumpkin`, and pass conformance tests in all three repositories.

---

## 1. Normalization & Identifiers

- **Permission keys**: trimmed and compared lower-case (`strings.ToLower(strings.TrimSpace(k))`).
  Exception: regex keys prefixed with `r=`. The pattern text after `r=` preserves the **exact original
  case** for case-insensitive regex compilation (`(?i)`), so `\D`, `\S`, `\W`, and `\B` are never
  lowercased into `\d`, `\s`, `\w`, and `\b`. An empty `r=` pattern never matches anything and is never
  treated as a literal permission key.
- **Offline player UUIDs**: vanilla Minecraft offline-mode UUIDs are derived as
  `MD5("OfflinePlayer:" + exactCaseName)` over the raw UTF-8 bytes with **no namespace prefix**
  (not a namespaced UUIDv3), then stamped with RFC 4122 UUIDv3 version bits
  (`byte[6] = (byte[6] & 0x0f) | 0x30`) and variant bits (`byte[8] = (byte[8] & 0x3f) | 0x80`).
  The name is hashed with its exact case (never lowercased or trimmed); for example `Steve` and
  `steve` produce distinct UUIDs. Canonical vectors live in `conformance/offline_uuids.json`.
- **Group & track names**: lowercase trimmed matching `^[a-z0-9_+-]{1,64}$` for creation/rename.
- **Context keys & values**: keys trimmed & lowercased; values trimmed. Equality in `SameContexts`
  and query matching (`MatchesContext`) compares keys after lowercasing (stored normalized) and
  compares values **case-insensitively**.
- **Metadata keys**: trimmed (case preserved when stored; lookup tries exact key first, then
  sorted case-insensitive fallback).

---

## 2. Expiration Semantics

- `expiry <= 0` means **permanent** (never expires).
- `expiry > 0` is a Unix timestamp in **seconds**.
- At evaluation time `now` (Unix seconds `nowUnix`), an entry is expired iff `nowUnix >= expiry`.
- Expired entries are ignored during evaluation and removed by periodic expiry cleanup.

---

## 3. Context Matching

Given entry contexts `E` and query contexts `Q`:
1. If `E` is empty/null, `E` is global and matches any `Q` (including empty).
2. If `E` is non-empty and `Q` is empty/null, returns `false`.
3. For every `(k, v)` in `E`, `Q` must contain `k` (or exact key in `Q`) whose value equals `v`
   case-insensitively.

---

## 4. Node Pattern Matching (`EvaluateNodeMatch`)

Given `nodeKey` and `targetPerm` (trimmed & lowercased; empty -> `(false, false, 0)`):

1. **Regex (`r=<pattern>`)** when lowercased `nodeKey` starts with `r=`:
   - `pat = trim(nodeKey[2:])`; empty -> no match (an empty `r=` never matches as a literal).
   - Compile with **linear-time RE2** (`regexp` in Go, `com.google.re2j` in Java) using
     pattern `(?i)^(?:<pat>)$` (bounded compile cache size 1024 with FIFO eviction when full).
   - Invalid regex fails closed: `(false, false, 0)`.
   - Match returns `(true, isExact=false, specificity=len(pat))`.
2. **Literal / Wildcard (no `{` or `(` in lowercased `nodeKey`)**:
   - Exact equality `lk == t` -> `(true, true, len(t) + 1)`.
   - Universal wildcard `lk == "*"` -> `(true, false, 1)`.
   - Prefix wildcard `lk.endsWith(".*")`: let `prefix = lk.substring(0, lk.length() - 1)`
     (includes the dot). If `t.startsWith(prefix)` -> `(true, false, prefix.length())`.
   - A bare `*` without a preceding dot (for example `vip*`) is **not** a wildcard; it only matches
     the literal key `vip*` via exact equality. Only `*` and `<prefix>.*` are wildcard patterns.
   - Otherwise `(false, false, 0)`.
3. **Shorthand Expansion** when lowercased `nodeKey` contains `{` or `(` (not `r=`):
   - Iteratively expand first matching `{...}` or `(...)` up to 8 passes and at most 128
     candidates total (`maxShorthandExpansions = 128`).
   - Segment separators inside braces/parens: `|` takes precedence over `,`; if neither is
     present and `a-b` parses as two non-negative integers `a, b`, expand inclusive range
     (`step = +1` if `b >= a` else `-1`, capped at 128). Parts around `,`/`|` are trimmed.
   - Evaluate expanded candidates against `t`:
     - Any candidate `== t` immediately returns `(true, true, len(t))`.
     - Else `"*"` sets `matched=true, bestScore=max(bestScore, 1)`.
     - Else `"prefix.*"` matching `t.startsWith(prefix)` sets `matched=true, bestScore=max(bestScore, prefix.length())`.
     - Final return is `(matched, false, bestScore)`.

---

## 5. Single-Entity Node Selection (`selectBestNode`)

Iterate entity nodes in stored slice order, skipping expired or non-context-matching or non-matching nodes.
Candidate `n` beats current `best` iff:
1. `best == nil`, OR
2. `exact != bestExact`: `exact` wins (`exact == true` beats wildcard/regex), OR
3. Both exact (`exact == true`):
   - higher `len(n.contexts)` wins, else
   - higher `specificityScore` wins, else
   - `false` (`!n.value`) beats `true` (`best.value`).
4. Both non-exact (`exact == false`):
   - higher `specificityScore` wins, else
   - higher `len(n.contexts)` wins, else
   - `false` (`!n.value`) beats `true` (`best.value`).
5. On complete tie, keep earlier node in slice order.

---

## 6. Inheritance & Permission Evaluation

### 6.1 Group Inheritance Resolution (`ResolveInheritedGroups`)
Given `user`, `groups` map, `contexts`, `now`:
1. DFS with lowercase group-name `visited` set (prevents infinite cycles).
2. Visit active context-matching `user.parents` in slice order. For each existing group `g`:
   append `g` to `result` and recursively visit active context-matching `g.parents` in slice order.
3. Fallback visit `user.primaryGroup` (or `"default"` if empty) if not already visited.
4. Sort `result` stably by **`weight` descending**, tie-breaking alphabetically by lowercase **`name` ascending**.

*(Note: `ResolveGroupHierarchy` performs the same DFS + `(weight desc, name asc)` sort starting from a root group.)*

### 6.2 User & Group Evaluation (`EvaluateAt` / `GroupPermissionValueAt`)
- Nil user -> `Undefined` (`"none (nil user)"`).
- Check `user.nodes` via `selectBestNode`. If matched, return immediately:
  `value ? True : False`, source `"user:direct"` (exact) or `"user:wildcard (" + key + ")"`.
- Otherwise evaluate `ResolveInheritedGroups` in sorted order. First group yielding a non-null
  `selectBestNode` returns immediately:
  source `"group:" + g.name` (exact) or `"group:" + g.name + ":wildcard (" + key + ")"`.
- Otherwise return `Undefined` (`"default (undefined)"`).

### 6.3 Primary Group Calculation (`ResolvePrimaryGroupAt`)
Modes: `"stored"` (default), `"parents-by-weight"`, `"all-parents-by-weight"`.
- `"parents-by-weight"`: select active context-matching direct parent in `groups` with highest
  `weight`, tie-breaking alphabetically by `name` ascending. Fallback to stored/default.
- `"all-parents-by-weight"`: `resolvedGroups[0].name` if non-empty, else fallback.
- `"stored"`: normalized `user.primaryGroup` or `defaultGroup` (`"default"`).

### 6.4 Synthetic Group Checks
When explicit user and inherited group node evaluation returns `Undefined`, the following synthetic
permission checks are evaluated:
- `stonyperms.primarygroup.<name>` -> `True` iff the user's resolved primary group equals `<name>`,
  otherwise `Undefined`.
- `group.<name>` and `stonyperms.group.<name>` -> `True` iff `<name>` is the resolved primary group
  or appears in the user's `ResolveInheritedGroups` result for the active contexts/`now`, otherwise
  `Undefined`.
- An empty `<name>` or any other permission key remains `Undefined`.

These synthetic checks only run after direct user and group node evaluation found no explicit match
(a matched explicit node, even a denial, is authoritative). `bettertab.role.<name>` may be supported
by Gate as a compatibility alias for `stonyperms.primarygroup.<name>`.

---

## 7. Prefixes, Suffixes & Metadata

### 7.1 Single Affix (`resolveAffixAt`)
1. Highest active context-matching entry in `user.prefixes` / `user.suffixes`
   (higher `priority` wins; tie-break higher `len(contexts)`). If present, return its `value`.
2. Let `primary = ResolvePrimaryGroupAt(...)`. If non-empty and not `"default"` and exists in
   `groups`, return highest active context-matching affix on `primary` if present.
3. Otherwise scan `ResolveInheritedGroups` in order and keep candidate with highest
   `priority`, tie-breaking by higher `len(contexts)`, keeping earlier group on full tie.

### 7.2 Stacked Affixes (`formatStackedAffixAt`)
Collect active context-matching non-empty values from `direct` first, then each inherited group in
`ResolveInheritedGroups` order. Stably sort by `priority` descending, then `len(contexts)` descending,
then collection order ascending. Optionally deduplicate identical values keeping first occurrence.
If empty, return `""`; else `startSpacer + join(values, midSpacer) + endSpacer`.

### 7.3 Metadata (`ResolveAllMetaAt`, `GetMetaWithContextAt`)
Iterate user `(metaEntries, meta)` first, then each group in `ResolveInheritedGroups` order:
- Filter `metaEntries` to active & context-matching; sort stably by `len(contexts)` descending,
  then `priority` descending; insert keys absent from `result`.
- Iterate static `meta` keys in sorted order; insert keys absent from `result`.
`GetMetaWithContextAt` checks exact key in `result`, then alphabetically sorted case-insensitive fallback.

---

## 8. Mutations, Storage & Portable Web Payloads

- **Temp modifiers**: `replace` (keeps `max(existingExpiry, newExpiry)`), `accumulate`
  (adds `newExpiry - nowUnix` to active `existingExpiry`), `deny` (errors if non-expired matching
  entry already exists). Permanent entries override without duration; temp additions never shorten
  an active permanent entry (and error under `deny`).
- **Renames**:
  - `RenameGroup`: forbids renaming `"default"` / configured `defaultGroup`, rejects target collision,
    atomically updates all group `parents`, track `groups`, user `primaryGroup` & `parents`.
  - `RenameTrack`: forbids collision with existing track and saves/deletes atomically.
- **BulkUpdate**: scope `all|users|groups`, action `update|delete`, update fields `permission|server|world`,
  constraints `permission|value|server|world` with `==|!=|~~|!~`, dry-run preview without disk mutation.
- **JSON Storage**: `groups.json`, `tracks.json`, `logs.json` (max 1000 entries), `users/<uuid>.json`.
- **Portable Web Codes**: `"sp1_"` (full snapshot) or `"sp2_"` (delta diff) + unpadded URL-safe Base64 of `gzip` (best compression) JSON,
  capped at 64 KiB decompressed.

---

## 9. Canonical Relational SQL Schema (v1)

`stonyperms-gate` (`storage/sql.go`), `stonyperms-java` (`local/SqlLocalStorage.java`), and
`stonyperms-pumpkin` (`local/sqlite.rs` for SQLite) implement this shared normalized schema across
**SQLite**, **MySQL / MariaDB**, and **PostgreSQL** (SQLite only on WASI/Pumpkin due to lack of
`wasi:sockets`), enabling cross-engine and cross-language portability alongside the `"json"`
flat-file backend.

### 9.1 Storage Types & Configuration
- `storage_type` / `storageType`: `"json"` (default), `"sqlite"`, `"mysql"`, `"mariadb"`, `"postgresql"` (`"postgres"` normalized to `"postgresql"`, `"sqlite3"` normalized to `"sqlite"`).
- `table_prefix` / `tablePrefix`: validated strictly against `^[a-zA-Z0-9_]{0,32}$` (default `"stonyperms_"`).
- Password resolution order (never logged): environment variable (`STONYPERMS_DB_PASSWORD`) -> inline `password` -> `password_file`/`passwordFile`.

### 9.2 Table Layout (prefixed by `{p}`)
1. `{p}schema_meta`: `version INTEGER PRIMARY KEY, applied_at BIGINT NOT NULL` (current schema version = `1`).
2. `{p}groups`: `name VARCHAR(64) PRIMARY KEY, display_name VARCHAR(255) NOT NULL DEFAULT '', weight INTEGER NOT NULL DEFAULT 0`.
3. `{p}group_nodes`: `group_name VARCHAR(64) NOT NULL, position INTEGER NOT NULL, perm_key VARCHAR(255) NOT NULL, value <BOOL> NOT NULL, expiry BIGINT NOT NULL DEFAULT 0, contexts TEXT NOT NULL, PRIMARY KEY (group_name, position), FOREIGN KEY (group_name) REFERENCES {p}groups(name) ON DELETE CASCADE`, index on `(perm_key)`.
4. `{p}group_parents`: `group_name VARCHAR(64) NOT NULL, position INTEGER NOT NULL, parent_group VARCHAR(64) NOT NULL, expiry BIGINT NOT NULL DEFAULT 0, contexts TEXT NOT NULL, PRIMARY KEY (group_name, position)`, FK CASCADE to `{p}groups(name)`.
5. `{p}group_affixes`: `group_name VARCHAR(64) NOT NULL, kind VARCHAR(8) NOT NULL, position INTEGER NOT NULL, priority INTEGER NOT NULL DEFAULT 0, value TEXT NOT NULL, expiry BIGINT NOT NULL DEFAULT 0, contexts TEXT NOT NULL, PRIMARY KEY (group_name, kind, position)`, FK CASCADE to `{p}groups(name)` (`kind` is `'prefix'` or `'suffix'`).
6. `{p}group_meta`: `group_name VARCHAR(64) NOT NULL, meta_key VARCHAR(128) NOT NULL, meta_value TEXT NOT NULL, PRIMARY KEY (group_name, meta_key)`, FK CASCADE to `{p}groups(name)` (MySQL/MariaDB uses `COLLATE utf8mb4_bin` on `meta_key` so key casing is preserved).
7. `{p}group_meta_entries`: `group_name VARCHAR(64) NOT NULL, position INTEGER NOT NULL, meta_key VARCHAR(128) NOT NULL, meta_value TEXT NOT NULL, priority INTEGER NOT NULL DEFAULT 0, expiry BIGINT NOT NULL DEFAULT 0, contexts TEXT NOT NULL, PRIMARY KEY (group_name, position)`, FK CASCADE to `{p}groups(name)`.
8. `{p}users`: `uuid CHAR(36) PRIMARY KEY, username VARCHAR(64) NOT NULL DEFAULT '', primary_group VARCHAR(64) NOT NULL DEFAULT 'default'`, index on `(username)`.
9. `{p}user_nodes`: mirror of `{p}group_nodes` keyed by `user_uuid CHAR(36)` with FK CASCADE to `{p}users(uuid)`.
10. `{p}user_parents`: mirror of `{p}group_parents` keyed by `user_uuid CHAR(36)` with FK CASCADE to `{p}users(uuid)`.
11. `{p}user_affixes`: mirror of `{p}group_affixes` keyed by `user_uuid CHAR(36)` with FK CASCADE to `{p}users(uuid)`.
12. `{p}user_meta`: mirror of `{p}group_meta` keyed by `user_uuid CHAR(36)` with FK CASCADE to `{p}users(uuid)`.
13. `{p}user_meta_entries`: mirror of `{p}group_meta_entries` keyed by `user_uuid CHAR(36)` with FK CASCADE to `{p}users(uuid)`.
14. `{p}tracks`: `name VARCHAR(64) PRIMARY KEY`.
15. `{p}track_groups`: `track_name VARCHAR(64) NOT NULL, position INTEGER NOT NULL, group_name VARCHAR(64) NOT NULL, PRIMARY KEY (track_name, position)`, FK CASCADE to `{p}tracks(name)`.
16. `{p}logs`: `id <AUTO_PK>, timestamp BIGINT NOT NULL, actor VARCHAR(128) NOT NULL, target_type VARCHAR(32) NOT NULL, target VARCHAR(128) NOT NULL, action TEXT NOT NULL`, index on `(timestamp, id)`.

### 9.3 Persistence Semantics
- **Slice ordering:** Nodes, parents, affixes, `metaEntries`, and track groups preserve exact insertion order via `position` (`0..N-1`) and `ORDER BY position ASC` on load.
- **Contexts:** Stored as canonical compact JSON object with normalized lowercase keys (`"{}"` when empty).
- **Atomic writes:** `SaveUser`, `SaveGroup`, `SaveTrack`, `DeleteUser`, `DeleteGroup`, and `DeleteTrack` run inside a database transaction (`BEGIN` ... `COMMIT`), upserting the parent row and replacing child rows atomically.
- **Default seeding:** Inside a transaction on startup, seed `default`, `admin`, `ranks`, and the initial log entry **only** when `{p}groups` contains `0` rows.
- **Logs:** SQL retains full append-only audit history; `LoadAll` returns up to the latest `1000` logs in chronological ascending order, matching JSON storage.

---

## 10. Cross-Repository Configuration, Credential & HTTP Contracts

### 10.1 Canonical Credential Precedence
Hub HTTP API bearer tokens (both read and write tiers) resolve in strict order:

`environment variable -> token_file -> inline token`

- Read tier: `STONYPERMS_API_TOKEN` -> `http_api.token_file` -> `http_api.token`.
- Write tier: `STONYPERMS_API_WRITE_TOKEN` -> `http_api.write_token_file` -> `http_api.write_token`.
- Token files accept up to 4 newline-separated tokens (blank lines and `#` comments ignored,
  duplicates removed); every token must be at least 16 characters with no whitespace or control
  characters. Read and write tokens must never overlap.
- SQL database passwords retain their order in §9.1: `STONYPERMS_DB_PASSWORD` -> inline `password`
  -> `password_file`.

### 10.2 Canonical Configuration Defaults
- `standalone.stack.prefix_mid_spacer = " "` and `standalone.stack.suffix_mid_spacer = " "`
  (a single space) when omitted.
- Adapter `mode` defaults to `"standalone"` when omitted; bridge mode must be selected explicitly.
- Gate's canonical TOML schema places HTTP API settings under `[http_api]` (`enabled`, `listen`,
  `token`, `token_file`, `allow_remote`, `tls_cert`, `tls_key`, `snapshot_ttl_seconds`,
  `write_enabled`, `write_token`, `write_token_file`, `rate_limit_per_sec`, `rate_limit_burst`,
  `write_rate_limit_per_sec`, `write_rate_limit_burst`, `sse_enabled`, `sse_max_clients`,
  `editor_public_url`). Legacy flat `api_*` keys migrate to this section.
- `ssl_mode`: `require` and `true` request **verified TLS** (MySQL/MariaDB `tls=true`,
  PostgreSQL `verify-full`); `verify-ca` and `verify-full` request the corresponding verified TLS
  modes; `disable` / `false` / `none` disable TLS; `prefer` / `preferred` (and omitted) prefer TLS;
  `skip-verify` encrypts without certificate verification. Any unknown `ssl_mode` value MUST be
  rejected with a configuration error rather than silently downgraded.

### 10.3 Canonical HTTP & Export Contracts
- `DELETE /v1/groups/{name}` for the default group (or configured `default_group`) returns HTTP `400`
  with error code `cannot_delete_default`.
- Deleting a group cascades: it is removed from every user's `parents` (and any user whose
  `primaryGroup` pointed to it falls back to the configured `default_group`), from every child
  group's `parents`, and from every track's `groups` list, so recreating the group name never revives
  stale memberships.
- `POST /v1/users` without `uuid` for an unknown username returns HTTP `404` with error code
  `user_not_found` unless `createOffline: true` is supplied (which derives the vanilla offline UUID
  from §1).
- `ExportBundle.schemaVersion` MUST equal `1` for native StonyPerms imports; missing or unsupported
  versions (`0`, `2`, `99`, ...) are rejected cleanly. Auto-detected LuckPerms exports are converted
  to schema version `1` and remain supported.
- `GET /v1/search` returns `groupHits` and `userHits` as JSON arrays (empty array `[]`, never `null`).

---

## 11. Zero-Knowledge E2E-Encrypted Ephemeral Paste Protocol (`SP1E`)

When a proxy HTTP hub is not exposed (standalone Paper/Folia, Fabric/Quilt, NeoForge, Pumpkin, or Gate with `http_api.enabled = false`), StonyPerms can optionally exchange short clickable links and short `/sp applyedits` codes through an untrusted ephemeral paste relay without exposing plaintext permissions or allowing the relay to tamper with edits.

### 11.1 Binary Envelope Format (`SP1E`)
Every paste blob MUST use this exact byte layout:

| Offset | Length | Field | Description |
| :--- | ---: | :--- | :--- |
| `0` | `4` | Magic | ASCII `"SP1E"` (`0x53 0x50 0x31 0x45`) |
| `4` | `1` | Version | `0x01` |
| `5` | `1` | Purpose | `0x01` = `editor-session`, `0x02` = `editor-apply`, `0x03` = `tree-session`, `0x04` = `verbose-session` |
| `6` | `12` | Nonce | 96-bit cryptographically random AES-GCM nonce (unique per upload) |
| `18` | `N + 16` | Ciphertext + Tag | `AES-256-GCM(key, nonce, gzip(utf8_json), aad=header[0..6])` with 128-bit authentication tag appended |

- **Additional Authenticated Data (AAD):** Exact 6-byte prefix `header[0..6]` (`"SP1E" || version || purpose`). Callers MUST reject any envelope whose version != `0x01` or whose purpose byte does not equal the expected purpose before or alongside AEAD verification.
- **Key:** 32 cryptographically random bytes (256-bit key), encoded as unpadded base64url (`[A-Za-z0-9_-]{43}`). Decoders MUST require exact 32-byte decoded length and reject padding (`=`) or trailing garbage.
- **Size caps:**
  - Encrypted envelope on wire: `35 <= bytes <= 1,048,576` (1 MiB).
  - Decompressed UTF-8 JSON after `gunzip`: `<= 4,194,304` bytes (4 MiB) for session views (`0x01`, `0x03`, `0x04`); `<= 1,048,576` bytes (1 MiB) for `editor-apply` (`0x02`).

### 11.2 URL & Command Encoding
- **Browser URLs (key MUST remain strictly in `#fragment`, never query string):**
  - Default relay (`https://stonyperms-paste.192015145.xyz`):
    - `{webBaseUrl}/editor#p={id}.{key}`
    - `{webBaseUrl}/tree#p={id}.{key}`
    - `{webBaseUrl}/verbose#p={id}.{key}`
  - Custom self-hosted relay: append `&relay={percentEncodedRelayOrigin}` inside `#fragment` (`#p={id}.{key}&relay=...`). Browser clients MUST validate `relay` is `https://` (or `http://127.0.0.1` / `http://localhost` / `http://[::1]` for local testing) with no credentials, query, or fragment.
- **Apply command code:** `p1_{id}.{key}` matching `^p1_([A-Za-z0-9_-]{8,32})\.([A-Za-z0-9_-]{43})$`.
  - Plugins MUST fetch `p1_` blobs ONLY from their own locally configured `web_paste_url` (never from any URL embedded in the command) to eliminate SSRF.
  - Plugins MUST NOT follow HTTP redirects when talking to `web_paste_url`.
  - After decrypting, validating, and applying a `p1_` (`0x02`) edit payload, plugins SHOULD issue a best-effort `DELETE /v1/pastes/{id}` so the edit blob is consumed immediately.

### 11.3 Ephemeral Relay HTTP Contract
- `GET /v1/health` -> `200 OK` JSON metadata (`ok`, `service`, `format: "SP1E"`, `version: 1`, `maxBytes`, `ttlSeconds`).
- `POST /v1/pastes` -> body is raw `SP1E` bytes (`application/octet-stream`, `35..1048576` bytes, valid magic/version/purpose). Returns `201 Created` JSON `{"id":"...","expiresAt":"...","ttlSeconds":3600,"bytes":...}` with `Cache-Control: no-store`. Paste IDs MUST be 12+ cryptographically random base64url chars (`>= 72` bits entropy).
- `GET /v1/pastes/{id}` -> returns `200 OK` raw `SP1E` bytes with `Content-Type: application/octet-stream`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`, `X-Robots-Tag: noindex, nofollow`, or `404` if missing/expired.
- `DELETE /v1/pastes/{id}` -> deletes ONLY if stored purpose is `0x02` (`editor-apply`), returning `204 No Content` (or `403` for non-apply purposes, `404` if absent/expired).

### 11.4 Configuration & Automatic Fallback
- Canonical config key: `standalone.web_paste_url` (TOML) / `standalone.web-paste-url` (Paper YAML) / `[standalone].web_paste_url` + legacy flat `web_paste_url` (Gate).
- Default: `"https://stonyperms-paste.192015145.xyz"`.
- Opt-out: `""`, `"disabled"`, `"none"`, or `"off"` disables external paste requests completely.
- Validation: non-empty values MUST be `https://` (or loopback `http://127.0.0.1` / `localhost` / `[::1]` for testing) with no userinfo, query, or fragment.
- Graceful fallback: if `web_paste_url` is unreachable, times out, returns a non-2xx status, or is disabled, session creation MUST fall back to inline `#data=sp1_...` (when within portable bounds) rather than failing `/sp editor`.
- Cross-language conformance vectors live in `spec/conformance/paste_e2e.json`.

