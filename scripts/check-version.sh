#!/usr/bin/env bash
#
# check-version.sh - the three StonyPerms repositories ship one version number.
#
# gate-stonyperms, stonyperms-pumpkin and stonyperms-java are released as a family: one
# release names the same version in all three. Each repository keeps that number in a
# VERSION file at its root, so this script reads its own and compares it with the other
# two, then prints all three and names every one that disagrees.
#
# Usage (from anywhere; the repository root is resolved from this file):
#   scripts/check-version.sh           compare against the other two repositories on GitHub
#   scripts/check-version.sh --local   compare against the sibling checkouts instead
#
# Remote mode, the default and what CI runs, reads
# https://raw.githubusercontent.com/andreisugu/<repository>/main/VERSION. All three
# repositories are public, so it needs no token - but it also cannot pass until a bump
# has been merged and pushed to main in all three. Local mode reads ../gate-stonyperms,
# ../stonyperms-pumpkin and ../stonyperms-java, which is what makes a bump verifiable
# before it leaves a workstation.
#
# The product version is not the data contract: the shared spec schema (spec/SPEC.md,
# schemaVersion = 1) and Gate's config schema (CurrentConfigVersion = 4) are separate
# numbers and are never compared here.
#
# Exit status: 0 the three versions agree; 1 they disagree, or a VERSION is unreadable;
# 2 bad usage.

set -euo pipefail

ORGANISATION=andreisugu
REPOSITORIES=(gate-stonyperms stonyperms-pumpkin stonyperms-java)
REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
MODE=remote

usage() {
    cat <<'USAGE'
usage: scripts/check-version.sh [--local]

Checks that gate-stonyperms, stonyperms-pumpkin and stonyperms-java carry one VERSION.

  (no argument)  compare against the other two repositories on GitHub
  --local        compare against the sibling checkouts next to this one
  -h, --help     show this message

Exit status: 0 the three agree; 1 they disagree, or a VERSION is unreadable; 2 bad usage.
USAGE
}

fail() {
    printf 'check-version: %s\n' "$*" >&2
    exit 1
}

# Bad usage is not a version disagreement, so it exits 2 rather than 1.
usage_error() {
    printf 'check-version: %s\n' "$*" >&2
    printf 'try scripts/check-version.sh --help\n' >&2
    exit 2
}

case "${1:-}" in
    -h | --help)
        usage
        exit 0
        ;;
    "") ;;
    --local) MODE=local ;;
    *) usage_error "unknown argument '$1'" ;;
esac
if [[ $# -gt 1 ]]; then
    usage_error "expected at most one argument, got $#"
fi

# The repository this checkout is: origin's name when there is a remote, otherwise the
# directory name. Reading origin matters because the name decides who the other two
# repositories are, and a worktree or a renamed clone keeps the remote but not the name.
identify_repository() {
    local url name repository
    if url=$(git -C "$REPO_ROOT" config --get remote.origin.url 2>/dev/null) && [[ -n "$url" ]]; then
        name=${url%/}
        name=${name##*/}
        name=${name%.git}
        for repository in "${REPOSITORIES[@]}"; do
            if [[ "$name" == "$repository" ]]; then
                printf '%s\n' "$name"
                return 0
            fi
        done
    fi
    name=$(basename "$REPO_ROOT")
    for repository in "${REPOSITORIES[@]}"; do
        if [[ "$name" == "$repository" ]]; then
            printf '%s\n' "$name"
            return 0
        fi
    done
    fail "cannot tell which repository $REPO_ROOT is; expected one of: ${REPOSITORIES[*]}"
}

# Prints the version a VERSION file holds. The file is the whole contract, so whitespace
# anywhere and anything that is not MAJOR.MINOR.PATCH is an error instead of something to
# trim past: a note left in the file must not read as a version.
read_version_file() {
    local path=$1 version
    [[ -f "$path" ]] || fail "no VERSION file at $path"
    version=$(tr -d '[:space:]' <"$path")
    [[ -n "$version" ]] || fail "$path is empty"
    if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]]; then
        fail "$path holds '$version', which is not MAJOR.MINOR.PATCH"
    fi
    printf '%s\n' "$version"
}

# Where a repository's published VERSION lives. Defined once because a message that names a
# URL must name the URL that was actually read.
remote_url() {
    printf 'https://raw.githubusercontent.com/%s/%s/main/VERSION\n' "$ORGANISATION" "$1"
}

# Prints the version from main, or returns 1 when main carries no VERSION yet - a repository
# that has not published its bump is a distinct answer from one that published a different
# number, and the two need different fixes, so the caller reports them differently. A
# network error or an HTTP status that means something else aborts: those are not version
# questions. The value comes back on stdout because this runs in a subshell; nothing is
# passed back through a variable.
fetch_remote_version() {
    local repository=$1 output status=0 http_code url
    url=$(remote_url "$repository")
    output="$TEMP_DIR/$repository"
    http_code=$(curl --silent --show-error --location \
        --max-time 30 --retry 2 --retry-delay 2 --retry-connrefused \
        --output "$output" --write-out '%{http_code}' "$url") || status=$?
    [[ $status -eq 0 ]] || fail "curl failed on $url (exit $status)"
    case "$http_code" in
        200)
            read_version_file "$output"
            return 0
            ;;
        404)
            return 1
            ;;
        *)
            fail "GET $url returned HTTP $http_code"
            ;;
    esac
}

