#!/usr/bin/env bash
#
# check-family-parity.sh - verify cross-repository parity across the StonyPerms family.
#
# Expects sibling checkouts of stonyperms-gate, stonyperms-java, and stonyperms-pumpkin
# next to this repository. Checks:
#   1. spec/ checksums and byte-for-byte parity across all three repositories.
#   2. StonyPermsWeb static asset parity between stonyperms-gate/web and Velocity's bundle,
#      plus static route list parity across Gate web.go, Java StonyPermsHttpServer, and sync-web-assets.sh.
#   3. StoreFront descriptions and PNG assets across all 6 variants (Gate, Velocity, Paper, Fabric, NeoForge, Pumpkin).
#   4. Governance parity: AGENTS.md present in all three repos; docs/updater-playbook.md and
#      check-family-parity.sh byte-for-byte in sync.
#   5. Upstream watcher unit tests (test_check_upstream.py) and shellcheck (when available).
#   6. Launch, SEO, wiki link, README, and declarative repo-metadata hygiene (plus release-locked Pages).
#   7. Optionally (--check-github): verifies live GitHub repo descriptions/homepages/topics via gh.
#   8. Optionally (--with-tests): runs Go, Java, and Rust test suites together.
#
# Usage:
#   scripts/check-family-parity.sh [--with-tests] [--check-github]
#
# Exit status: 0 all checks pass; 1 parity drift or test failure; 2 bad usage.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SIBLINGS=$(dirname "$REPO_ROOT")

GATE_DIR="$SIBLINGS/stonyperms-gate"
JAVA_DIR="$SIBLINGS/stonyperms-java"
PUMPKIN_DIR="$SIBLINGS/stonyperms-pumpkin"

WITH_TESTS=false
CHECK_GITHUB=false

usage() {
    cat <<'USAGE'
usage: scripts/check-family-parity.sh [--with-tests] [--check-github]

Verifies spec/, StonyPermsWeb, static asset route, launch hygiene, and governance parity across
../stonyperms-gate, ../stonyperms-java, and ../stonyperms-pumpkin.

  --with-tests    also run go test, ./gradlew check, and cargo test across all three repos
  --check-github  verify live GitHub descriptions, homepages, and topics match family-metadata.json
  -h, --help      show this message
USAGE
}

fail() {
    printf 'check-family-parity: %s\n' "$*" >&2
    exit 1
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --with-tests)
            WITH_TESTS=true
            shift
            ;;
        --check-github)
            CHECK_GITHUB=true
            shift
            ;;
        *)
            printf 'check-family-parity: unknown argument %s\n' "$1" >&2
            exit 2
            ;;
    esac
done

for dir in "$GATE_DIR" "$JAVA_DIR" "$PUMPKIN_DIR"; do
    [[ -d "$dir" ]] || fail "missing sibling checkout: $dir"
done

printf '=== 1. Spec parity (Gate == Java == Pumpkin) ===\n'
(cd "$GATE_DIR/spec" && sha256sum -c SHA256SUMS >/dev/null)
(cd "$JAVA_DIR/core/src/test/resources/spec" && sha256sum -c SHA256SUMS >/dev/null)
(cd "$PUMPKIN_DIR/spec" && sha256sum -c SHA256SUMS >/dev/null)

diff -u "$GATE_DIR/spec/SHA256SUMS" "$JAVA_DIR/core/src/test/resources/spec/SHA256SUMS" ||
    fail "spec/SHA256SUMS drifted between stonyperms-gate and stonyperms-java"
diff -u "$GATE_DIR/spec/SHA256SUMS" "$PUMPKIN_DIR/spec/SHA256SUMS" ||
    fail "spec/SHA256SUMS drifted between stonyperms-gate and stonyperms-pumpkin"
printf '  spec/: OK across all 3 repositories\n'

printf '=== 2. StonyPermsWeb asset & route parity (Gate == Velocity) ===\n'
"$JAVA_DIR/scripts/sync-web-assets.sh" --check-upstream --from "$GATE_DIR/web" >/dev/null

