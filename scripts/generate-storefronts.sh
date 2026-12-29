#!/usr/bin/env bash
#
# generate-storefronts.sh - generate auto-updated storefront description READMEs for stonyperms-pumpkin.
#
# Reads live Pumpkin plugin API and Rust toolchain pins directly from Cargo.lock, Cargo.toml,
# and rust-toolchain.toml so Pumpkin Market and storefront descriptions never drift.
#
# Usage:
#   scripts/generate-storefronts.sh           # regenerate docs/storefront/ in place
#   scripts/generate-storefronts.sh --check   # verify committed files match generated output
#
# Exit status: 0 up to date / generated; 1 drift detected in --check mode; 2 bad usage.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
OUT_DIR="$REPO_ROOT/docs/storefront"
CHECK=false

usage() {
    cat <<'USAGE'
usage: scripts/generate-storefronts.sh [--check]

Generates storefront-ready Markdown descriptions under docs/storefront/ using live
dependency pins from Cargo.lock, Cargo.toml, and rust-toolchain.toml.

  --check     exit 1 if committed files under docs/storefront/ differ from generated output
  -h, --help  show this message
USAGE
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --check)
            CHECK=true
            shift
            ;;
        *)
            printf 'generate-storefronts: unknown argument %s\n' "$1" >&2
            exit 2
            ;;
    esac
done