if [[ "$MODE" == local ]]; then
    SIBLINGS=$(dirname "$REPO_ROOT")
    printf 'check-version: sibling checkouts in %s\n' "$SIBLINGS"
else
    command -v curl >/dev/null 2>&1 ||
        fail "curl is required to compare against GitHub; use --local to compare checkouts"
    TEMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/stonyperms-version.XXXXXXXX")
    trap 'rm -rf "$TEMP_DIR"' EXIT
    printf 'check-version: https://raw.githubusercontent.com/%s/<repository>/main/VERSION\n' "$ORGANISATION"
fi

SELF=$(identify_repository)
names=()
values=()
unpublished=()
own_version=

for repository in "${REPOSITORIES[@]}"; do
    names+=("$repository")
    if [[ "$repository" == "$SELF" ]]; then
        own_version=$(read_version_file "$REPO_ROOT/VERSION")
        values+=("$own_version")
        continue
    fi
    if [[ "$MODE" == local ]]; then
        [[ -d "$SIBLINGS/$repository" ]] ||
            fail "no checkout at $SIBLINGS/$repository; --local needs the three repositories side by side"
        values+=("$(read_version_file "$SIBLINGS/$repository/VERSION")")
        continue
    fi
    if value=$(fetch_remote_version "$repository"); then
        values+=("$value")
    else
        values+=("")
        unpublished+=("$repository")
    fi
done

# Rows in canonical order, with an absent remote version shown as absent rather than left
# blank, so the table itself says which of the three is not there.
for index in "${!names[@]}"; do
    if [[ "${names[index]}" == "$SELF" ]]; then
        note=" (this repository)"
    else
        note=
    fi
    if [[ -z "${values[index]}" ]]; then
        printf '  %-19s %s%s\n' "${names[index]}" "<not published>" "$note"
    else
        printf '  %-19s %s%s\n' "${names[index]}" "${values[index]}" "$note"
    fi
done

if [[ ${#unpublished[@]} -gt 0 ]]; then
    for repository in "${unpublished[@]}"; do
        printf 'check-version: %s has no VERSION on main yet (HTTP 404 at %s)\n' \
            "$repository" "$(remote_url "$repository")" >&2
    done
    fail "not published yet: merge and push the bump in every repository, then re-run"
fi

mismatched=()
for index in "${!names[@]}"; do
    if [[ "${values[index]}" != "$own_version" ]]; then
        mismatched+=("${names[index]} is ${values[index]}")
    fi
done

if [[ ${#mismatched[@]} -gt 0 ]]; then
    printf 'check-version: %d of %d repositories do not match %s (%s)\n' \
        "${#mismatched[@]}" "${#names[@]}" "$own_version" "$SELF" >&2
    for mismatch in "${mismatched[@]}"; do
        printf '  %s\n' "$mismatch" >&2
    done
    fail "edit VERSION in all three repositories in one change set, then re-run"
fi

printf 'check-version: the three repositories agree on %s\n' "$own_version"
