#!/usr/bin/env bash
#
# check-release-parity.sh - all three StonyPerms repositories carry one tag, or a release
# stops here.
#
# stonyperms-gate, stonyperms-pumpkin and stonyperms-java are released as a family: v0.4.0
# names a release in all three. Nothing stores that number any more - each build derives it
# from its own tag - so the moment agreement can be checked is release time, and this is what
# checks it. The three tags are pushed together and then verified here.
#
# Usage (from anywhere; the repository root is resolved from this file):
#   scripts/check-release-parity.sh --local v0.4.0   the sibling checkouts instead
#   scripts/check-release-parity.sh v0.4.0           the GitHub API, for a pushed release
#
# Remote mode asks https://api.github.com/repos/andreisugu/<repository>/git/ref/tags/<tag>.
# A 404 is a repository that does not carry the tag; any other status is reported as itself,
# because a rate limit or a bad token is not a missing tag. GITHUB_TOKEN or GH_TOKEN is used
# when either is set, which lifts the unauthenticated rate limit. When the API cannot be
# reached at all - no network, no DNS, a timeout - the check is skipped and the exit status is
# 0: a release must not fail because a laptop was offline, and the same check runs on a
# connected host before the release is announced.
#
# --local never touches the network: it reads refs/tags/<tag> in ../stonyperms-gate,
# ../stonyperms-pumpkin and ../stonyperms-java, so a release can be assembled on a
# workstation before anything is pushed.
#
# This is not a CI gate. All three tags are pushed in sequence, so a release workflow that
# demanded the other two tags would fail for whichever repository was pushed first. It runs
# after the pushes, which is when the answer is meaningful.
#
# Exit status: 0 all three carry the tag, or the check was skipped offline; 1 at least one
# does not carry it, or the API answered something other than 200/404; 2 bad usage.

set -euo pipefail

ORGANISATION=andreisugu
REPOSITORIES=(stonyperms-gate stonyperms-pumpkin stonyperms-java)
REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TAG_PATTERN='^v[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$'
MODE=remote
TAG=

usage() {
    cat <<'USAGE'
usage: scripts/check-release-parity.sh [--local] <tag>

Checks that stonyperms-gate, stonyperms-pumpkin and stonyperms-java all carry <tag>, and
names every repository that does not.

  (no flag)    ask the GitHub API, which is what a pushed release is checked against
  --local      read the sibling checkouts next to this one, before anything is pushed
  -h, --help   show this message

An unreachable GitHub API is skipped rather than failed, so an offline workstation still
exits 0.

Exit status: 0 all three carry the tag, or the check was skipped offline; 1 at least one
does not carry it, or the API answered something other than 200 or 404; 2 bad usage.
USAGE
}

fail() {
    printf 'check-release-parity: %s\n' "$*" >&2
    exit 1
}

usage_error() {
    printf 'check-release-parity: %s\n' "$*" >&2
    printf 'try scripts/check-release-parity.sh --help\n' >&2
    exit 2
}

for argument in "$@"; do
    case "$argument" in
        -h | --help)
            usage
            exit 0
            ;;
        --local) MODE=local ;;
        -*)
            usage_error "unknown option '$argument'"
            ;;
        *)
            [[ -z "$TAG" ]] || usage_error "expected one tag, got '$TAG' and '$argument'"
            TAG=$argument
            ;;
    esac
done

[[ -n "$TAG" ]] || usage_error 'expected the tag to check, for example v0.4.0'
if [[ ! "$TAG" =~ $TAG_PATTERN ]]; then
    usage_error "tag '$TAG' is not vMAJOR.MINOR.PATCH"
fi

tag_url() {
    printf 'https://api.github.com/repos/%s/%s/git/ref/tags/%s\n' "$ORGANISATION" "$1" "$TAG"
}

# One curl invocation, so the status and the transport answer cannot come from two different
# requests. Returns the HTTP status on stdout; a transport failure is handled by the caller,
# which reads the exit status.
fetch_tag_status() {
    local repository=$1 output=$2
    local args=(--silent --show-error --location --max-time 20
        --retry 2 --retry-delay 2 --retry-connrefused
        --header 'Accept: application/vnd.github+json'
        --output "$output" --write-out '%{http_code}')
    local token=${GITHUB_TOKEN:-${GH_TOKEN:-}}
    if [[ -n "$token" ]]; then
        args+=(--header "Authorization: Bearer $token")
    fi
    curl "${args[@]}" "$(tag_url "$repository")"
}

SIBLINGS=$(dirname "$REPO_ROOT")

if [[ "$MODE" == local ]]; then
    printf 'check-release-parity: sibling checkouts in %s\n' "$SIBLINGS"
else
    command -v curl >/dev/null 2>&1 ||
        fail 'curl is required to ask the GitHub API; use --local to check the checkouts instead'
    TEMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/stonyperms-parity.XXXXXXXX")
    trap 'rm -rf "$TEMP_DIR"' EXIT
    printf 'check-release-parity: https://api.github.com/repos/%s/<repository>/git/ref/tags/%s\n' \
        "$ORGANISATION" "$TAG"
fi

names=()
values=()
missing=()

for repository in "${REPOSITORIES[@]}"; do
    names+=("$repository")
    if [[ "$MODE" == local ]]; then
        checkout="$SIBLINGS/$repository"
        if [[ ! -d "$checkout" ]]; then
            values+=('<no checkout>')
            missing+=("$repository has no checkout at $checkout")
            continue
        fi
        if git -C "$checkout" rev-parse --verify --quiet "refs/tags/$TAG" >/dev/null; then
            values+=("$TAG")
        else
            values+=('<missing>')
            missing+=("$repository ($checkout) does not carry $TAG")
        fi
        continue
    fi

    status=0
    http_code=$(fetch_tag_status "$repository" "$TEMP_DIR/$repository") || status=$?
    case $status in
        0) ;;
        5 | 6 | 7 | 28)
            printf 'check-release-parity: cannot reach api.github.com (curl exit %d); skipping the check\n' \
                "$status" >&2
            exit 0
            ;;
        *)
            fail "curl failed on $(tag_url "$repository") (exit $status)"
            ;;
    esac
    case "$http_code" in
        200) values+=("$TAG") ;;
        404)
            values+=('<missing>')
            missing+=("$repository does not carry $TAG")
            ;;
        *)
            fail "GET $(tag_url "$repository") returned HTTP $http_code"
            ;;
    esac
done

for index in "${!names[@]}"; do
    printf '  %-19s %s\n' "${names[index]}" "${values[index]}"
done

if [[ ${#missing[@]} -gt 0 ]]; then
    printf 'check-release-parity: %d of %d repositories do not carry %s\n' \
        "${#missing[@]}" "${#names[@]}" "$TAG" >&2
    for entry in "${missing[@]}"; do
        printf '  %s\n' "$entry" >&2
    done
    fail "tag $TAG in every repository before announcing it, or delete the ones that have it"
fi

printf 'check-release-parity: all three repositories carry %s\n' "$TAG"