PUMPKIN_API_VER=$(awk '
    /^\[\[package\]\]$/ { in_pkg = 0 }
    /^name = "pumpkin-plugin-api"$/ { in_pkg = 1; next }
    in_pkg && /^version = / { gsub(/^version = "|"/, ""); print; exit }
' "$REPO_ROOT/Cargo.lock")

PUMPKIN_HOST_VER=$(sed -nE 's/^PUMPKIN_VERSION="\$\{PUMPKIN_VERSION:-([^}]+)\}"/\1/p' "$REPO_ROOT/scripts/smoke-test.sh" | head -n 1)
PUMPKIN_MC_META="${PUMPKIN_HOST_VER#*+}"
PUMPKIN_MC_JAVA="${PUMPKIN_MC_META%%-*}"
PUMPKIN_MC_BEDROCK_RAW="${PUMPKIN_MC_META#*-}"
if [[ "$PUMPKIN_MC_BEDROCK_RAW" == 1.* ]]; then
    PUMPKIN_MC_BEDROCK="$PUMPKIN_MC_BEDROCK_RAW"
else
    PUMPKIN_MC_BEDROCK="1.${PUMPKIN_MC_BEDROCK_RAW}"
fi

PUMPKIN_API_BADGE=$(printf '%s' "$PUMPKIN_API_VER" | sed 's/-/--/g; s/+/%2B/g')
PUMPKIN_HOST_BADGE=$(printf '%s' "$PUMPKIN_HOST_VER" | sed 's/-/--/g; s/+/%2B/g')
RUST_CHANNEL=$(sed -nE 's/^channel[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$REPO_ROOT/rust-toolchain.toml" | head -n 1)
RUST_EDITION=$(sed -nE 's/^edition[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1)
WASM_TARGET=$(sed -nE 's/^targets[[:space:]]*=[[:space:]]*\["([^"]+)".*/\1/p' "$REPO_ROOT/rust-toolchain.toml" | head -n 1)

for var_name in PUMPKIN_API_VER PUMPKIN_HOST_VER PUMPKIN_MC_JAVA PUMPKIN_MC_BEDROCK RUST_CHANNEL RUST_EDITION WASM_TARGET; do
    if [[ -z "${!var_name}" ]]; then
        printf 'generate-storefronts: failed to extract %s from project metadata\n' "$var_name" >&2
        exit 1
    fi
done

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

cat > "$STAGE/pumpkin.md" <<EOF
![StonyPerms Pumpkin](https://raw.githubusercontent.com/andreisugu/stonyperms-pumpkin/main/docs/assets/storefront-banner-pumpkin.png)

[![Pumpkin Host](https://img.shields.io/badge/Pumpkin-${PUMPKIN_HOST_BADGE}-f97316?style=flat-square)](https://pumpkinmc.org/)
[![Pumpkin API](https://img.shields.io/badge/Plugin_API-${PUMPKIN_API_BADGE}-ea580c?style=flat-square)](https://docs.pumpkinmc.org/plugin-dev/introduction)
[![Rust](https://img.shields.io/badge/Rust_${RUST_EDITION}-${RUST_CHANNEL}-000000?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![WASM Target](https://img.shields.io/badge/Target-${WASM_TARGET//-/--}-7c3aed?style=flat-square)](https://docs.pumpkinmc.org/plugin-dev/introduction)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue?style=flat-square)](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/LICENSE)

**StonyPerms Pumpkin** is an Apache-2.0 WebAssembly permissions plugin (\`${WASM_TARGET}\`, smoke-tested on Pumpkin \`${PUMPKIN_HOST_VER}\` using v0.2 WIT / \`pumpkin-plugin-api ${PUMPKIN_API_VER}\`) for **[PumpkinMC](https://pumpkinmc.org/)** — built to scale from a single standalone server up to a mixed multi-server network with a port-free encrypted web editor.

[![StonyPermsWeb Editor](https://raw.githubusercontent.com/andreisugu/stonyperms-gate/main/docs/assets/stonyperms-web-editor.png)](https://stonyperms.192015145.xyz/editor?demo=1)

---

## Why StonyPerms?

- **Built for mixed-platform networks (Gate & Velocity bridge):** Connect PumpkinMC in \`bridge\` mode to **Minekube Gate** or **Velocity** proxies and share one live permission store across **PumpkinMC, Paper/Folia, Fabric/Quilt, and NeoForge** servers — with \`ETag\` snapshot caching, optional bounded \`/v1/events\` polling, \`fail_closed\` / stale-grace policies, and automatic \`minecraft:command.<cmd>\` → \`minecraft.command.<cmd>\` fallback so shared rules work identically everywhere.
- **Port-free, zero-knowledge Web Editor (\`StonyPermsWeb\` + \`SP1E\`):** Edit groups, users, tracks, contexts, and affixes in your browser without exposing any HTTP port on your Pumpkin server. Bridge mode uses **Live Save** through your proxy hub; standalone mode encrypts sessions client-side with **AES-256-GCM (\`SP1E\`)** (key stays strictly in the browser \`#fragment\`, short \`p1_\` apply codes, self-hostable relay or automatic offline \`#data=sp1_\` / \`.spedit\` fallback).
- **Web Permission Tree (\`/sp tree\`) & Verbose Web Paste (\`/sp verbose paste\`):** Visualize observed and stored permission nodes as an interactive, player-color-coded tree in the browser, or record live permission checks and paste traces directly into the web viewer for fast debugging.
- **Conditional Bulk Updates (\`/sp bulkupdate\`):** Run dry-run previews with clickable in-game confirmation for \`update\`/\`delete\` operations across \`all\`, \`groups\`, or \`users\` with \`where\`/\`and\` filters (\`==\`, \`!=\`, \`~~\`, \`!~\`).
- **Regex (\`r=...\`) & Shorthand Engine with Cross-Language Conformance:** Evaluates wildcards, explicit denials, brace shorthand, regex nodes, per-server/world contexts, inheritance weights, expiry, and tracks — continuously verified in CI against a shared Go/Java/Rust conformance suite.
- **Dual Storage, Native LuckPerms Migration & Built-in Chat Formatting:** Runs zero-dependency pure-Rust JSON out of the box (this Market \`.wasm\`) or standalone SQLite via the optional \`-sqlite.wasm\` build on GitHub Releases (sharing Gate and Java's 16-table schema), imports LuckPerms \`.json.gz\` backups natively, and formats chat prefixes/suffixes directly without requiring an extra chat plugin.

---

## Migrating from LuckPerms

Export from LuckPerms (\`/lp export lp-migration\`), copy \`lp-migration.json.gz\` into \`plugins/data/stonyperms-pumpkin/exports/\`, and run \`/stonyperms import luckperms lp-migration.json.gz --replace\`. Groups, weights, prefixes/suffixes, contexts, regex \`r=\` nodes, temporary expiries, tracks, and users import natively, and \`/stonyperms\` mirrors LuckPerms' full CLI command tree.

> **Supported Versions Policy:** StonyPerms targets the modern Minecraft era: **PumpkinMC ${PUMPKIN_HOST_VER}** on \`${PUMPKIN_MC_JAVA}\` Java / \`${PUMPKIN_MC_BEDROCK}\` Bedrock (following Pumpkin's host WIT version), plus **Minecraft ${PUMPKIN_MC_JAVA}+ / Java 25+** on Paper/Folia, Fabric/Quilt, and NeoForge, with Minekube Gate and Velocity following their own host versions. Legacy Minecraft \`1.8\`–\`1.21\` backports are not supported today and are not a committed roadmap item; a low-priority Paper/Folia compatibility investigation is tracked internally. If you need older versions today, LuckPerms remains the right tool for that line.

---

## Two Operating Modes

| Mode | Best For | Storage / Source of Truth |
| :--- | :--- | :--- |
| **\`standalone\`** *(default)* | Single PumpkinMC servers with zero proxy requirement | Canonical in-process engine backed by **JSON** (default, pure Rust) or **SQLite** (optional \`stonyperms-pumpkin-<version>-sqlite.wasm\` artifact) |
| **\`bridge\`** | Multi-server networks behind **StonyPerms Gate** or **StonyPerms Velocity** | Fetches evaluated snapshots over Bearer HTTP with \`ETag\` caching, optional bounded \`/v1/events\` polling, and \`fail_closed\` / stale-grace policies |

---

## Key Features

- **Native Pumpkin WASM Component:** Built cleanly for \`${WASM_TARGET}\` against \`pumpkin-plugin-api ${PUMPKIN_API_VER}\` and verified on Pumpkin \`${PUMPKIN_HOST_VER}\` (Minecraft \`${PUMPKIN_MC_JAVA}\` Java / \`${PUMPKIN_MC_BEDROCK}\` Bedrock). Requests only minimal host capabilities: \`http.outbound\`, \`fs.read.data\`, and \`fs.write.data\`.
- **Full Spec Conformance:** Evaluates exact nodes, wildcards (\`*\`, \`prefix.*\`), explicit denials, shorthand expansion, regex (\`r=...\`), per-server/world contexts, inheritance weights, expiry, and tracks — verified against the shared cross-language conformance spec in CI. Checks PumpkinMC's native \`minecraft:command.<cmd>\` node first and falls back to \`minecraft.command.<cmd>\` when undefined so shared cross-network rules work alongside Paper and Fabric \`VanillaPermissions\`.
- **Complete \`/stonyperms\` & \`/sp\` CLI & Interactive Help:** Registers \`/stonyperms\` and \`/sp\` in both standalone and bridge modes (Gate uses \`/spg\`, Velocity uses \`/spv\`). Includes 4-page / 9-topic clickable help (\`/sp help <topic>\`), runnable error hints, inline clickable pagination & \`bulkupdate\` confirm buttons, token-aware tab-completion, diagnostics (\`status\`, \`info\`, \`health\`, \`check\`, \`verbose\`, \`search\`), full \`user\` / \`group\` / \`track\` management, \`log\` audit trail, and \`export\` / \`import\` (\`.json\` & \`.json.gz\`) interchangeable with Gate and Java.
- **StonyPermsWeb Integration (Bridge & Standalone):** \`/sp editor\`, \`/sp tree\`, \`/sp verbose paste\`, and \`/sp applyedits\` open [StonyPermsWeb](https://stonyperms.192015145.xyz/) with clickable chat buttons — using Live Save through your Gate or Velocity hub in bridge mode, or **SP1E zero-knowledge AES-256-GCM encrypted links** (short \`p1_\` apply codes, key kept strictly in the browser \`#fragment\`, self-hostable or opt-out via \`web_paste_url = ""\`) with automatic offline \`sp1_\`/\`sp2_\` + \`.spedit\` fallback in standalone mode.
- **Two Ready-to-Drop WASM Variants:**
  - \`stonyperms-pumpkin-<version>.wasm\` — pure Rust, supports \`bridge\` and \`standalone\` JSON.
  - \`stonyperms-pumpkin-<version>-sqlite.wasm\` — adds \`standalone.storage_type = "sqlite"\` using Gate's exact 16-table schema.

---

## Installation & Quick Start

1. Download the latest \`stonyperms-pumpkin\` \`.wasm\` artifact from the **Download / Versions** tab above (or grab the optional \`-sqlite.wasm\` variant for standalone SQLite from [GitHub Releases](https://github.com/andreisugu/stonyperms-pumpkin/releases)).
2. Copy the \`.wasm\` file into your Pumpkin server's \`plugins/\` directory.
3. On Pumpkin \`0.3.1+\` / headless servers, pre-approve the plugin's three minimal WASI capabilities in \`pumpkin.toml\` so startup does not pause on an interactive prompt:

\`\`\`toml
[plugins.overrides."stonyperms-pumpkin"]
allowed_permissions = ["http.outbound", "fs.read.data", "fs.write.data"]
\`\`\`

4. Start Pumpkin once to generate \`plugins/data/stonyperms-pumpkin/config.toml\`.

### Bridge Example (\`plugins/data/stonyperms-pumpkin/config.toml\`)

\`\`\`toml
mode = "bridge"
server_name = "pumpkin"

[bridge]
url = "http://127.0.0.1:8737"
token_file = "/etc/stonyperms/read.token"
write_enabled = false
fail_closed = true
use_stale_on_error = true
refresh_seconds = 30
stale_grace_seconds = 300
sse_enabled = false
sse_poll_seconds = 5
\`\`\`

### Standalone Example (\`plugins/data/stonyperms-pumpkin/config.toml\`)

\`\`\`toml
mode = "standalone"

[standalone]
storage_type = "json" # or "sqlite" with stonyperms-pumpkin-<version>-sqlite.wasm
storage_dir = "data"
\`\`\`

---

## Privacy, Security & Network Access

- **Open source, sandboxed & zero telemetry:** Licensed under Apache-2.0, compiled to sandboxed \`${WASM_TARGET}\` with only \`http.outbound\`, \`fs.read.data\`, and \`fs.write.data\`. Zero analytics, zero background update checks, zero obfuscation, and zero dynamic binary downloads.
- **Explicit, admin-controlled network access only:**
  - Optional \`bridge\` mode connects solely to the server admin's own configured Gate or Velocity hub URL.
  - In standalone mode, running \`/sp editor\`, \`/sp tree\`, or \`/sp verbose paste\` encrypts the session **locally** with AES-256-GCM (the 256-bit key stays strictly in the URL \`#fragment\`, never sent to any server; 1-hour expiry; deleted on apply) and uploads only ciphertext to the open-source relay \`https://stonyperms-paste.192015145.xyz\`. Set \`[standalone] web_paste_url = ""\` to opt out completely (offline \`#data=sp1_\` URLs) or point it at your own self-hosted relay.

---

## StonyPerms Family

| Variant | Platform | Source & Docs |
| :--- | :--- | :--- |
| **StonyPerms Pumpkin** *(this listing)* | PumpkinMC (\`${PUMPKIN_HOST_VER}\`, Rust WASM) | [GitHub](https://github.com/andreisugu/stonyperms-pumpkin) |
| **StonyPerms Gate** | Minekube Gate Proxy Hub (Go) | [GitHub](https://github.com/andreisugu/stonyperms-gate) |
| **StonyPerms Velocity** | Velocity Proxy Hub & Bridge (Java) | [GitHub](https://github.com/andreisugu/stonyperms-java) |
| **StonyPerms Paper** | Paper / Folia Server (Vault + PlaceholderAPI) | [GitHub](https://github.com/andreisugu/stonyperms-java) |
| **StonyPerms Fabric** | Fabric / Quilt Server (\`fabric-permissions-api\`) | [GitHub](https://github.com/andreisugu/stonyperms-java) |
| **StonyPerms NeoForge** | NeoForge Server (\`PermissionAPI\`) | [GitHub](https://github.com/andreisugu/stonyperms-java) |

---

## Links & Support

- **Web Editor & Wiki:** [stonyperms.192015145.xyz](https://stonyperms.192015145.xyz/)
- **Source & Docs:** [github.com/andreisugu/stonyperms-pumpkin](https://github.com/andreisugu/stonyperms-pumpkin)
- **Install & Parity Matrix:** [docs/install.md](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/docs/install.md) · [docs/parity.md](https://github.com/andreisugu/stonyperms-pumpkin/blob/main/docs/parity.md)
- **Community Discord:** [discord.gg/hMpK3QpXKn](https://discord.gg/hMpK3QpXKn)
EOF

cat > "$STAGE/README.md" <<'EOF'
# StoreFront Descriptions (`stonyperms-pumpkin`)

Auto-generated, storefront-ready Markdown descriptions using pure GitHub-Flavored Markdown (no raw HTML wrappers) and absolute HTTPS PNG banners + dynamic Shields.io badges.

| Variant | Description File | Recommended Storefronts | Project Icon (`512x512` PNG) | Banner (`1200x320` PNG) |
| :--- | :--- | :--- | :--- | :--- |
| **StonyPerms Pumpkin** | [`pumpkin.md`](pumpkin.md) | Pumpkin Market (`market.pumpkinmc.org`), Modrinth, GitHub | [`docs/assets/storefront-icon.png`](../assets/storefront-icon.png) | [`docs/assets/storefront-banner-pumpkin.png`](../assets/storefront-banner-pumpkin.png) |

## Format Notes

- **Descriptions:** Copy the contents of [`pumpkin.md`](pumpkin.md) directly into Pumpkin Market (`market.pumpkinmc.org`) or any Markdown storefront description editor.
- **Images:** Uses `PNG` banners hosted from `raw.githubusercontent.com` plus `img.shields.io` dynamic release/platform badges for universal storefront rendering. Upload [`docs/assets/storefront-icon.png`](../assets/storefront-icon.png) (`512x512` PNG) as the project icon/avatar.
- **Auto-updated:** Regenerated from `Cargo.lock`, `Cargo.toml`, and `rust-toolchain.toml` by `./scripts/generate-storefronts.sh` and verified in CI (`--check`) plus `.github/workflows/storefront-sync.yml`.
EOF

if [[ "$CHECK" == true ]]; then
    drift=0
    for f in pumpkin.md README.md; do
        if [[ ! -f "$OUT_DIR/$f" ]] || ! cmp -s "$STAGE/$f" "$OUT_DIR/$f"; then
            printf 'generate-storefronts: drift detected in docs/storefront/%s\n' "$f" >&2
            diff -u "$OUT_DIR/$f" "$STAGE/$f" >&2 || true
            drift=1
        fi
    done
    if [[ "$drift" -ne 0 ]]; then
        printf 'generate-storefronts: run ./scripts/generate-storefronts.sh to refresh docs/storefront/\n' >&2
        exit 1
    fi
    printf 'generate-storefronts: docs/storefront/ is up to date\n'
    exit 0
fi

mkdir -p "$OUT_DIR"
cp "$STAGE/pumpkin.md" "$OUT_DIR/pumpkin.md"
cp "$STAGE/README.md" "$OUT_DIR/README.md"
printf 'generate-storefronts: wrote docs/storefront/{pumpkin.md,README.md}\n'
