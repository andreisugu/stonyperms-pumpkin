#!/usr/bin/env python3
"""A deterministic stand-in for the StonyPerms Gate HTTP API.

`scripts/live-check.sh` starts this so a bridge-mode run needs no real Gate, no
network, and no database. It serves one fixed snapshot at revision 7:

  groups   vip      weight 10, display "VIP", parent default, node vip.fly=true,
                    prefix "&a[VIP] " at priority 10
           default  weight 0,  display "Member", nodes gate.command.ping=true

  user     069a79f4-44e9-4726-a5be-fca90e38aaf5, username "Tester",
           primaryGroup vip, node vip.fly=true (inherited from vip)

  tracks   staff    groups [vip]

  check    vip.fly answers "true", sourced from group:vip

Nothing here mutates: there is no write endpoint, no /control route, and no
state a test can flip. A run either sees the snapshot above or fails. That is
deliberate -- this mock exists to prove the adapter boots, loads, and reads,
not to explore Gate's own semantics, which belong to stonyperms-gate' tests.

Endpoints, all bearer-authenticated with `Authorization: Bearer <token>`:

  GET  /v1/health               status/schema/revision/write/sse flags
  GET  /v1/revision             {revision}
  GET  /v1/groups               every group at revision 7
  GET  /v1/groups/{name}        one group, 404 when unknown
  GET  /v1/groups/{name}/members
  GET  /v1/tracks               the staff track
  GET  /v1/logs                 empty audit log
  GET  /v1/players/{uuid}       the resolved snapshot for that uuid
  GET  /v1/users/by-name/{name}
  GET  /v1/users/{id}
  GET  /v1/events               one `connected` frame, then the stream ends
  POST /v1/players/batch        snapshots keyed by the requested uuids
  POST /v1/check                the vip.fly decision
  POST /v1/backends/catalog     the catalogue this backend advertises

`/v1/events` is served because the adapter can be configured for it, not
because the live check exercises it: the checked-in config leaves
`api.sse_enabled = false`, so the stream is never opened by a default run. It
ends after the first frame instead of holding the connection, so a reader that
does ask for it can never hang.

Standard library only. Run it directly to try it:

    python3 scripts/harness/mock_gate.py --port 8737 --token 0123456789abcdef
"""

from __future__ import annotations

import argparse
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SCHEMA_VERSION = 1
REVISION = 7

VIP_UUID = "069a79f4-44e9-4726-a5be-fca90e38aaf5"

GROUPS = [
    {
        "name": "vip",
        "displayName": "VIP",
        "weight": 10,
        "parents": [{"group": "default", "weight": 0}],
        "nodes": [{"key": "vip.fly", "value": True}],
        "prefixes": [{"priority": 10, "value": "&a[VIP] "}],
        "suffixes": [],
        "meta": [],
    },
    {
        "name": "default",
        "displayName": "Member",
        "weight": 0,
        "parents": [],
        "nodes": [{"key": "gate.command.ping", "value": True}],
        "prefixes": [],
        "suffixes": [],
        "meta": [],
    },
]

TRACKS = [{"name": "staff", "groups": ["vip"]}]

USER = {
    "uuid": VIP_UUID,
    "username": "Tester",
    "primaryGroup": "vip",
    "parents": [{"group": "vip", "weight": 10}],
    "nodes": [{"key": "vip.fly", "value": True}],
    "prefixes": [],
    "suffixes": [],
    "meta": [],
}