gate_assets=$(grep -oE 'serveWebAsset\("[^"]+"' "$GATE_DIR/api/web.go" | sed -E 's/^serveWebAsset\("([^"]+)"$/\1/' | LC_ALL=C sort)
java_assets=$(grep -oE 'Map\.entry\("/[^"]+", "[^"|]+\|' "$JAVA_DIR/core/src/main/java/dev/stonyperms/core/server/StonyPermsHttpServer.java" | sed -E 's/^Map\.entry\("\/[^"]+", "([^|]+)\|$/\1/' | LC_ALL=C sort)
if [[ "$gate_assets" != "$java_assets" ]]; then
    diff -u <(printf '%s\n' "$gate_assets") <(printf '%s\n' "$java_assets") || true
    fail "static web asset route list drifted between stonyperms-gate/api/web.go and StonyPermsHttpServer.java"
fi
printf '  web/ assets and static routes: OK\n'

printf '=== 3. StoreFront descriptions & PNG assets (6 variants) ===\n'
for repo_dir in "$GATE_DIR" "$JAVA_DIR" "$PUMPKIN_DIR"; do
    [[ -x "$repo_dir/scripts/generate-storefronts.sh" ]] || fail "missing executable scripts/generate-storefronts.sh in $repo_dir"
    "$repo_dir/scripts/generate-storefronts.sh" --check >/dev/null ||
        fail "docs/storefront/ is out of date in $repo_dir (run ./scripts/generate-storefronts.sh)"
    [[ -s "$repo_dir/docs/assets/storefront-icon.png" ]] || fail "missing docs/assets/storefront-icon.png in $repo_dir"
done
for req in \
    "$GATE_DIR/docs/storefront/gate.md" \
    "$GATE_DIR/docs/assets/storefront-banner-gate.png" \
    "$JAVA_DIR/docs/storefront/velocity.md" \
    "$JAVA_DIR/docs/storefront/paper.md" \
    "$JAVA_DIR/docs/storefront/fabric.md" \
    "$JAVA_DIR/docs/storefront/neoforge.md" \
    "$JAVA_DIR/docs/storefront/mods.md" \
    "$JAVA_DIR/docs/storefront/hangar.md" \
    "$JAVA_DIR/docs/assets/storefront-banner-velocity.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-paper.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-fabric.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-neoforge.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-mods.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-hangar.png" \
    "$PUMPKIN_DIR/docs/storefront/pumpkin.md" \
    "$PUMPKIN_DIR/docs/assets/storefront-banner-pumpkin.png"; do
    [[ -s "$req" ]] || fail "missing storefront file: $req"
done
printf '  docs/storefront/ & PNG assets: OK across all 6 variants\n'

printf '=== 4. Governance, playbook & parity script sync ===\n'
for repo_dir in "$GATE_DIR" "$JAVA_DIR" "$PUMPKIN_DIR"; do
    [[ -f "$repo_dir/AGENTS.md" ]] || fail "missing AGENTS.md in $repo_dir"
    [[ -f "$repo_dir/docs/updater-playbook.md" ]] || fail "missing docs/updater-playbook.md in $repo_dir"
    [[ -f "$repo_dir/scripts/check-family-parity.sh" ]] || fail "missing scripts/check-family-parity.sh in $repo_dir"
done
cmp -s "$GATE_DIR/docs/updater-playbook.md" "$JAVA_DIR/docs/updater-playbook.md" ||
    fail "docs/updater-playbook.md differs between stonyperms-gate and stonyperms-java"
cmp -s "$GATE_DIR/docs/updater-playbook.md" "$PUMPKIN_DIR/docs/updater-playbook.md" ||
    fail "docs/updater-playbook.md differs between stonyperms-gate and stonyperms-pumpkin"
cmp -s "$GATE_DIR/scripts/check-family-parity.sh" "$JAVA_DIR/scripts/check-family-parity.sh" ||
    fail "scripts/check-family-parity.sh differs between stonyperms-gate and stonyperms-java"
cmp -s "$GATE_DIR/scripts/check-family-parity.sh" "$PUMPKIN_DIR/scripts/check-family-parity.sh" ||
    fail "scripts/check-family-parity.sh differs between stonyperms-gate and stonyperms-pumpkin"
