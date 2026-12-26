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
    "$JAVA_DIR/docs/assets/storefront-banner-velocity.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-paper.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-fabric.png" \
    "$JAVA_DIR/docs/assets/storefront-banner-neoforge.png" \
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
printf '  AGENTS.md, docs/updater-playbook.md & parity scripts: OK\n'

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

# 6b. Validate SEO, OpenGraph, theme, Dark Reader, and no hardcoded version in web/index.html
index_html = open(os.path.join(gate_dir, "web", "index.html"), encoding="utf-8").read()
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

# 6d. Validate README links & dual-hub mentions across all 3 repos
for name, d in (("stonyperms-gate", gate_dir), ("stonyperms-java", java_dir), ("stonyperms-pumpkin", pumpkin_dir)):
    readme = open(os.path.join(d, "README.md"), encoding="utf-8").read()
    for needle, label in (
        ('href="LICENSE"', "linked LICENSE badge"),
        ("https://stonyperms.192015145.xyz/", "StonyPermsWeb live URL"),
        ("https://discord.gg/hMpK3QpXKn", "Discord invite"),
        ("Gate", "Gate hub mention"),
        ("Velocity", "Velocity hub mention"),
    ):
        if needle not in readme:
            errors.append(f"{name}/README.md missing {label}")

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

if errors:
    for err in errors:
        print(f"  ERROR: {err}", file=sys.stderr)
    sys.exit(1)
PY
printf '  launch, SEO, wiki links, READMEs, Pages lockstep & CLI parity: OK\n'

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
