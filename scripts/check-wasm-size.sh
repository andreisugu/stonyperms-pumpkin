#!/usr/bin/env bash
#
# check-wasm-size.sh - deterministic Tier 0 guard for the Pumpkin Market WASM ceiling.
#
# Pumpkin Market rejects uploads above 5 MiB (5,242,880 bytes). The v0.5.14 standard
# component was 5,401,299 bytes and failed with HTTP 413; v0.5.13 at 5,081,947 bytes was
# accepted. This guard fails the build when the standard wasm32-wasip3 release artifact
# exceeds the ceiling, before any release step can publish it.
#
# Usage (from anywhere; the repository root is resolved from this file):
#   scripts/check-wasm-size.sh [--max-bytes N] [--path PATH | path/to/component.wasm]
#
# With no argument, checks target/wasm32-wasip3/release/stonyperms_pumpkin.wasm.
# Environment overrides: WASM_PATH (artifact path), WASM_MAX_BYTES (byte ceiling).
# Command-line options take precedence over environment variables.
#
# Exit status: 0 at or below the ceiling; 1 missing, empty, or oversized artifact; 2 bad usage.

set -euo pipefail
export LC_ALL=C

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DEFAULT_MAX_BYTES=5242880
DEFAULT_WASM="$REPO_ROOT/target/wasm32-wasip3/release/stonyperms_pumpkin.wasm"
MAX_BYTES="${WASM_MAX_BYTES:-$DEFAULT_MAX_BYTES}"
WASM_PATH="${WASM_PATH:-$DEFAULT_WASM}"
PATH_SET=false

usage() {
    cat <<'USAGE'
usage: scripts/check-wasm-size.sh [--max-bytes N] [--path PATH | path/to/component.wasm]

Fails if the StonyPerms Pumpkin WASM component exceeds the 5 MiB (5,242,880 byte)
Pumpkin Market upload ceiling.

  (no argument)          check target/wasm32-wasip3/release/stonyperms_pumpkin.wasm
  path/to/file.wasm      check that component instead
  --max-bytes N          override the byte ceiling (default: 5242880)
  --path PATH            override the artifact path
  -h, --help             show this message

Environment overrides: WASM_PATH, WASM_MAX_BYTES (command-line options win).

Exit status: 0 within ceiling; 1 missing, empty, or oversized; 2 bad usage.
USAGE
}

fail() {
    printf 'check-wasm-size: %s\n' "$*" >&2
    exit 1
}

usage_error() {
    printf 'check-wasm-size: %s\n' "$*" >&2
    printf 'try scripts/check-wasm-size.sh --help\n' >&2
    exit 2
}

set_path() {
    [[ "$PATH_SET" != true ]] || usage_error "artifact path specified more than once"
    WASM_PATH="$1"
    PATH_SET=true
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --max-bytes)
            [[ $# -ge 2 ]] || usage_error "--max-bytes requires a byte count"
            MAX_BYTES="$2"
            shift 2
            ;;
        --max-bytes=*)
            MAX_BYTES="${1#*=}"
            shift
            ;;
        --path)
            [[ $# -ge 2 ]] || usage_error "--path requires an artifact path"
            set_path "$2"
            shift 2
            ;;
        --path=*)
            set_path "${1#*=}"
            shift
            ;;
        --)
            shift
            [[ $# -le 1 ]] || usage_error "artifact path specified more than once"
            if [[ $# -eq 1 ]]; then
                set_path "$1"
                shift
            fi
            break
            ;;
        -*)
            usage_error "unknown option '$1'"
            ;;
        *)
            set_path "$1"
            shift
            ;;
    esac
done

RAW_MAX_BYTES="$MAX_BYTES"
[[ "$RAW_MAX_BYTES" =~ ^[0-9]+$ ]] ||
    usage_error "max bytes must be a positive integer, got '$RAW_MAX_BYTES'"
CANONICAL_MAX_BYTES="${RAW_MAX_BYTES#"${RAW_MAX_BYTES%%[!0]*}"}"
[[ -n "$CANONICAL_MAX_BYTES" ]] ||
    usage_error "max bytes must be a positive integer, got '$RAW_MAX_BYTES'"
MAX_BYTES=$((10#$CANONICAL_MAX_BYTES))
[[ "$MAX_BYTES" == "$CANONICAL_MAX_BYTES" ]] ||
    usage_error "max bytes exceeds 64-bit integer range, got '$RAW_MAX_BYTES'"

mib() {
    awk -v bytes="$1" 'BEGIN { printf "%.2f", bytes / 1048576 }'
}

[[ -n "$WASM_PATH" ]] || usage_error "artifact path must not be empty"
[[ -e "$WASM_PATH" ]] || fail "artifact not found: $WASM_PATH (ceiling: $MAX_BYTES bytes; build it with: cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3)"
[[ -f "$WASM_PATH" ]] || fail "artifact is not a regular file: $WASM_PATH (ceiling: $MAX_BYTES bytes)"
[[ -r "$WASM_PATH" ]] || fail "artifact is not readable: $WASM_PATH (ceiling: $MAX_BYTES bytes)"
[[ -s "$WASM_PATH" ]] || fail "artifact is empty: $WASM_PATH (0 bytes; ceiling: $MAX_BYTES bytes)"

size=$(wc -c <"$WASM_PATH")
size="${size//[[:space:]]/}"
[[ "$size" =~ ^[0-9]+$ ]] || fail "could not determine byte size of $WASM_PATH"

if (( size > MAX_BYTES )); then
    excess=$((size - MAX_BYTES))
    unit="bytes"
    (( excess == 1 )) && unit="byte"
    fail "$WASM_PATH is $size bytes ($(mib "$size") MiB), exceeding the $MAX_BYTES-byte ($(mib "$MAX_BYTES") MiB) Pumpkin Market ceiling by $excess $unit"
fi

headroom=$((MAX_BYTES - size))
printf 'check-wasm-size: OK %s is %s bytes (%s MiB), ceiling %s bytes (%s MiB), %s bytes headroom\n' \
    "$WASM_PATH" "$size" "$(mib "$size")" "$MAX_BYTES" "$(mib "$MAX_BYTES")" "$headroom"