cmp -s "$GATE_DIR/scripts/generate-release-notes.sh" "$JAVA_DIR/scripts/generate-release-notes.sh" ||
    fail "scripts/generate-release-notes.sh differs between stonyperms-gate and stonyperms-java"
cmp -s "$GATE_DIR/scripts/generate-release-notes.sh" "$PUMPKIN_DIR/scripts/generate-release-notes.sh" ||
    fail "scripts/generate-release-notes.sh differs between stonyperms-gate and stonyperms-pumpkin"
cmp -s "$GATE_DIR/scripts/git-version.sh" "$JAVA_DIR/scripts/git-version.sh" ||
    fail "scripts/git-version.sh differs between stonyperms-gate and stonyperms-java"
cmp -s "$GATE_DIR/scripts/git-version.sh" "$PUMPKIN_DIR/scripts/git-version.sh" ||
    fail "scripts/git-version.sh differs between stonyperms-gate and stonyperms-pumpkin"
cmp -s "$GATE_DIR/scripts/check-release-parity.sh" "$JAVA_DIR/scripts/check-release-parity.sh" ||
    fail "scripts/check-release-parity.sh differs between stonyperms-gate and stonyperms-java"
cmp -s "$GATE_DIR/scripts/check-release-parity.sh" "$PUMPKIN_DIR/scripts/check-release-parity.sh" ||
    fail "scripts/check-release-parity.sh differs between stonyperms-gate and stonyperms-pumpkin"
printf '  AGENTS.md, docs/updater-playbook.md & shared scripts: OK\n'

