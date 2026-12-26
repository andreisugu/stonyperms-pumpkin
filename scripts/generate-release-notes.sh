#!/usr/bin/env bash
#
# generate-release-notes.sh - render structured patch notes between two tags.
#
# Shared across stonyperms-gate, stonyperms-java, and stonyperms-pumpkin.
# Combines:
#   1. Optional curated highlights from docs/releases/<tag>.md (when present).
#   2. Automatically categorized commit notes from <previous_tag>..<target_ref>.
#
# Usage:
#   scripts/generate-release-notes.sh <tag> [previous_tag] [repo_slug] [target_ref]
#
# Example:
#   scripts/generate-release-notes.sh v0.5.2 v0.5.1 andreisugu/stonyperms-gate HEAD

set -euo pipefail

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" || $# -lt 1 ]]; then
    cat <<'USAGE'
usage: scripts/generate-release-notes.sh <tag> [previous_tag] [repo_slug] [target_ref]

Generates structured Markdown patch notes for <tag> from docs/releases/<tag>.md
(if present) and categorized git commits since [previous_tag].
USAGE
    [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]] && exit 0 || exit 2
fi

TAG=$1
PREVIOUS_TAG=${2:-}
REPO_SLUG=${3:-${GITHUB_REPOSITORY:-}}
TARGET_REF=${4:-HEAD}
SERVER_URL=${GITHUB_SERVER_URL:-https://github.com}

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$REPO_ROOT"

if [[ -z "$PREVIOUS_TAG" ]]; then
    PREVIOUS_TAG=$(git describe --tags --abbrev=0 --match 'v[0-9]*' "${TARGET_REF}^" 2>/dev/null || true)
    if [[ -z "$PREVIOUS_TAG" ]]; then
        PREVIOUS_TAG=$(git tag --list 'v[0-9]*' --sort=-v:refname |
            awk -v current="$TAG" '$0 != current { print; exit }' || true)
    fi
fi

CURATED_FILE="docs/releases/${TAG}.md"
HAS_CURATED=false
if [[ -f "$CURATED_FILE" && -s "$CURATED_FILE" ]]; then
    HAS_CURATED=true
    cat "$CURATED_FILE"
    printf '\n'
fi

if [[ -n "$PREVIOUS_TAG" ]] && git rev-parse --verify --quiet "${PREVIOUS_TAG}^{commit}" >/dev/null; then
    RANGE="${PREVIOUS_TAG}..${TARGET_REF}"
else
    RANGE="${TARGET_REF}"
fi

feat_lines=()
fix_lines=()
config_lines=()
docs_lines=()
maint_lines=()
total_commits=0

format_subject() {
    local raw=$1
    # Strip conventional commit prefix like "feat(web): " or "fix: "
    local cleaned
    cleaned=$(printf '%s' "$raw" | sed -E 's/^(feat|fix|docs|chore|ci|refactor|perf|test|build|style)(\([^)]*\))?!?:[[:space:]]+//I')
    if [[ -n "$cleaned" ]]; then
        local first=${cleaned:0:1}
        local rest=${cleaned:1}
        printf '%s%s' "$(printf '%s' "$first" | tr '[:lower:]' '[:upper:]')" "$rest"
    else
        printf '%s' "$raw"
    fi
}

while IFS=$'\t' read -r full_sha short_sha subject || [[ -n "${full_sha:-}" ]]; do
    [[ -n "${full_sha:-}" ]] || continue
    total_commits=$((total_commits + 1))

    pretty=$(format_subject "$subject")
    if [[ -n "$REPO_SLUG" ]]; then
        bullet="- ${pretty} ([\`${short_sha}\`](${SERVER_URL}/${REPO_SLUG}/commit/${full_sha}))"
    else
        bullet="- ${pretty} (\`${short_sha}\`)"
    fi

    lower=$(printf '%s' "$subject" | tr '[:upper:]' '[:lower:]')
    case "$lower" in
        feat* | add\ * | support\ * | implement\ * | enforce\ *)
            feat_lines+=("$bullet")
            ;;
        fix* | harden* | preserve* | prevent* | resolve*)
            fix_lines+=("$bullet")
            ;;
        *config* | unify* | align* | default* | auto-activate* | bump* | upgrade* | update\ *)
            config_lines+=("$bullet")
            ;;
        docs* | web* | *wiki* | *storefront* | *favicon*)
            docs_lines+=("$bullet")
            ;;
        *)
            maint_lines+=("$bullet")
            ;;
    esac
done < <(git log --no-merges --pretty=tformat:'%H%x09%h%x09%s' "$RANGE" 2>/dev/null || true)

emit_section() {
    local heading=$1
    shift
    if [[ $# -gt 0 ]]; then
        printf '%s\n\n' "$heading"
        local line
        for line in "$@"; do
            printf '%s\n' "$line"
        done
        printf '\n'
    fi
}

if [[ "$total_commits" -gt 0 ]]; then
    if [[ "$HAS_CURATED" == true ]]; then
        since_label=""
        if [[ -n "$PREVIOUS_TAG" ]]; then
            since_label=" since ${PREVIOUS_TAG}"
        fi
        printf '<details>\n<summary>Commit-by-commit changelog (%d commits%s)</summary>\n\n' "$total_commits" "$since_label"
        emit_section "#### New Features" "${feat_lines[@]}"
        emit_section "#### Fixes & Hardening" "${fix_lines[@]}"
        emit_section "#### Configuration & Platform Updates" "${config_lines[@]}"
        emit_section "#### Documentation & Web UI" "${docs_lines[@]}"
        emit_section "#### Maintenance" "${maint_lines[@]}"
        printf '</details>\n\n'
    else
        if [[ -n "$PREVIOUS_TAG" ]]; then
            printf "## What's Changed since \`%s\`\n\n" "$PREVIOUS_TAG"
        else
            printf "## What's Changed\n\n"
        fi
        emit_section "### New Features" "${feat_lines[@]}"
        emit_section "### Fixes & Hardening" "${fix_lines[@]}"
        emit_section "### Configuration & Platform Updates" "${config_lines[@]}"
        emit_section "### Documentation & Web UI" "${docs_lines[@]}"
        emit_section "### Maintenance" "${maint_lines[@]}"
    fi
fi
