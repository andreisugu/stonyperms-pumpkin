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
#   6. Optionally (--with-tests): runs Go, Java, and Rust test suites together.
#
# Usage:
#   scripts/check-family-parity.sh [--with-tests]
#
# Exit status: 0 all checks pass; 1 parity drift or test failure; 2 bad usage.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SIBLINGS=$(dirname "$REPO_ROOT")

GATE_DIR="$SIBLINGS/stonyperms-gate"
JAVA_DIR="$SIBLINGS/stonyperms-java"
PUMPKIN_DIR="$SIBLINGS/stonyperms-pumpkin"

WITH_TESTS=false

usage() {
    cat <<'USAGE'
usage: scripts/check-family-parity.sh [--with-tests]

Verifies spec/, StonyPermsWeb, static asset route, and governance parity across
../stonyperms-gate, ../stonyperms-java, and ../stonyperms-pumpkin.

  --with-tests  also run go test, ./gradlew check, and cargo test across all three repos
  -h, --help    show this message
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

if [[ "$WITH_TESTS" == true ]]; then
    printf '=== 6. Running test suites across all 3 repositories ===\n'
    (cd "$GATE_DIR" && go test -race -count=1 ./...)
    (cd "$JAVA_DIR" && ./gradlew check --no-daemon)
    (cd "$PUMPKIN_DIR" && cargo test --workspace --locked)
fi

printf 'check-family-parity: ALL PARITY CHECKS PASSED\n'