def player_snapshot(username: str = "Tester") -> dict:
    """The pre-evaluated snapshot `GET /v1/players/{uuid}` answers with."""
    return {
        "schemaVersion": SCHEMA_VERSION,
        "revision": REVISION,
        "generatedAt": "2026-01-01T00:00:00Z",
        "ttlSeconds": 30,
        "user": {
            "uuid": VIP_UUID,
            "username": username,
            "primaryGroup": "vip",
            "synthetic": False,
            "meta": {},
            "prefix": "&a[VIP] ",
            "suffix": "",
        },
        "groups": [
            {"name": "vip", "displayName": "VIP", "weight": 10},
            {"name": "default", "displayName": "Member", "weight": 0},
        ],
        "nodes": [
            {
                "key": "vip.fly",
                "value": True,
                "source": "group:vip",
                "weight": 10,
                "expiry": 0,
            }
        ],
    }


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    # The host's log is the diagnostic channel; a request per line would drown it.
    def log_message(self, *args: object) -> None:
        pass

    # --- plumbing ---------------------------------------------------------------------

    def _authorised(self) -> bool:
        expected = self.server.token  # type: ignore[attr-defined]
        if not expected:
            return True
        header = self.headers.get("Authorization", "")
        return header == f"Bearer {expected}"

    def _json(self, payload: dict, status: int = 200) -> None:
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("X-StonyPerms-Revision", str(REVISION))
        self.end_headers()
        self.wfile.write(body)

    def _deny(self) -> None:
        self._json({"error": "unauthorized", "message": "missing or wrong bearer token"}, 401)

    def _not_found(self) -> None:
        self._json({"error": "not_found", "message": "no route"}, 404)

    def _read_body(self) -> bytes:
        if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
            data = b""
            while True:
                line = self.rfile.readline().strip()
                if not line:
                    break
                size = int(line.split(b";")[0], 16)
                if size == 0:
                    self.rfile.readline()
                    break
                data += self.rfile.read(size)
                self.rfile.read(2)
            return data
        length = int(self.headers.get("Content-Length", "0") or 0)
        return self.rfile.read(length) if length else b""

    # --- routes -----------------------------------------------------------------------

    def do_GET(self) -> None:
        path = self.path.split("?")[0].rstrip("/") or "/"
        if not self._authorised():
            self._deny()
            return
        if path == "/v1/health":
            self._json(
                {
                    "status": "ok",
                    "schemaVersion": SCHEMA_VERSION,
                    "revision": REVISION,
                    "writeEnabled": False,
                    "sseEnabled": True,
                }
            )
        elif path == "/v1/revision":
            self._json({"revision": REVISION})
        elif path == "/v1/groups":
            self._json({"revision": REVISION, "groups": GROUPS})
        elif path.startswith("/v1/groups/"):
            self._group(path)
        elif path == "/v1/tracks":
            self._json({"revision": REVISION, "tracks": TRACKS})
        elif path == "/v1/logs":
            self._json({"revision": REVISION, "logs": []})
        elif path.startswith("/v1/users/"):
            self._user(path)
        elif path.startswith("/v1/players/"):
            self._json(player_snapshot())
        elif path == "/v1/events":
            self._events()
        else:
            self._not_found()

    def _group(self, path: str) -> None:
        parts = path[len("/v1/groups/") :].split("/")
        name = parts[0]
        match = next((group for group in GROUPS if group["name"] == name), None)
        if match is None:
            self._not_found()
        elif len(parts) == 2 and parts[1] == "members":
            self._json({"revision": REVISION, "members": []})
        elif len(parts) == 1:
            self._json({"revision": REVISION, "group": match})
        else:
            self._not_found()

    def _user(self, path: str) -> None:
        prefix = "/v1/users/by-name/"
        if path.startswith(prefix):
            answer = dict(USER, username=path[len(prefix) :] or "Tester")
        else:
            answer = dict(USER, uuid=path[len("/v1/users/") :])
        self._json({"revision": REVISION, "user": answer})

    def _events(self) -> None:
        # A real Gate holds this open. This one sends the frame that proves the stream
        # was reachable and then closes, so no reader can block on it.
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(
            b"id: 7\nevent: connected\ndata: " + json.dumps({"revision": REVISION}).encode() + b"\n\n"
        )
        self.wfile.flush()
        self.close_connection = True

    def do_POST(self) -> None:
        body = self._read_body()
        path = self.path.split("?")[0].rstrip("/") or "/"
        if not self._authorised():
            self._deny()
            return
        try:
            payload = json.loads(body) if body else {}
        except ValueError:
            payload = {}
        if path == "/v1/players/batch":
            uuids = payload.get("uuids") or [VIP_UUID]
            self._json(
                {
                    "schemaVersion": SCHEMA_VERSION,
                    "revision": REVISION,
                    "players": {uuid: player_snapshot() for uuid in uuids},
                }
            )
        elif path == "/v1/check":
            self._json({"value": "true", "source": "group:vip", "revision": REVISION})
        elif path == "/v1/backends/catalog":
            self._json(
                {
                    "ok": True,
                    "server": self.server.server_name_label,  # type: ignore[attr-defined]
                    "permissions": 2,
                    "contexts": {"server": [self.server.server_name_label]},  # type: ignore[attr-defined]
                }
            )
        else:
            self._not_found()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--port",
        type=int,
        default=8737,
        help="loopback port; 0 picks a free one and prints it (default: 8737)",
    )
    parser.add_argument(
        "--token",
        default="",
        help="bearer token every request must carry; empty accepts any request",
    )
    parser.add_argument(
        "--server-name",
        default="pumpkin-live-check",
        help="backend name reported by /v1/backends/catalog",
    )
    options = parser.parse_args()

    httpd = ThreadingHTTPServer(("127.0.0.1", options.port), Handler)
    httpd.daemon_threads = True
    httpd.token = options.token  # type: ignore[attr-defined]
    httpd.server_name_label = options.server_name  # type: ignore[attr-defined]

    # The caller waits for this line rather than sleeping, so it must be flushed and it
    # must carry the port actually bound, which differs from --port when that was 0.
    print(f"listening on 127.0.0.1:{httpd.server_address[1]}", flush=True)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        return 0
    finally:
        httpd.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
