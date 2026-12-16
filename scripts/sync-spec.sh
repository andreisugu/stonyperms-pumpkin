#!/usr/bin/env bash
#
# sync-spec.sh - mirror the canonical StonyPerms spec into this repository.
#
# The conformance fixtures in spec/ are shared verbatim with gate-stonyperms
# (Go reference implementation) and stonyperms-bridge (Java standalone). This
# script copies the canonical directory, rebuilds spec/SHA256SUMS, and verifies
# the result. CI re-verifies the checksums on every push.
#
# Usage (from anywhere; paths are resolved from the repository root):
#   ./scripts/sync-spec.sh
#   STONYPERMS_SPEC_SOURCE=/path/to/gate-stonyperms/spec ./scripts/sync-spec.sh
#
# Environment:
#   STONYPERMS_SPEC_SOURCE  Source spec directory. Defaults to
#                           /home/restlessstone/Projects/gate-stonyperms/spec.
#
# The upstream SHA256SUMS is never copied: it is regenerated locally so the
# entries stay relative to spec/ and independent of the source checkout path.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SOURCE_DIR=${STONYPERMS_SPEC_SOURCE:-/home/restlessstone/Projects/gate-stonyperms/spec}
TARGET_DIR="$REPO_ROOT/spec"
CHECKSUMS="SHA256SUMS"

info() { printf '%s\n' "$*"; }
fail() { printf 'sync-spec: %s\n' "$*" >&2; exit 1; }

usage() {
    sed -n '2,24p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

case "${1:-}" in
    -h | --help)
        usage
        exit 0
        ;;
    "") ;;
    *) fail "unknown argument '$1' (try --help)" ;;
esac

command -v sha256sum >/dev/null 2>&1 || fail "sha256sum not found; coreutils is required"
[ -d "$SOURCE_DIR" ] || fail "source spec directory not found: $SOURCE_DIR (set STONYPERMS_SPEC_SOURCE)"
[ -f "$SOURCE_DIR/SPEC.md" ] || fail "source directory has no SPEC.md: $SOURCE_DIR"
[ -d "$TARGET_DIR" ] || fail "target directory missing: $TARGET_DIR (expected a repository checkout)"

info "sync-spec: $SOURCE_DIR"
info "        -> $TARGET_DIR"

# Mirror the tree. The upstream checksum file is excluded because it is
# regenerated below; a stale copy would otherwise be mirrored over ours.
if command -v rsync >/dev/null 2>&1; then
    rsync --archive --delete --exclude "$CHECKSUMS" "$SOURCE_DIR"/ "$TARGET_DIR"/
else
    find "$TARGET_DIR" -mindepth 1 -maxdepth 1 ! -name "$CHECKSUMS" -exec rm -rf {} +
    (
        cd "$SOURCE_DIR"
        find . -mindepth 1 -maxdepth 1 ! -name "$CHECKSUMS" -exec cp --archive {} "$TARGET_DIR"/ \;
    )
fi

# Regenerate the checksum manifest. Entry format matches the other StonyPerms
# repositories: "<sha256>  ./<path>", sorted by path. It is built in a scratch file
# outside the directory it describes and moved into place once it is complete, so the
# pipeline never reads and writes one file, and a failed hash cannot leave a truncated
# manifest behind for the verification below to trip over.
MANIFEST=$(mktemp "${TMPDIR:-/tmp}/stonyperms-spec.XXXXXXXX")
trap 'rm -f "$MANIFEST"' EXIT
(
    cd "$TARGET_DIR"
    find . -type f ! -name "$CHECKSUMS" -print0 \
        | LC_ALL=C sort -z \
        | xargs -0 --no-run-if-empty sha256sum >"$MANIFEST"
)
mv "$MANIFEST" "$TARGET_DIR/$CHECKSUMS"

# Fail loudly if the manifest does not verify.
(
    cd "$TARGET_DIR"
    sha256sum --check --quiet "$CHECKSUMS"
)

file_count=$(find "$TARGET_DIR" -type f ! -name "$CHECKSUMS" | wc -l | tr -d ' ')
entries=$(wc -l < "$TARGET_DIR/$CHECKSUMS" | tr -d ' ')

info ""
info "Files synced:      $file_count"
info "Checksum entries:  $entries"
info "Manifest:          $TARGET_DIR/$CHECKSUMS"
info "Verification:      sha256sum --check passed"

if [ -f "$SOURCE_DIR/$CHECKSUMS" ]; then
    if diff -q "$SOURCE_DIR/$CHECKSUMS" "$TARGET_DIR/$CHECKSUMS" >/dev/null 2>&1; then
        info "Upstream manifest: identical"
    else
        info "Upstream manifest: DIFFERS (canonical spec changed; commit the regenerated manifest)"
    fi
fi

if git -C "$REPO_ROOT" rev-parse --git-dir >/dev/null 2>&1; then
    changes=$(git -C "$REPO_ROOT" status --porcelain -- spec | wc -l | tr -d ' ')
    if [ "$changes" -eq 0 ]; then
        info "Working tree:      spec/ is unchanged"
    else
        info "Working tree:      $changes path(s) changed under spec/"
        git -C "$REPO_ROOT" status --short -- spec
    fi
fi
