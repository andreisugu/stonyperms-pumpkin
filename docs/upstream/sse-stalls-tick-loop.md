# Ready to file: holding a `wasi:http` response body open stalls the tick loop

Paste the block below into a new issue at
<https://github.com/Pumpkin-MC/Pumpkin/issues>. Everything in it was measured on
this machine; anything that is a guess is labelled as one. Nothing here should be
sent as-is until the reproduction steps have been re-run against the Pumpkin
version being filed against, in case it was fixed in the meantime.

---

**Title:** Holding a `wasi:http` response body open stops the server tick loop, so command dispatch dies

## Summary

A plugin that starts an outbound `wasi:http` request and keeps reading the
response body over time — the shape any long-poll or server-sent-events client
needs — appears to pin the host's tick loop. While the body is open, commands
stop being answered: not delayed, not queued, simply not dispatched. The body
itself keeps delivering data, so the request is fine; it is dispatch that stops.

## Environment

- Pumpkin `0.3.0+26.4-26.70`, reported at startup as *Java Minecraft (Protocol 778) | 1.26.70 Bedrock (Protocol 2259)*
- Plugin compiled to `wasm32-wasip3`, loaded from `plugins/*.wasm`
- The component imports `wasi:http/client`, `wasi:http/types`, `wasi:clocks/{monotonic,system}-clock`, `wasi:clocks/types`, `wasi:filesystem/{types,preopens}`, `wasi:cli/*`
- The host's plugin host runs wasmtime 51.0.1 (its own `plugins/cache/modules/wasmtime-51.0.1` directory)

## What the plugin does

On load it starts one async task that issues `GET` against a local HTTP server
and then reads the response body incrementally (`BodyExt::frame()` /
`Frame::data_ref()`), which is the only way to consume a server-sent-events
stream. The response is never closed while the plugin is loaded, because a stream
has no end until the server says so.

## Expected

Heartbeats are delivered to the plugin and console commands continue to be
dispatched while the stream is open.

## Actual

The first frames are delivered, so the request works and the read path works.
Then console command dispatch stops: `0` of `4` commands issued while the stream
was open received any response. Stopping the stream restores dispatch.

## The control that isolates it

A plugin task that merely sleeps for 20 seconds does **not** break dispatch:
commands keep being answered normally while it is pending. So the problem is not
"long-running async task", it is specifically holding a response body open.

| Scenario | Commands answered |
| :--- | :--- |
| Idle plugin | 4 of 4 |
| Task that sleeps 20 s | 4 of 4 |
| `GET /v1/events` held open, heartbeats arriving | **0 of 4** |

## Reproduction

1. Run any HTTP server that answers `GET /v1/events` with
   `Content-Type: text/event-stream` and writes `: heartbeat\n\n` once a second,
   never closing.
2. In a plugin, spawn one task on load that performs that GET and loops over the
   body frames.
3. Start Pumpkin, issue four console commands (for example `/list`).

Expected: four replies. Observed: none, until the stream is dropped.

## Hypothesis (not verified)

The body read is being polled in a way that does not yield back to the executor
that also runs the tick loop, so a pending read blocks everything the host
schedules after it. If the read is a blocking host call rather than a poll, that
would explain why the body keeps producing data while dispatch is dead: data
arrives, but nothing else is ever scheduled.

## Impact

This makes server-sent events unusable from a plugin, and by extension any
long-poll or streaming response. Permission systems, chat integrations and
moderation tools that want pushed updates instead of polling are stuck on a fixed
interval. It also means a plugin cannot safely hold any response body across
ticks, which is a sharp edge for anyone writing an HTTP client.

## Directions worth considering

- Make `wasi:http` body reads cooperate with the executor, so a pending read
  yields rather than pins.
- Or provide a bounded read (read at most N bytes, or read with a deadline) that
  returns control to the loop between chunks.
- Or document explicitly that a plugin must not hold a response body across
  ticks, and say what it should do instead for streaming.

## Workaround in the meantime

Poll on a timer. The plugin this was reported from falls back to a periodic
snapshot refresh (`refresh_seconds`, minimum 5 s) and works correctly, just with
propagation latency.
