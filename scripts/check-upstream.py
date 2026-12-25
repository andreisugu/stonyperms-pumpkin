#!/usr/bin/env python3
"""Watch Pumpkin upstream for plugin API bumps and new host releases.

Run daily by .github/workflows/upstream-watch.yml. Opens a GitHub issue with a
dedicated label when either:
  * crates.io publishes a newer `pumpkin-plugin-api` version than Cargo.lock,
  * Pumpkin-MC/Pumpkin's WIT `package pumpkin:plugin@...` version changes, or
  * Pumpkin-MC/Pumpkin publishes a newer non-prerelease GitHub release than the
    host version pinned in scripts/smoke-test.sh.

Existing issues (open or closed) with the same title are treated as already
reported.

Usage:
  python3 scripts/check-upstream.py [--dry-run]
"""

from __future__ import annotations

import base64
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

UPSTREAM_REPO = "Pumpkin-MC/Pumpkin"
API_BASE = "https://api.github.com"
CRATES_INDEX_URL = "https://index.crates.io/pu/mp/pumpkin-plugin-api"
REPO_ROOT = Path(__file__).resolve().parent.parent
DRY_RUN = "--dry-run" in sys.argv[1:]


def http_json(
    url: str,
    method: str = "GET",
    token: str | None = None,
    payload: dict[str, Any] | None = None,
) -> tuple[int, Any]:
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "stonyperms-pumpkin-upstream-watch/1.0",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    body = None
    if payload is not None:
        body = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"

    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            raw = resp.read()
            return resp.status, (json.loads(raw.decode("utf-8")) if raw else None)
    except urllib.error.HTTPError as err:
        if err.code == 404:
            return 404, None
        detail = err.read().decode("utf-8", errors="replace")
        raise RuntimeError(f"HTTP {method} {url} failed ({err.code}): {detail}") from err


def pinned_crate_version() -> str:
    lock_text = (REPO_ROOT / "Cargo.lock").read_text(encoding="utf-8")
    m = re.search(r'name = "pumpkin-plugin-api"\nversion = "([^"]+)"', lock_text)
    if not m:
        raise RuntimeError("Could not find pumpkin-plugin-api in Cargo.lock")
    return m.group(1)


def pinned_host_version() -> str:
    smoke_text = (REPO_ROOT / "scripts" / "smoke-test.sh").read_text(encoding="utf-8")
    m = re.search(r'PUMPKIN_VERSION="\$\{PUMPKIN_VERSION:-([^}]+)\}"', smoke_text)
    if not m:
        raise RuntimeError("Could not find PUMPKIN_VERSION in scripts/smoke-test.sh")
    return m.group(1)


