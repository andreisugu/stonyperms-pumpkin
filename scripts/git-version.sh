#!/usr/bin/env bash
#
# git-version.sh - the version this checkout is, derived from git.
#
# The tag is the source of truth for the StonyPerms version. stonyperms-gate,
# stonyperms-pumpkin and stonyperms-java are released as a family: one release names one
# version in all three, and nothing stores that number, so every build asks git instead.
#
#   exactly on v0.4.0                        0.4.0
#   three commits after v0.4.0               0.4.0-dev.3+gabc1234
#   no reachable v tag at all                0.0.0-dev+gabc1234
#   any of those with uncommitted changes    ...-dirty
#
# Usage (from anywhere; the repository root is resolved from this file):
#   scripts/git-version.sh                print the version
#   scripts/git-version.sh --tag v0.4.0   assert it is the tag's version, then print it
#
# The result is checked against the version grammar before it is printed, so a caller can
# trust stdout without re-checking it: a value that is not MAJOR.MINOR.PATCH[...] is a bug
# here, not a version to publish. --tag is what a tag build runs, and it is the enforcement
# that replaced comparing VERSION files across the three repositories: a tag that names one
# number while its build reports another fails here, in the build, before it can ship.
#
# A shallow clone cannot answer, because git describe needs the history behind HEAD. That is
# an error rather than a 0.0.0 that looks like an untagged build, so a missing fetch-depth: 0
# in a workflow is reported instead of published. See docs/versioning.md.
#
# Exit status: 0 the version was printed; 1 git cannot answer (no git, no checkout, shallow
# history) or the version is not the tag's; 2 bad usage.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# Keep in step with the patterns in scripts/check-release-parity.sh, .github/workflows/*.yml
# and the three build-side derivations (version.go, build.rs, build.gradle.kts).
# Semver, with the build-metadata field the -dev form needs: 0.4.0, 0.4.0-dirty,
# 0.4.0-dev.3+gabc1234. `+` is written in a bracket expression because it is a quantifier in
# the ERE this uses.
VERSION_PATTERN='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?([+][0-9A-Za-z.-]+)?$'
TAG_MATCH='v[0-9]*'
MODE=print
TAG=

usage() {
    cat <<'USAGE'
usage: scripts/git-version.sh [--tag <tag>]

Prints the version this checkout is, derived from git:

  exactly on a tag     0.4.0
  N commits after it   0.4.0-dev.N+g<short-sha>
  no reachable tag     0.0.0-dev+g<short-sha>

A tree with uncommitted changes to tracked files ends in -dirty.

  (no argument)     print the version, validated against the version grammar
  --tag <tag>       additionally require the version to be <tag>'s, for a tag build
  -h, --help        show this message

Exit status: 0 printed; 1 git cannot answer (no git, no checkout, shallow) or the
version is not the tag's; 2 bad usage.
USAGE
}

fail() {
    printf 'git-version: %s\n' "$*" >&2
    exit 1
}

usage_error() {
    printf 'git-version: %s\n' "$*" >&2
    printf 'try scripts/git-version.sh --help\n' >&2
    exit 2
}

case "${1:-}" in
    -h | --help)
        usage
        exit 0
        ;;
    "") ;;
    --tag)
        [[ $# -eq 2 ]] || usage_error '--tag needs exactly one tag, for example --tag v0.4.0'
        MODE=tag
        TAG=$2
        ;;
    *)
        usage_error "unknown argument '$1'"
        ;;
esac
if [[ $# -gt 2 ]]; then
    usage_error "expected at most two arguments, got $#"
fi

command -v git >/dev/null 2>&1 || fail "git is not installed, and the version is derived from git"
git -C "$REPO_ROOT" rev-parse --git-dir >/dev/null 2>&1 ||
    fail "$REPO_ROOT is not a git checkout, so there is no tag to derive a version from"

if [[ "$(git -C "$REPO_ROOT" rev-parse --is-shallow-repository 2>/dev/null || true)" == true ]]; then
    fail "$REPO_ROOT is a shallow clone, which cannot see the tags behind HEAD; fetch the full history (fetch-depth: 0)"
fi

short_sha=$(git -C "$REPO_ROOT" rev-parse --short=7 HEAD) || fail "cannot read HEAD"
dirty=
if [[ -n "$(git -C "$REPO_ROOT" status --porcelain --untracked-files=no)" ]]; then
    dirty=-dirty
fi

# --exact-match answers only when HEAD is the tag itself, which is the "exactly on a tag" case.
tag_at_head=$(git -C "$REPO_ROOT" describe --tags --abbrev=0 --match "$TAG_MATCH" --exact-match 2>/dev/null || true)
if [[ -n "$tag_at_head" ]]; then
    version="${tag_at_head#v}$dirty"
else
    tag=$(git -C "$REPO_ROOT" describe --tags --abbrev=0 --match "$TAG_MATCH" 2>/dev/null || true)
    if [[ -n "$tag" ]]; then
        commits=$(git -C "$REPO_ROOT" rev-list --count "$tag..HEAD")
        version="${tag#v}-dev.$commits+g$short_sha$dirty"
    else
        version="0.0.0-dev+g$short_sha$dirty"
    fi
fi

if [[ ! "$version" =~ $VERSION_PATTERN ]]; then
    fail "derived '$version', which is not a version; the latest v tag is not MAJOR.MINOR.PATCH"
fi

if [[ "$MODE" == tag ]]; then
    expected=${TAG#v}
    if [[ "$version" != "$expected" ]]; then
        fail "tag $TAG builds as $version, not $expected; a tag has to name the version its build reports"
    fi
fi

printf '%s\n' "$version"
