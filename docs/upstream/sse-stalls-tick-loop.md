# Ready to file: holding a `wasi:http` response body open stalls the tick loop

Paste the block below into a new issue at
<https://github.com/Pumpkin-MC/Pumpkin/issues>. Everything in it was measured on
this machine; anything that is a guess is labelled as one. Nothing here should be
sent as-is until the reproduction steps have been re-run against the Pumpkin
version being filed against, in case it was fixed in the meantime.

---

**Title:** Holding a `wasi:http` response body open across ticks blocks a plugin's command and permission dispatch

## Summary

A plugin that starts an outbound `wasi:http` request and keeps the response body
open across ticks — the shape a server-sent-events or long-poll client needs —
loses its own command dispatch and the permission checks it would answer. Server
commands keep working, which is what makes this confusing: the plugin is alive
enough to receive data, but nothing routed through it completes.

## Environment

- Pumpkin `0.3.0+26.4-26.70`, reported at startup as *Java Minecraft (Protocol 778) | 1.26.70 Bedrock (Protocol 2259)*
- Plugin compiled to `wasm32-wasip3`, loaded from `plugins/*.wasm`
- The component imports `wasi:http/client`, `wasi:http/types`, `wasi:clocks/{monotonic,system}-clock`, `wasi:clocks/types`, `wasi:filesystem/{types,preopens}`, `wasi:cli/*`
- The host's plugin host runs wasmtime 51.0.1 (its own `plugins/cache/modules/wasmtime-51.0.1` directory)

## What the plugin does

On load it starts one async task that issues `GET` against an HTTP server and
reads the response body incrementally (`BodyExt::frame()` / `Frame::data_ref()`),
the only way to consume a server-sent-events stream. The body is held between
ticks, because a stream has no end until the server says so.

## Expected

Heartbeats are delivered, plugin commands keep answering, and permission checks
keep resolving while the stream is open.

## Actual

Frames are delivered, so the request and the read path work. A plugin command
(`/stonyperms status`) then hangs for its full 5 s timeout, and the console never reads
the next command afterwards. A server command (`/list`) issued at the same moment
answered in 19 ms.

## The controls that isolate it

Three variants, same harness:

| Scenario | Plugin command | Server command |
| :--- | :--- | :--- |
| Idle plugin | answers | answers |
| Task that sleeps 20 s | answers | answers |
| `GET /v1/events` body **held** across ticks, heartbeats arriving | **hangs, times out** | answers in 19 ms |
| Body opened and **dropped within one tick**, repeated every second | answers | answers |

So the trigger is narrower than "a task that never completes": a sleeping task is
harmless, and a body dropped within a tick is harmless however often the request
repeats. Holding the body between ticks is what breaks it.

## Reproduction

1. Run an HTTP server that answers `GET /v1/events` with
   `Content-Type: text/event-stream` and writes `: heartbeat\n\n` once a second,
   never closing.
2. In a plugin, spawn one task on load that performs that GET and holds the body,
   looping over frames.
3. Start Pumpkin and issue a **plugin-provided** command four times.

Expected: four replies. Observed: a hang per command, and later commands never
read.

Note: an earlier draft of this report said `0` of `4` console commands died and
used `/list` as the example. That was wrong in both respects — `/list` is a server
command and answered — so the reproduction above uses a plugin command
deliberately.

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

## Follow-up measurement: a bounded read avoids the stall, a held body does not

Re-run in the same harness (`0.3.0+26.4-26.70`, host binary `../pumpkin`, mock
Gate on `127.0.0.1:8737`) after the plugin switched from one subscription to one
bounded request per tick: open `GET /v1/events`, take whatever frames arrive,
drop the body, repeat. Four console commands per round, five seconds each, a
second round after the poll had been running for 10-40 s.

| Variant | Read budget | Commands answered | Propagation |
| :--- | :--- | :--- | :--- |
| body held open, never dropped | none | **0 of 4** | n/a |
| one bounded read per second, body dropped | 1 s | 4 of 4, then 4 of 4 | 1.0 s |
| one bounded read per 5 s, body dropped | 2.5 s | 4 of 4, then 4 of 4 | 3.95 s |
| one bounded read per second, body dropped | 250 ms | 4 of 4, then 4 of 4 | 0.55 s and 1.1 s |
| one bounded read per 5 s, body dropped | 250 ms | 4 of 4, then 4 of 4 | 2.41 s and 2.92 s |
| one bounded read per second, Gate sent no bytes at all | 250 ms | 4 of 4, then 4 of 4 | falls back to a 30 s poll: 27.50 s |

So the trigger is narrower than "a task that never completes": a sleeping task is
harmless, a *held response body* is not, and a body that is dropped within one
tick is harmless however often the request is repeated (34 consecutive requests
that all timed out at their deadline, and dispatch stayed alive). What a plugin
must not do is keep the body alive between ticks. That also means the fix
direction worth taking first is the one above: make body reads yield, or say
plainly that bodies may not live across ticks.

The scope is narrower than "the server tick loop stops", and it is worth being
precise because the two are different bugs. With the body already held open, a
`/list` command issued *first* answered in 19 ms, while `/stonyperms status` hung for its
full 5 s timeout and the console never read the next command afterwards. So the
server's own tick is still running: what dies is the plugin's command dispatch and
the permission checks it would answer. A plugin command that hangs also starves
every console command queued behind it, which is how it first looked like the
whole console was dead.

A second consequence worth stating for plugin authors: the blocking window is the
read's duration. A read with a 2.5 s budget delayed `/stonyperms status` by 2.07-2.49 s;
the same read with a 250 ms budget delayed it by at most 0.20 s. Server commands
(`/list`) were unaffected either way in these runs. So a bounded read buys
propagation latency at the price of holding plugin dispatch for its own budget,
and the budget has to be chosen with that in mind.
