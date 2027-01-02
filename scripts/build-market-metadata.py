#!/usr/bin/env python3
"""Build and validate Pumpkin Market metadata JSON from docs/storefront/pumpkin.md and .github/market-commands.json.

Strips redundant wide inline banner/screenshot images and any HTML comments outside fenced
code blocks or inline code spans, validates command metadata, and fails hard if any HTML
comment or GENERATED marker leaks into the public en-US description or commands.

Usage:
  python3 -B scripts/build-market-metadata.py [--output market-metadata.json]
  python3 -B scripts/build-market-metadata.py --check
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
STOREFRONT_PATH = REPO_ROOT / "docs" / "storefront" / "pumpkin.md"
COMMANDS_PATH = REPO_ROOT / ".github" / "market-commands.json"
OUTPUT_PATH = REPO_ROOT / "market-metadata.json"
FENCE_OPEN_RE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
WIDE_IMAGE_FILENAMES = (
    "storefront-banner-pumpkin.png",
    "stonyperms-web-editor.png",
)
DESCRIPTION_HEADING = "# StonyPerms for PumpkinMC\n\n"
FORBIDDEN_SNIPPETS = (
    "<!--",
    "-->",
    "BEGIN GENERATED",
    "END GENERATED",
)


def _strip_comments_skipping_code_spans(text: str) -> str:
    """Remove HTML comments from plain markdown text while keeping inline code spans intact."""
    previous = None
    current = text
    while current != previous:
        previous = current
        parts: list[str] = []
        pos = 0
        length = len(current)
        while pos < length:
            if current[pos] == "`":
                end = pos
                while end < length and current[end] == "`":
                    end += 1
                ticks = current[pos:end]
                close = current.find(ticks, end)
                if close != -1:
                    parts.append(current[pos : close + len(ticks)])
                    pos = close + len(ticks)
                    continue
                parts.append(ticks)
                pos = end
                continue
            if current.startswith("<!--", pos):
                close = current.find("-->", pos + 4)
                if close != -1:
                    pos = close + 3
                    continue
            parts.append(current[pos])
            pos += 1
        current = "".join(parts)
    return current


def strip_html_comments_outside_fences(markdown: str) -> str:
    """Remove HTML comments while leaving fenced code blocks and inline code spans verbatim."""
    output: list[str] = []
    text_buf: list[str] = []
    fence_char = ""
    fence_len = 0

    def flush_text() -> None:
        if not text_buf:
            return
        chunk = "\n".join(text_buf)
        output.extend(_strip_comments_skipping_code_spans(chunk).split("\n"))
        text_buf.clear()

    for line in markdown.splitlines():
        if fence_char:
            output.append(line)
            close_re = re.compile(rf"^ {{0,3}}{re.escape(fence_char)}{{{fence_len},}}[ \t]*$")
            if close_re.match(line):
                fence_char = ""
                fence_len = 0
            continue
        match = FENCE_OPEN_RE.match(line)
        if match:
            flush_text()
            fence_char = match.group(1)[0]
            fence_len = len(match.group(1))
            output.append(line)
            continue
        text_buf.append(line)

    flush_text()
    return "\n".join(output)


def strip_wide_images(markdown: str) -> str:
    """Drop redundant wide inline banner/screenshot lines from the storefront document."""
    return "\n".join(
        line
        for line in markdown.splitlines()
        if not any(filename in line for filename in WIDE_IMAGE_FILENAMES)
    )


def _check_forbidden(text: str, label: str) -> None:
    for snippet in FORBIDDEN_SNIPPETS:
        if snippet in text:
            raise ValueError(f"forbidden internal marker leaked into {label}: {snippet!r}")


def render_description(markdown: str) -> str:
    """Convert docs/storefront/pumpkin.md into clean public Pumpkin Market en-US markdown."""
    cleaned = strip_html_comments_outside_fences(strip_wide_images(markdown))
    body = re.sub(r"\n{3,}", "\n\n", cleaned).strip()
    if not body:
        raise ValueError("rendered Pumpkin Market description is empty")
    description = DESCRIPTION_HEADING + body
    _check_forbidden(description, "translatedDescriptions['en-US']")
    return description


def validate_commands(commands: Any) -> list[dict[str, Any]]:
    """Validate .github/market-commands.json structure, uniqueness, and hygiene."""
    if not isinstance(commands, list) or not commands:
        raise ValueError("commands metadata must be a non-empty JSON array")
    seen_names: set[str] = set()
    seen_orders: set[int] = set()
    for index, command in enumerate(commands):
        if not isinstance(command, dict):
            raise ValueError(f"commands[{index}] must be an object")
        name = command.get("name")
        if not isinstance(name, str) or not name.strip():
            raise ValueError(f"commands[{index}].name must be a non-empty string")
        if name in seen_names:
            raise ValueError(f"duplicate command name: {name!r}")
        seen_names.add(name)
        _check_forbidden(name, f"commands[{index}].name")
        aliases = command.get("aliases")
        if not isinstance(aliases, list) or not all(
            isinstance(alias, str) and alias.strip() for alias in aliases
        ):
            raise ValueError(f"commands[{index}].aliases must be an array of non-empty strings")
        for alias in aliases:
            _check_forbidden(alias, f"commands[{index}].aliases")
        permission = command.get("permission")
        if not isinstance(permission, str) or not permission.strip():
            raise ValueError(f"commands[{index}].permission must be a non-empty string")
        _check_forbidden(permission, f"commands[{index}].permission")
        description = command.get("description")
        if (
            not isinstance(description, dict)
            or not isinstance(description.get("en-US"), str)
            or not description["en-US"].strip()
        ):
            raise ValueError(f"commands[{index}].description must include a non-empty en-US string")
        _check_forbidden(description["en-US"], f"commands[{index}].description.en-US")
        order = command.get("display_order")
        if not isinstance(order, int) or isinstance(order, bool) or order < 0:
            raise ValueError(f"commands[{index}].display_order must be a non-negative integer")
        if order in seen_orders:
            raise ValueError(f"duplicate display_order: {order}")
        seen_orders.add(order)
    return commands


def build_metadata(storefront_path: Path, commands_path: Path) -> dict[str, Any]:
    """Build public Pumpkin Market metadata from the storefront document and command list."""
    description = render_description(storefront_path.read_text(encoding="utf-8"))
    commands = validate_commands(json.loads(commands_path.read_text(encoding="utf-8")))
    _check_forbidden(json.dumps(commands, ensure_ascii=False), "commands")
    return {
        "translatedDescriptions": {"en-US": description},
        "commands": commands,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build Pumpkin Market metadata JSON.")
    parser.add_argument(
        "--storefront",
        type=Path,
        default=STOREFRONT_PATH,
        help="Path to docs/storefront/pumpkin.md",
    )
    parser.add_argument(
        "--commands",
        type=Path,
        default=COMMANDS_PATH,
        help="Path to .github/market-commands.json",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=OUTPUT_PATH,
        help="Output path for generated metadata JSON",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Validate metadata generation without writing any file",
    )
    args = parser.parse_args(argv)

    try:
        metadata = build_metadata(args.storefront, args.commands)
    except (OSError, json.JSONDecodeError, ValueError) as exc:
        print(f"build-market-metadata: {exc}", file=sys.stderr)
        return 1

    if args.check:
        print(
            f"build-market-metadata: OK ({len(metadata['translatedDescriptions']['en-US'])} chars, "
            f"{len(metadata['commands'])} commands)"
        )
        return 0

    args.output.write_text(json.dumps(metadata, indent=2) + "\n", encoding="utf-8")
    print(f"build-market-metadata: wrote {args.output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