printf '=== 5. Upstream watcher unit tests & shellcheck ===\n'
for repo_dir in "$GATE_DIR" "$JAVA_DIR" "$PUMPKIN_DIR"; do
    [[ -f "$repo_dir/scripts/test_check_upstream.py" ]] || fail "missing scripts/test_check_upstream.py in $repo_dir"
    (cd "$repo_dir" && python3 -B -m unittest discover -s scripts -p 'test_check_upstream.py' >/dev/null) ||
        fail "test_check_upstream.py failed in $repo_dir"
    if command -v shellcheck >/dev/null 2>&1; then
        (cd "$repo_dir" && shellcheck scripts/*.sh) ||
            fail "shellcheck failed in $repo_dir"
    fi
done
printf '  watcher unit tests & shellcheck: OK across all 3 repositories\n'

printf '=== 6. Launch, SEO, wiki links, README & Pages lockstep hygiene ===\n'
python3 - "$GATE_DIR" "$JAVA_DIR" "$PUMPKIN_DIR" <<'PY'
import json
import os
import re
import sys

gate_dir, java_dir, pumpkin_dir = sys.argv[1:4]
errors = []

# 6a. Validate all internal /wiki/<slug> references resolve to defined slugs
wiki_path = os.path.join(gate_dir, "web", "wiki-data.js")
wiki_src = open(wiki_path, encoding="utf-8").read()
slugs = set(re.findall(r'slug:\s*"([^"]+)"', wiki_src))
if not slugs:
    errors.append("no wiki slugs found in web/wiki-data.js")
for rel in ("web/wiki-data.js", "web/app.js", "web/index.html"):
    txt = open(os.path.join(gate_dir, rel), encoding="utf-8").read()
    for pat in (r'href="/wiki/([a-z0-9-]+)', r"wikiHref\('([a-z0-9-]+)'"):
        for m in re.finditer(pat, txt):
            if m.group(1) not in slugs:
                errors.append(f"{rel}: broken wiki link -> /wiki/{m.group(1)}")

# 6b. Validate SEO, OpenGraph, theme, Dark Reader, no hardcoded version & no false YAML storage claim in web/
index_html = open(os.path.join(gate_dir, "web", "index.html"), encoding="utf-8").read()
app_js = open(os.path.join(gate_dir, "web", "app.js"), encoding="utf-8").read()
wiki_js = open(os.path.join(gate_dir, "web", "wiki-data.js"), encoding="utf-8").read()
if "YAML/JSON storage" in app_js or "YAML/JSON storage" in index_html:
    errors.append("web/ claims 'YAML/JSON storage', but StonyPerms has no YAML storage backend (JSON/SQLite/MySQL/PostgreSQL only)")
if '"duration":"30d"' in wiki_js:
    errors.append("web/wiki-data.js contains broken curl payload \"duration\":\"30d\" (must use durationSeconds)")
if "Pumpkin always registers" in wiki_js:
    errors.append("web/wiki-data.js falsely claims 'Pumpkin always registers' /stonyperms only")
if "not a committed roadmap item" not in wiki_js:
    errors.append("web/wiki-data.js Supported Versions Policy must state legacy backports are not a committed roadmap item")
if "No backports to Minecraft" in wiki_js:
    errors.append("web/wiki-data.js Supported Versions Policy makes a hard no-backports promise; keep it consistent with the low-priority Paper/Folia investigation")
if "low-priority Paper/Folia compatibility investigation" not in wiki_js:
    errors.append("web/wiki-data.js Supported Versions Policy must mention the low-priority Paper/Folia compatibility investigation")
for needle, label in (
    ('name="description"', "meta description"),
    ('property="og:title"', "og:title"),
    ('property="og:description"', "og:description"),
    ('property="og:image"', "og:image"),
    ('name="twitter:card"', "twitter:card"),
    ('name="color-scheme"', "meta color-scheme"),
    ("darkreader-lock", "Dark Reader lock support"),
):
    if needle not in index_html:
        errors.append(f"web/index.html missing {label} ({needle})")
if re.search(r'id="web-version">v[0-9]+\.[0-9]+\.[0-9]+<', index_html):
    errors.append("web/index.html hardcodes a literal release version in #web-version (must stay 'dev' and be stamped by Pages/server)")

# 6c. Validate Pages deploys on v* tags (staying in lockstep with embedded web assets)
pages_yml = open(os.path.join(gate_dir, ".github", "workflows", "pages.yml"), encoding="utf-8").read()
if '"v*"' not in pages_yml and "'v*'" not in pages_yml:
    errors.append(".github/workflows/pages.yml must trigger on v* release tags")
if "branches: [main]" in pages_yml:
    errors.append(".github/workflows/pages.yml deploys on main push; keep it tag-locked so Pages cannot drift ahead of releases")
if "og-image.png" not in pages_yml:
    errors.append(".github/workflows/pages.yml must stage _site/og-image.png")

# 6d. Validate README links, dual-hub mentions & no stale @vX.Y.Z install pins across all 3 repos
for name, d in (("stonyperms-gate", gate_dir), ("stonyperms-java", java_dir), ("stonyperms-pumpkin", pumpkin_dir)):
    readme = open(os.path.join(d, "README.md"), encoding="utf-8").read()
    for banned, label in (
        ("full LuckPerms CLI", "overbroad LuckPerms parity claim"),
        ("full LuckPerms-style", "overbroad LuckPerms parity claim"),
        ("LuckPerms' full command tree", "overbroad LuckPerms parity claim"),
    ):
        if banned in readme:
            errors.append(f"{name}/README.md contains {label}: {banned}")
    for needle, label in (
        ('href="LICENSE"', "linked LICENSE badge"),
        ("https://stonyperms.192015145.xyz/", "StonyPermsWeb live URL"),
        ("https://discord.gg/hMpK3QpXKn", "Discord invite"),
        ("Discord-Join_the_Suite", "Join the Suite Discord badge"),
        ("Gate", "Gate hub mention"),
        ("Velocity", "Velocity hub mention"),
        ("Migrating from LuckPerms", "LuckPerms migration section"),
        ("Supported Versions Policy", "Supported Versions Policy callout"),
        ("not a committed roadmap item", "Supported Versions Policy non-commitment wording"),
        ("low-priority Paper/Folia compatibility investigation", "low-priority Paper/Folia investigation note"),
        ("stonyperms-web-editor.png", "StonyPermsWeb Editor preview screenshot"),
    ):
        if needle not in readme:
            errors.append(f"{name}/README.md missing {label}")
    if "No backports to Minecraft `1.8`–`1.21` are planned" in readme:
        errors.append(f"{name}/README.md makes a hard no-backports promise; keep it consistent with the low-priority Paper/Folia investigation")
    for m in re.finditer(r'go get\s+github\.com/andreisugu/stonyperms-gate@v[0-9]+\.[0-9]+\.[0-9]+', readme):
        errors.append(f"{name}/README.md hardcodes stale version pin '{m.group(0)}' (use @latest)")

for sf_path in (
    os.path.join(gate_dir, "docs/storefront/gate.md"),
    os.path.join(java_dir, "docs/storefront/velocity.md"),
    os.path.join(java_dir, "docs/storefront/paper.md"),
    os.path.join(java_dir, "docs/storefront/fabric.md"),
    os.path.join(java_dir, "docs/storefront/neoforge.md"),
    os.path.join(java_dir, "docs/storefront/mods.md"),
    os.path.join(java_dir, "docs/storefront/hangar.md"),
    os.path.join(pumpkin_dir, "docs/storefront/pumpkin.md"),
):
    sf_txt = open(sf_path, encoding="utf-8").read()
    for needle, label in (
        ("Migrating from LuckPerms", "LuckPerms migration section"),
        ("Supported Versions Policy", "Supported Versions Policy note"),
        ("not a committed roadmap item", "Supported Versions Policy non-commitment wording"),
        ("low-priority Paper/Folia compatibility investigation", "low-priority Paper/Folia investigation note"),
        ("stonyperms-web-editor.png", "StonyPermsWeb Editor preview"),
    ):
        if needle not in sf_txt:
            errors.append(f"{os.path.relpath(sf_path, os.path.dirname(gate_dir))} missing {label}")
    if "No backports to Minecraft `1.8`–`1.21` are planned" in sf_txt:
        errors.append(f"{os.path.relpath(sf_path, os.path.dirname(gate_dir))} makes a hard no-backports promise; keep it consistent with the low-priority investigation")
    for banned, label in (
        ("full LuckPerms CLI", "overbroad LuckPerms parity claim"),
        ("full LuckPerms-style", "overbroad LuckPerms parity claim"),
        ("never lock out", "absolute failure-policy promise"),
        ("zero polling delay", "unmeasured sync latency claim"),
        ("sub-second backend cache invalidation", "unmeasured sync latency claim"),
        ("%stonyperms_expiry_<node>%", "incorrect Paper expiry placeholder"),
        ("web.paste_url", "incorrect Paper opt-out key"),
        ("github.com/DrexHD/VanillaPermissions", "external GitHub dependency install direction"),
    ):
        if banned in sf_txt:
            errors.append(f"{os.path.relpath(sf_path, os.path.dirname(gate_dir))} contains {label}: {banned}")

# 6d-ii. Keep bundled demo identities unmistakably fictional and provide an exact 400x400 CurseForge avatar.
demo_src = open(os.path.join(gate_dir, "web", "demo-data.js"), encoding="utf-8").read()
for banned in ("RestlessStone", "Notch", "Dinnerbone", "jeb_", "Larryy_", "069a79f4-44e9-4726-a5be-fca90e38aaf5"):
    if banned in demo_src:
        errors.append(f"web/demo-data.js contains real-looking demo identity or UUID: {banned}")
for expected in ("DemoAdmin", "DemoModerator", "DemoBuilder", "DemoHelper", "DemoUser", "DemoVIP", "DemoPlayer"):
    if expected not in demo_src:
        errors.append(f"web/demo-data.js is missing fictional demo identity: {expected}")
cf_icon = os.path.join(java_dir, "docs", "assets", "storefront-icon-curseforge.png")
if not os.path.isfile(cf_icon):
    errors.append("missing docs/assets/storefront-icon-curseforge.png (exact 400x400 CurseForge avatar)")
else:
    with open(cf_icon, "rb") as icon_file:
        header = icon_file.read(24)
    if len(header) != 24 or header[:8] != b"\x89PNG\r\n\x1a\n" or header[12:16] != b"IHDR":
        errors.append("docs/assets/storefront-icon-curseforge.png is not a valid PNG")
    else:
        width = int.from_bytes(header[16:20], "big")
        height = int.from_bytes(header[20:24], "big")
        if (width, height) != (400, 400):
            errors.append(f"docs/assets/storefront-icon-curseforge.png is {width}x{height}; CurseForge requires exactly 400x400")

# 6e. Validate declarative GitHub repo metadata manifest
meta_path = os.path.join(gate_dir, "docs", "family-metadata.json")
if not os.path.isfile(meta_path):
    errors.append("missing docs/family-metadata.json")
else:
    meta = json.load(open(meta_path, encoding="utf-8"))
    repos = meta.get("repos") or {}
    for expected in ("andreisugu/stonyperms-gate", "andreisugu/stonyperms-java", "andreisugu/stonyperms-pumpkin"):
        entry = repos.get(expected)
        if not entry:
            errors.append(f"docs/family-metadata.json missing {expected}")
            continue
        if not entry.get("description") or not entry.get("homepage") or not entry.get("topics"):
            errors.append(f"docs/family-metadata.json incomplete entry for {expected}")

# 6f. Validate LuckPerms /sp command-surface parity across Gate, Java (core/Fabric/NeoForge), and Pumpkin
def read_tree(root, exts):
    buf = []
    for base, _, files in os.walk(root):
        for fn in sorted(files):
            if any(fn.endswith(ext) for ext in exts):
                buf.append(open(os.path.join(base, fn), encoding="utf-8").read())
    return "\n".join(buf)

gate_cmd = read_tree(os.path.join(gate_dir, "command"), (".go",))
java_cmd = open(os.path.join(java_dir, "core/src/main/java/dev/stonyperms/core/cmd/CommandHandler.java"), encoding="utf-8").read()
fabric_mod = open(os.path.join(java_dir, "fabric/src/main/java/dev/stonyperms/fabric/StonyPermsFabricMod.java"), encoding="utf-8").read()
neoforge_mod = open(os.path.join(java_dir, "neoforge/src/main/java/dev/stonyperms/neoforge/StonyPermsNeoForgeMod.java"), encoding="utf-8").read()
pumpkin_cmd = read_tree(os.path.join(pumpkin_dir, "crates/stonyperms-pumpkin/src/commands"), (".rs",))

canonical_top = (
    "help", "info", "status", "sync", "networksync", "reload", "reloadconfig",
    "check", "search", "verbose", "editor", "applyedits", "tree", "bulkupdate",
    "export", "import", "creategroup", "deletegroup", "listgroups",
    "createtrack", "deletetrack", "listtracks", "user", "group", "track", "log",
)
canonical_sub = (
    "showtracks", "listmembers", "setweight", "setdisplayname",
    "rename", "clone", "clear", "append", "insert", "remove",
    "recent", "userhistory", "grouphistory", "trackhistory", "notify",
    "settemp", "unsettemp", "addtemp", "removetemp", "settrack", "cleartrack",
    "setprefix", "addprefix", "settempprefix", "addtempprefix", "removeprefix", "removetempprefix",
    "setsuffix", "addsuffix", "settempsuffix", "addtempsuffix", "removesuffix", "removetempsuffix",
)

for token in canonical_top:
    q = f'"{token}"'
    if q not in gate_cmd:
        errors.append(f"stonyperms-gate/command/ missing top-level command {q}")
    if q not in java_cmd:
        errors.append(f"stonyperms-java CommandHandler.java missing top-level command {q}")
    if not re.search(rf'(?:sharedSubtree\([^,]+,\s*|literal\()"{re.escape(token)}"', fabric_mod):
        errors.append(f"stonyperms-java StonyPermsFabricMod.java missing Brigadier registration for {q}")
    if not re.search(rf'(?:sharedSubtree\([^,]+,\s*|literal\()"{re.escape(token)}"', neoforge_mod):
        errors.append(f"stonyperms-java StonyPermsNeoForgeMod.java missing Brigadier registration for {q}")
    if q not in pumpkin_cmd:
        errors.append(f"stonyperms-pumpkin/commands/ missing top-level command {q}")

for token in canonical_sub:
    q = f'"{token}"'
    if q not in gate_cmd:
        errors.append(f"stonyperms-gate/command/ missing subcommand {q}")
    if q not in java_cmd:
        errors.append(f"stonyperms-java CommandHandler.java missing subcommand {q}")
    if q not in pumpkin_cmd:
        errors.append(f"stonyperms-pumpkin/commands/ missing subcommand {q}")

# 6g. Validate exact /v1/* HTTP hub route parity (Gate == Java Velocity hub)
gate_routes = set()
for fn in sorted(os.listdir(os.path.join(gate_dir, "api"))):
    if fn.endswith(".go") and not fn.endswith("_test.go"):
        txt = open(os.path.join(gate_dir, "api", fn), encoding="utf-8").read()
        for m in re.finditer(r'mux\.Handle(?:Func)?\("([A-Z]+)\s+(/v1/[^"]+)"', txt):
            gate_routes.add((m.group(1), re.sub(r'\{[^}]+\}', '{}', m.group(2))))

java_srv_src = open(
    os.path.join(java_dir, "core/src/main/java/dev/stonyperms/core/server/StonyPermsHttpServer.java"),
    encoding="utf-8",
).read()

def java_method_body(src, sig):
    idx = src.index(sig)
    start = src.index("{", idx)
    depth = 0
    for pos in range(start, len(src)):
        if src[pos] == "{":
            depth += 1
        elif src[pos] == "}":
            depth -= 1
            if depth == 0:
                return src[start:pos + 1]
    raise RuntimeError(f"unclosed method {sig}")

java_routes = set()
ex_body = java_method_body(java_srv_src, "private void handleExchange(")
if '"events".equals(segs.get(1))' in ex_body and '"GET".equals(method)' in ex_body:
    java_routes.add(("GET", "/v1/events"))

cors_body = java_method_body(java_srv_src, "private boolean handleWebSessionCorsRoutes(")
for kind in re.findall(r'"(editor|verbose|tree)"\.equals\(kind\)', cors_body):
    if '"OPTIONS".equals(method)' in cors_body:
        java_routes.add(("OPTIONS", f"/v1/{kind}/sessions/{{}}"))
    if '"GET".equals(method)' in cors_body:
        java_routes.add(("GET", f"/v1/{kind}/sessions/{{}}"))
if '"editor".equals(kind) && segs.size() == 5 && "save".equals(segs.get(4))' in cors_body:
    if '"OPTIONS".equals(method)' in cors_body:
        java_routes.add(("OPTIONS", "/v1/editor/sessions/{}/save"))
    if '"POST".equals(method)' in cors_body:
        java_routes.add(("POST", "/v1/editor/sessions/{}/save"))

api_body = java_method_body(java_srv_src, "private void dispatchApiRoute(")
api_cases = re.split(r'\bcase\s+"([a-z-]+)"\s*->', api_body)
for idx in range(1, len(api_cases), 2):
    top, block = api_cases[idx], api_cases[idx + 1]
    if top in ("users", "groups", "tracks"):
        continue
    for m in re.finditer(
        r'if\s*\("([A-Z]+)"\.equals\(method\)\s*&&\s*segs\.size\(\)\s*==\s*(\d+)(?:\s*&&\s*"([a-z-]+)"\.equals\(segs\.get\(2\)\))?',
        block,
    ):
        meth, sz, sub = m.group(1), int(m.group(2)), m.group(3)
        if sz == 2:
            java_routes.add((meth, f"/v1/{top}"))
        elif sz == 3:
            java_routes.add((meth, f"/v1/{top}/{sub}" if sub else f"/v1/{top}/{{}}"))

def extract_java_methods(block):
    found = set(re.findall(r'"(GET|POST|PUT|PATCH|DELETE|OPTIONS)"\.equals\(method\)', block))
    found.update(re.findall(r'case\s+"(GET|POST|PUT|PATCH|DELETE|OPTIONS)"\s*->', block))
    return found

def parse_java_resource(body, root):
    parts = re.split(r'if\s*\(segs\.size\(\)\s*==\s*(\d+)', body)
    for idx in range(1, len(parts), 2):
        sz, blk = int(parts[idx]), parts[idx + 1]
        if sz == 2:
            for meth in extract_java_methods(blk):
                java_routes.add((meth, f"/v1/{root}"))
        elif sz == 3:
            for meth in extract_java_methods(blk):
                java_routes.add((meth, f"/v1/{root}/{{}}"))
        elif sz == 4 and "by-name" in blk[:40]:
            for meth in extract_java_methods(blk):
                java_routes.add((meth, f"/v1/{root}/by-name/{{}}"))
        elif sz in (4, 5):
            sub_cases = re.split(r'\bcase\s+"([a-z-]+)"\s*->', blk)
            for j in range(1, len(sub_cases), 2):
                sub_name = sub_cases[j]
                sub_blk = re.split(r'\bdefault\s*->', sub_cases[j + 1])[0]
                suffix = f"/v1/{root}/{{}}/{sub_name}" if sz == 4 else f"/v1/{root}/{{}}/{sub_name}/{{}}"
                for meth in extract_java_methods(sub_blk):
                    java_routes.add((meth, suffix))

parse_java_resource(java_method_body(java_srv_src, "private boolean dispatchUsersRoute("), "users")
parse_java_resource(java_method_body(java_srv_src, "private boolean dispatchGroupsRoute("), "groups")
parse_java_resource(java_method_body(java_srv_src, "private boolean dispatchTracksRoute("), "tracks")

for meth, path in sorted(gate_routes - java_routes):
    errors.append(f"HTTP /v1 route only in Gate (missing from Java Velocity hub): {meth} {path}")
for meth, path in sorted(java_routes - gate_routes):
    errors.append(f"HTTP /v1 route only in Java Velocity hub (missing from Gate): {meth} {path}")

# 6h. Scan tracked text files across all 3 repos for accidental live secrets/tokens
import subprocess
secret_patterns = (
    ("GitHub PAT", re.compile(r"\b(?:gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,})\b")),
    ("AWS Access Key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("Hardcoded PEM Private Key", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----\r?\n[A-Za-z0-9+/=]{24,}")),
    ("Live API/Bot Token", re.compile(r"\b(?:sk_live_[A-Za-z0-9]{16,}|thk_live_[A-Za-z0-9]{16,}|AIza[0-9A-Za-z_-]{35}|xox[baprs]-[0-9A-Za-z-]{10,})\b")),
)
for repo_name, repo_dir in (("stonyperms-gate", gate_dir), ("stonyperms-java", java_dir), ("stonyperms-pumpkin", pumpkin_dir)):
    tracked = subprocess.check_output(["git", "-C", repo_dir, "ls-files"], text=True).splitlines()
    for rel in tracked:
        if rel.endswith((".png", ".jpg", ".jpeg", ".ico", ".jar", ".wasm", ".gz", ".zip")):
            continue
        p = os.path.join(repo_dir, rel)
        if not os.path.isfile(p):
            continue
        txt = open(p, encoding="utf-8", errors="ignore").read()
        for label, pat in secret_patterns:
            if pat.search(txt):
                errors.append(f"{repo_name}/{rel}: matched forbidden secret pattern ({label})")

if errors:
    for err in errors:
        print(f"  ERROR: {err}", file=sys.stderr)
    sys.exit(1)
PY
printf '  launch, SEO, wiki links, READMEs, Pages lockstep, CLI/HTTP parity & secrets: OK\n'

if [[ "$CHECK_GITHUB" == true ]]; then
    printf '=== 7. Live GitHub repo metadata parity ===\n'
    "$GATE_DIR/scripts/sync-repo-metadata.sh" --check
fi

if [[ "$WITH_TESTS" == true ]]; then
    printf '=== 8. Running test suites across all 3 repositories ===\n'
    (cd "$GATE_DIR" && go test -race -count=1 ./...)
    (cd "$JAVA_DIR" && ./gradlew check --no-daemon)
    (cd "$PUMPKIN_DIR" && cargo test --workspace --locked)
fi

printf 'check-family-parity: ALL PARITY CHECKS PASSED\n'
