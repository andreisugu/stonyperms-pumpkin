# Proposal: the IPC surface this adapter could expose

> **Status:** the read/write request/response surface described here is implemented in
> `crates/stonyperms-pumpkin/src/ipc.rs`; writes require the separate
> `ipc.write_plugins` allowlist. Push events remain unavailable on the host, so callers poll
> the `revision` carried by every response. See `[ipc]` in
> [`docs/configuration.md`](../configuration.md#ipc) for the current operation list.

Pumpkin has no `ServicesManager`, no `ServicesManager`-style registry, and no
PlaceholderAPI. What it does have is `pumpkin-plugin-api/wit/ipc.wit`:

```wit
send-ipc-message: async func(recipient: plugin-id, message: list<u8>) -> result<result<ipc-message, string>>;
```

One plugin addresses another by id, sends bytes, and awaits bytes. The receiving
side is an export, not a subscription:

```wit
export handle-ipc-message: async func(sender: plugin-id, message: ipc-message) -> result<ipc-message, string>;
```

So the host does hand us the sender's plugin name, and we can allowlist callers.
What remains absent is push: no subscriptions, no way to enumerate recipients, so
we cannot proactively tell anyone that something changed, and the caller must know
our plugin id (`stonyperms-pumpkin`). Note also that the sender is *awaiting* our
reply, so a slow handler stalls the caller.

The siblings expose a typed in-process API instead — `StonyPermsAPI` with
`ServicesManager` registration on Paper, `StonyPermsFabricMod.api()` on Fabric,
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

- **No push.** A caller cannot be told that a group changed, only refused or
  answered, so change detection has to be polling a revision. The only honest
  answer is that they poll, so the API should include the revision number in
  every response (`"revision": 42`) so a caller can cheaply detect change.
- **No change events.** `register-event` subscribes only to the host's closed
  event union; nothing can emit a plugin-defined event.
- **No placeholders.** There is no PlaceholderAPI to register with. A caller that
  wants `%stonyperms_prefix%` semantics does it by calling `prefix` over IPC.

## Open questions, before any code

1. **Who may call us?** `handle-ipc-message` receives `sender: plugin-id`, so this
   is answerable with an allowlist rather than a trust assumption. Default should
   be an empty allowlist, which means every call is refused with `forbidden`
   naming the sender, so enabling the surface is a deliberate act of naming the
   plugins that may read. Snapshots contain every resolved permission, so default
   allow is not defensible.
2. **Should writes be exposed?** A `setPermission` op would let another plugin
   write. Safer to ship read-only first and add writes only with an explicit
   allowlist.
3. **Sync or async for callers?** Our side is `async`, so a caller awaiting a
   response is fine, but a caller that blocks on it from inside its own tick
   handler may hit the same stall the SSE work ran into. Worth stating in the docs
   that the call must be awaited, not blocked on.

## Recommendation

Ship it read-only, with `v`, `revision`, and the eight operations above, gated by
an explicit allowlist of plugin ids that defaults to empty. `ipc.enabled` alone is
not enough: consent has to name who, because the data is the whole permission map.
A caller not on the list gets `forbidden` with its own name echoed back, which also
makes a misconfiguration obvious.