def latest_crates_version() -> str:
    req = urllib.request.Request(
        CRATES_INDEX_URL, headers={"User-Agent": "stonyperms-pumpkin-upstream-watch/1.0"}
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        rows = [
            json.loads(line)
            for line in resp.read().decode("utf-8").splitlines()
            if line.strip()
        ]
    live = [r["vers"] for r in rows if not r.get("yanked")]
    if not live:
        raise RuntimeError("No unyanked pumpkin-plugin-api versions on crates.io")
    return live[-1]


def version_key(ver: str) -> tuple[int, ...]:
    return tuple(int(part) for part in re.findall(r"\d+", ver))


def latest_wit_version(token: str | None) -> tuple[str, str]:
    status, entries = http_json(
        f"{API_BASE}/repos/{UPSTREAM_REPO}/contents/crates/pumpkin-plugin-wit", token=token
    )
    if status != 200 or not isinstance(entries, list):
        return "", ""
    wit_dirs = sorted(
        (e["name"] for e in entries if e.get("type") == "dir" and re.fullmatch(r"v\d+\.\d+", e["name"])),
        key=version_key,
        reverse=True,
    )
    for wit_dir in wit_dirs:
        wit_path = f"crates/pumpkin-plugin-wit/{wit_dir}/plugin.wit"
        st, data = http_json(f"{API_BASE}/repos/{UPSTREAM_REPO}/contents/{wit_path}", token=token)
        if st == 200 and isinstance(data, dict) and data.get("content"):
            text = base64.b64decode(data["content"]).decode("utf-8", errors="replace")
            m = re.search(r"package\s+pumpkin:plugin@([^;\s]+)\s*;", text)
            if m:
                return m.group(1), wit_path
    return "", ""


def latest_host_release(token: str | None) -> dict[str, str] | None:
    status, releases = http_json(f"{API_BASE}/repos/{UPSTREAM_REPO}/releases?per_page=10", token=token)
    if status != 200 or not isinstance(releases, list):
        return None
    for rel in releases:
        if not rel.get("draft") and not rel.get("prerelease"):
            return {
                "tag": str(rel.get("tag_name", "")),
                "url": str(rel.get("html_url", "")),
                "published_at": str(rel.get("published_at", "")),
            }
    return None


def ensure_label(repo: str, token: str, name: str, color: str, description: str) -> None:
    enc = urllib.parse.quote(name, safe="")
    status, _ = http_json(f"{API_BASE}/repos/{repo}/labels/{enc}", token=token)
    if status == 404:
        http_json(
            f"{API_BASE}/repos/{repo}/labels",
            method="POST",
            token=token,
            payload={"name": name, "color": color, "description": description},
        )


def issue_exists(repo: str, token: str, title: str, label: str) -> bool:
    enc_label = urllib.parse.quote(label, safe="")
    status, issues = http_json(
        f"{API_BASE}/repos/{repo}/issues?state=all&labels={enc_label}&per_page=100",
        token=token,
    )
    if status != 200 or not isinstance(issues, list):
        return False
    return any(i.get("title") == title for i in issues)


def open_issue(repo: str, token: str, title: str, body: str, label: str, color: str, desc: str) -> None:
    if DRY_RUN:
        print(f"[dry-run] Would open issue [{label}]: {title}")
        return
    ensure_label(repo, token, label, color, desc)
    if issue_exists(repo, token, title, label):
        print(f"Issue already exists: {title}")
        return
    http_json(
        f"{API_BASE}/repos/{repo}/issues",
        method="POST",
        token=token,
        payload={"title": title, "body": body, "labels": [label]},
    )
    print(f"Opened issue [{label}]: {title}")


def main() -> int:
    token = os.environ.get("GITHUB_TOKEN") or None
    repo = os.environ.get("GITHUB_REPOSITORY", "andreisugu/stonyperms-pumpkin")

    pinned_crate = pinned_crate_version()
    pinned_host = pinned_host_version()
    upstream_crate = latest_crates_version()
    wit_ver, wit_path = latest_wit_version(token)
    upstream_rel = latest_host_release(token)

    print(f"Pinned pumpkin-plugin-api : {pinned_crate}")
    print(f"Latest crates.io API      : {upstream_crate}")
    if wit_ver:
        print(f"Upstream WIT package      : pumpkin:plugin@{wit_ver} ({wit_path})")
    print(f"Pinned Pumpkin host       : {pinned_host}")
    print(f"Latest Pumpkin release    : {upstream_rel['tag'] if upstream_rel else '(none)'}")

    if upstream_crate != pinned_crate:
        title = f"Upstream pumpkin-plugin-api update available: {upstream_crate}"
        body = (
            f"A newer `pumpkin-plugin-api` crate is available on crates.io.\n\n"
            f"- **Pinned in `Cargo.lock`:** `{pinned_crate}`\n"
            f"- **Latest on crates.io:** `{upstream_crate}`\n"
            + (f"- **Upstream WIT:** `pumpkin:plugin@{wit_ver}` (`{wit_path}`)\n" if wit_ver else "")
            + "\n### Action\n"
            f"1. Update `Cargo.toml` / `Cargo.lock` and verify against the matching Pumpkin host release.\n"
            f"2. Run `cargo test --workspace --locked`, `cargo build --release --target wasm32-wasip3`, and `./scripts/smoke-test.sh`.\n"
            f"3. Update `scripts/generate-storefronts.sh`, docs, and family parity checks if supported Minecraft versions changed.\n"
        )
        open_issue(
            repo, token or "", title, body,
            label="upstream-plugin-api",
            color="1d76db",
            desc="Upstream Pumpkin plugin API / WIT update",
        )

    if upstream_rel and upstream_rel["tag"] and upstream_rel["tag"] != pinned_host:
        title = f"Upstream Pumpkin release available: {upstream_rel['tag']}"
        body = (
            f"A newer Pumpkin host release is published on GitHub.\n\n"
            f"- **Pinned in `scripts/smoke-test.sh`:** `{pinned_host}`\n"
            f"- **Latest release:** [{upstream_rel['tag']}]({upstream_rel['url']}) (published {upstream_rel['published_at']})\n\n"
            f"### Action\n"
            f"1. Test the current WASM component against `{upstream_rel['tag']}`:\n"
            f"   ```bash\n"
            f"   PUMPKIN_VERSION='{upstream_rel['tag']}' ./scripts/smoke-test.sh\n"
            f"   ```\n"
            f"2. If compatible, bump `PUMPKIN_VERSION` in `scripts/smoke-test.sh` and update docs/storefronts.\n"
        )
        open_issue(
            repo, token or "", title, body,
            label="upstream-release",
            color="0e8a16",
            desc="Upstream Pumpkin host release",
        )

    return 0


if __name__ == "__main__":
    sys.exit(main())
