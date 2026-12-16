# Proposal: the IPC surface this adapter could expose

Pumpkin has no `ServicesManager`, no `ServicesManager`-style registry, and no
PlaceholderAPI. What it does have is `pumpkin-plugin-api/wit/ipc.wit`:

```wit
send-ipc-message: async func(recipient: plugin-id, message: list<u8>) -> result<result<ipc-message, string>>;
```

One plugin addresses another by id, sends bytes, awaits bytes. That is a
request/response channel and nothing more: there is no push, no subscription, and
no way to enumerate recipients, so a caller has to know our plugin id
(`stonyperms-pumpkin`) and we cannot proactively tell anyone that something
changed.

The siblings expose a typed in-process API instead — `StonyPermsBridgeAPI` with
`ServicesManager` registration on Paper, `StonyPermsBridgeMod.api()` on Fabric,
plus `StonyPermsUserUpdateEvent` / `StonyPermsEvents.CHANGE_RECEIVED` for pushes.
`ipc.wit` closes the first half of that and not the second.

## Why this document exists

The parity table calls the third-party API a gap. It is not host-blocked, it is
unbuilt, and before it is built somebody has to choose the wire shape, because
other plugins will code against whatever we pick.

## Shape to agree on

A single message type, JSON in and JSON out, versioned in both directions.

**Request**

```json
{ "v": 1, "op": "check", "uuid": "069a79f4-...", "permission": "build.use",
  "contexts": { "world": "lobby" } }
```

**Response**

```json
{ "v": 1, "ok": true, "result": { "value": "true", "source": "group:builder" } }
```

**Error**

```json
{ "v": 1, "ok": false, "error": { "code": "unknown_op", "message": "..." } }
```

Rules worth fixing now:

- `v` is the protocol version and is required. An unknown `v` is answered with
  `unsupported_version`, never guessed at, so we can change the wire shape without
  breaking a caller silently.
- Unknown `op` answers `unknown_op`; unknown trailing fields are ignored so a
  newer caller can send extra fields to an older server without failing.
- Everything the siblings' API reads should be answerable, because a partial API
  just moves the problem to the caller.

## Operations the siblings' API implies

| op | Answers | Sibling equivalent |
| :--- | :--- | :--- |
| `check` | tri-state value plus the source label | `Decision` / `checkCached` |
| `snapshot` | the whole resolved snapshot for a subject | `Snapshot` / `getCachedSnapshot` |
| `primaryGroup` | group name | `getPrimaryGroup` |
| `groups` | resolved groups, ordered | `getGroups` |
| `inGroup` | bool | `inGroup` |
| `prefix` / `suffix` | resolved affix string | `getPrefix` / `getSuffix` |
| `meta` / `allMeta` | one value or the whole map | `getMeta` / `getAllMeta` |
| `fetchSnapshot` | forces a refresh, then answers | `fetchSnapshot` |

## What this cannot do, and should say so

- **No push.** A caller cannot be told that a group changed. The only honest
  answer is that they poll, so the API should include the revision number in
  every response (`"revision": 42`) so a caller can cheaply detect change.
- **No change events.** `register-event` subscribes only to the host's closed
  event union; nothing can emit a plugin-defined event.
- **No placeholders.** There is no PlaceholderAPI to register with. A caller that
  wants `%stonyperms_prefix%` semantics does it by calling `prefix` over IPC.

## Open questions, before any code

1. **Who may call us?** IPC has no caller identity, so we cannot tell which
   plugin is asking, which means we cannot authorise per caller. Either every
   plugin on the server may read everything — a real disclosure decision, since
   snapshots contain permissions — or the surface must be config-gated
   (`ipc.enabled`, off by default) and documented as trusted-server-only. This is
   the one question that genuinely needs the operator's answer.
2. **Should writes be exposed?** A `setPermission` op would let another plugin
   write. Safer to ship read-only first and add writes only with an explicit
   allowlist.
3. **Sync or async for callers?** Our side is `async`, so a caller awaiting a
   response is fine, but a caller that blocks on it from inside its own tick
   handler may hit the same stall the SSE work ran into. Worth stating in the docs
   that the call must be awaited, not blocked on.

## Recommendation

Ship it read-only, behind `ipc.enabled = false`, with `v`, `revision`, and the
eight operations above. Answer the disclosure question first: without caller
identity, "on" means every installed plugin can read the whole permission map.
