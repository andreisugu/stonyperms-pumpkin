#!/usr/bin/env python3
"""Unit tests for scripts/build-market-metadata.py."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "build-market-metadata.py"
SPEC = importlib.util.spec_from_file_location("build_market_metadata_stonyperms", SCRIPT_PATH)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MOD
SPEC.loader.exec_module(MOD)


class MarketMetadataTests(unittest.TestCase):
    def test_render_description_strips_wide_images_and_adds_heading(self) -> None:
        source = (
            "![Banner](https://example.invalid/storefront-banner-pumpkin.png)\n\n"
            "[![Editor](https://example.invalid/stonyperms-web-editor.png)](https://example.invalid)\n\n"
            "Body text with shields badges.\n"
        )
        rendered = MOD.render_description(source)
        self.assertTrue(rendered.startswith("# StonyPerms for PumpkinMC\n\n"))
        self.assertNotIn("storefront-banner-pumpkin.png", rendered)
        self.assertNotIn("stonyperms-web-editor.png", rendered)
        self.assertIn("Body text with shields badges.", rendered)
        self.assertNotIn("\n\n\n", rendered)

    def test_strips_html_comments_preserving_fences_and_inline_code(self) -> None:
        source = (
            "# Title\n\n"
            "<!-- BEGIN GENERATED: intro -->\n"
            "Hello world.\n"
            "<!-- END GENERATED: intro -->\n\n"
            "Inline `<!-- kept -->` example.\n\n"
            "```html\n"
            "```not-a-close\n"
            "<!-- literal example inside fence -->\n"
            "```\n\n"
            "<!--\nmulti-line\ncomment\n-->\n"
            "Footer.\n"
        )
        rendered = MOD.strip_html_comments_outside_fences(source)
        self.assertNotIn("BEGIN GENERATED", rendered)
        self.assertNotIn("END GENERATED", rendered)
        self.assertNotIn("multi-line", rendered)
        self.assertIn("`<!-- kept -->`", rendered)
        self.assertIn("<!-- literal example inside fence -->", rendered)
        self.assertIn("Hello world.", rendered)
        self.assertIn("Footer.", rendered)

    def test_render_description_rejects_leaked_markers(self) -> None:
        cases = {
            "open comment in fence": "```md\n<!-- BEGIN GENERATED: bad -->\n```\n",
            "close comment in fence": "```md\n--> bad\n```\n",
            "generated marker in text": "# Title\n\nEND GENERATED: bad\n",
            "comment in inline code": "Text `<!-- leaked -->`\n",
            "unclosed comment": "# Title\n\n<!-- unclosed comment\nBody text.\n",
            "empty description": "<!-- only a comment -->\n",
        }
        for label, source in cases.items():
            with self.subTest(label=label), self.assertRaises(ValueError):
                MOD.render_description(source)

    def test_validate_commands_accepts_valid_and_rejects_leaks(self) -> None:
        valid = [
            {
                "name": "stonyperms",
                "aliases": ["sp"],
                "permission": "stonyperms.use",
                "description": {"en-US": "Root command."},
                "display_order": 0,
            }
        ]
        self.assertEqual(MOD.validate_commands(valid), valid)

        invalid_cases = {
            "empty": [],
            "duplicate name": valid + [{**valid[0], "display_order": 1}],
            "duplicate order": valid + [{**valid[0], "name": "other"}],
            "whitespace alias": [{**valid[0], "aliases": ["   "]}],
            "whitespace permission": [{**valid[0], "permission": " "}],
            "boolean order": [{**valid[0], "display_order": True}],
            "missing en-US": [{**valid[0], "description": {}}],
            "leaked comment in name": [{**valid[0], "name": "sp <!-- internal -->"}],
            "leaked comment in alias": [{**valid[0], "aliases": ["<!-- internal -->"]}],
            "leaked comment in permission": [{**valid[0], "permission": "p -->"}],
            "leaked comment in description": [
                {**valid[0], "description": {"en-US": "Root <!-- internal -->"}}
            ],
            "leaked generated marker": [{**valid[0], "description": {"en-US": "BEGIN GENERATED"}}],
            "leaked marker in extra field": [{**valid[0], "notes": "<!-- internal -->"}],
        }
        for label, commands in invalid_cases.items():
            with self.subTest(label=label), self.assertRaises(ValueError):
                MOD.validate_commands(commands)
                MOD._check_forbidden(json.dumps(commands), "commands")

    def test_check_and_output_on_repo_files(self) -> None:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = MOD.main(["--check"])
        self.assertEqual(status, 0)
        self.assertIn("OK", out.getvalue())

        root = SCRIPT_PATH.parent.parent
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "market-metadata.json"
            err = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
                status = MOD.main(["--output", str(output)])
            self.assertEqual(status, 0, err.getvalue())
            metadata = json.loads(output.read_text(encoding="utf-8"))
            desc = metadata["translatedDescriptions"]["en-US"]
            expected_commands = json.loads((root / ".github" / "market-commands.json").read_text())
            self.assertEqual(metadata["commands"], expected_commands)
            self.assertTrue(desc.startswith("# StonyPerms for PumpkinMC\n\n"))
            for snippet in MOD.FORBIDDEN_SNIPPETS:
                self.assertNotIn(snippet, desc)
                self.assertNotIn(snippet, json.dumps(metadata["commands"]))
            self.assertNotIn("storefront-banner-pumpkin.png", desc)
            self.assertNotIn("stonyperms-web-editor.png", desc)

            for label, body in {
                "fenced generated marker": "```md\n<!-- BEGIN GENERATED: bad -->\n```\nBody.\n",
                "plain generated marker": "END GENERATED: bad\nBody.\n",
                "unclosed comment": "<!-- unclosed\nBody.\n",
            }.items():
                leaked_storefront = Path(tmp) / "pumpkin.md"
                leaked_storefront.write_text("# Title\n\n" + body, encoding="utf-8")
                err = io.StringIO()
                with self.subTest(label=label), contextlib.redirect_stderr(err):
                    status = MOD.main(["--storefront", str(leaked_storefront), "--check"])
                self.assertEqual(status, 1)
                self.assertIn("forbidden internal marker", err.getvalue())


if __name__ == "__main__":
    unittest.main()
