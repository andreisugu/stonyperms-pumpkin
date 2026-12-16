#!/usr/bin/env bash
#
# interop-check.sh - prove that gate-stonyperms can read what this repository writes.
#
# Two interchange formats are checked against the Go reference implementation, not against
# our own reading of it:
#
#   1. the export bundle from crates/stonyperms-core/src/local/bundle.rs, plain and gzipped,
#      imported by Gate's manager.ImportFromFile;
#   2. the SQLite database written behind storage_type = "sqlite", opened by Gate's
#      storage.NewSQLStorage + manager.New.
#
# The fixtures come from two examples in this crate, so the bytes checked are the bytes the
# export and storage code paths actually produce. interop/ compiles against a checkout of
# gate-stonyperms and prints one record per line; every value asserted below appears in that
# output, and diff reports exactly which record differed otherwise.
#
# Usage:
#   ./scripts/interop-check.sh            check, or skip when a prerequisite is missing
#   ./scripts/interop-check.sh --require  check, and fail when a prerequisite is missing
#
# Environment:
#   GATE_DIR  gate-stonyperms checkout. Defaults to ../gate-stonyperms next to this repo.
#
# Go is taken from PATH, or from $HOME/go-1.26.9/bin/go. Without the Go toolchain or the
# sibling checkout the script prints why it skipped and exits 0, so a machine that only wants
# to build the crate is never blocked by a missing Go install; CI passes --require so a
# missing prerequisite fails there instead.
#
# Exit status: 0 checked and passed, or skipped; 1 checked and failed, or skipped while
# --require was given; 2 bad usage.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# dirname rather than ../ so the default path prints without a .. in it.
GATE_DIR=${GATE_DIR:-$(dirname "$REPO_ROOT")/gate-stonyperms}
REQUIRE=0

usage() {
    cat <<'USAGE'
usage: scripts/interop-check.sh [--require]

Checks that gate-stonyperms reads what this repository writes:
  - an export bundle, plain and .json.gz, through Gate's manager.ImportFromFile
  - a SQLite database through Gate's storage.NewSQLStorage + manager.New

Options:
  --require   fail when the Go toolchain or the gate-stonyperms checkout is missing,
              instead of skipping with exit status 0
  -h, --help  show this message

Environment:
  GATE_DIR    gate-stonyperms checkout. Defaults to ../gate-stonyperms.

Go comes from PATH, or from $HOME/go-1.26.9/bin/go.
Exit status: 0 passed or skipped, 1 failed (including a skip with --require), 2 bad usage.
USAGE
}

for argument in "$@"; do
    case "$argument" in
        --require) REQUIRE=1 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            printf 'interop-check: unknown argument: %s\n\n' "$argument" >&2
            usage >&2
            exit 2
            ;;
    esac
done

# --- prerequisites -----------------------------------------------------------------------

if command -v go >/dev/null 2>&1; then
    GO_BIN=$(command -v go)
elif [ -x "$HOME/go-1.26.9/bin/go" ]; then
    GO_BIN=$HOME/go-1.26.9/bin/go
else
    GO_BIN=
fi

# A directory is only the checkout when it carries the module declaration. Anything else
# (an empty path, a different repository) is treated as absent, so the skip below covers it
# instead of the failure arriving as a Go resolver error.
GATE_PRESENT=0
if [ -f "$GATE_DIR/go.mod" ] &&
    grep -qF 'module github.com/andreisugu/gate-stonyperms' "$GATE_DIR/go.mod"; then
    GATE_PRESENT=1
fi

MISSING=
if [ -z "$GO_BIN" ]; then
    MISSING='the Go toolchain (no go on PATH and no $HOME/go-1.26.9/bin/go)'
fi
if [ "$GATE_PRESENT" -eq 0 ]; then
    if [ -n "$MISSING" ]; then
        MISSING="$MISSING and "
    fi
    MISSING="${MISSING}the gate-stonyperms checkout at $GATE_DIR"
fi

if [ -n "$MISSING" ]; then
    if [ "$REQUIRE" -eq 1 ]; then
        {
            printf 'interop-check: FAILED - cannot run, missing %s\n' "$MISSING"
            printf '  install Go and clone https://github.com/andreisugu/gate-stonyperms, or set GATE_DIR.\n'
        } >&2
        exit 1
    fi
    printf 'interop-check: SKIPPED - missing %s\n' "$MISSING"
    printf '  this check compares our export and SQLite output against the Go reference\n'
    printf '  implementation, so it needs both. Install Go and clone the checkout, then\n'
    printf '  re-run; GATE_DIR points at it. Pass --require to fail instead of skipping.\n'
    exit 0
fi

GATE_DIR=$(cd "$GATE_DIR" && pwd)

# --- scratch space -----------------------------------------------------------------------

WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/stonyperms-interop.XXXXXXXX")
# shellcheck disable=SC2064  # expand WORK_DIR now, not when the trap runs
trap "rm -rf '$WORK_DIR'" EXIT

EXPORT_FILE=$WORK_DIR/export.json
EXPORT_GZIP=$WORK_DIR/export.json.gz
DATABASE=$WORK_DIR/fixture.db
CHECKER=$WORK_DIR/interop-check

printf 'interop-check: gate-stonyperms at %s\n' "$GATE_DIR"
printf 'interop-check: go at %s\n' "$GO_BIN"

# --- fixtures ----------------------------------------------------------------------------

printf 'interop-check: writing fixtures\n'
(
    cd "$REPO_ROOT"
    cargo run --quiet --locked -p stonyperms-core --example interop_export -- "$EXPORT_FILE"
    cargo run --quiet --locked --features sqlite -p stonyperms-core \
        --example interop_sqlite -- "$DATABASE"
) >"$WORK_DIR/fixtures.log" 2>&1 || {
    printf 'interop-check: FAILED - the fixture examples did not run\n' >&2
    sed 's/^/  /' "$WORK_DIR/fixtures.log" >&2
    exit 1
}
sed 's/^/  /' "$WORK_DIR/fixtures.log"

for produced in "$EXPORT_FILE" "$EXPORT_GZIP" "$DATABASE"; do
    if [ ! -s "$produced" ]; then
        printf 'interop-check: FAILED - the fixtures did not produce %s\n' "$produced" >&2
        exit 1
    fi
done

# --- checker -----------------------------------------------------------------------------
#
# interop/go.mod replaces gate-stonyperms with ../gate-stonyperms, which is the layout a
# sibling clone has. GATE_DIR may point anywhere, so the replace is rewritten into a scratch
# go.mod and passed with -modfile: the repository file is never edited, and -mod=mod lets the
# scratch copy pick up sums for a Gate commit this repo has not been built against yet.

printf 'interop-check: building the checker\n'
MODFILE=$WORK_DIR/go.mod
awk -v target="$GATE_DIR" '
    $1 == "replace" && $2 == "github.com/andreisugu/gate-stonyperms" {
        print "replace github.com/andreisugu/gate-stonyperms => " target
        next
    }
    { print }
' "$REPO_ROOT/interop/go.mod" >"$MODFILE"

if ! grep -qF "=> $GATE_DIR" "$MODFILE"; then
    printf 'interop-check: FAILED - could not point interop/go.mod at %s\n' "$GATE_DIR" >&2
    exit 1
fi
if [ -f "$REPO_ROOT/interop/go.sum" ]; then
    cp "$REPO_ROOT/interop/go.sum" "$WORK_DIR/go.sum"
fi

if ! (
    cd "$REPO_ROOT/interop"
    "$GO_BIN" build -mod=mod -modfile="$MODFILE" -o "$CHECKER" .
) >"$WORK_DIR/go-build.log" 2>&1; then
    printf 'interop-check: FAILED - the checker did not build against %s\n' "$GATE_DIR" >&2
    sed 's/^/  /' "$WORK_DIR/go-build.log" >&2
    exit 1
fi

# --- assertions --------------------------------------------------------------------------
#
# The summary is what Gate's importer reports for the bundle; the revision is part of
# ImportSummary but is Gate's internal counter, so run_checker drops it rather than assert it.
# The record block is every group, track, and user Gate loaded from the database, including
# the child records whose loss would be silent: nodes, static meta, a prioritized meta entry
# with its world context, a prioritized prefix, a parent, and the track's group order.

run_checker() {
    description=$1
    log=$2
    shift 2
    if ! "$CHECKER" "$@" >"$log.raw" 2>"$log.err"; then
        printf 'interop-check: FAILED - %s\n' "$description" >&2
        sed 's/^/  /' "$log.err" >&2
        exit 1
    fi
    sed '/^revision/d' "$log.raw" >"$log.actual"
    if [ ! -s "$log.actual" ]; then
        printf 'interop-check: FAILED - %s produced no records\n' "$description" >&2
        exit 1
    fi
}

expect() {
    description=$1
    expected=$2
    actual=$3
    if diff -u "$expected" "$actual" >"$WORK_DIR/diff.txt"; then
        printf '  ok: %s\n' "$description"
        return 0
    fi
    {
        printf 'interop-check: FAILED - %s\n' "$description"
        printf '  --- expected (scripts/interop-check.sh) vs actual (Gate)\n'
        sed 's/^/  /' "$WORK_DIR/diff.txt"
    } >&2
    exit 1
}

printf 'summary\tgroups=2\ttracks=1\tusers=1\treplaced=true\n' >"$WORK_DIR/import.expected"

printf 'group\tinterop\tweight=40\tdisplayName=Interop Team\n' >"$WORK_DIR/read.expected"
{
    printf 'group.node\tinterop\tinterop.command.use=true\n'
    printf 'group.meta\tinterop\tinterop.rank=gold\n'
    printf 'group.metaEntry\tinterop\tinterop.tier=gold\tpriority=7\tcontext.world=lobby\n'
    printf 'group.prefix\tinterop\tpriority=50\tvalue=&6[Interop&r]\n'
    printf 'group\tinterop-vip\tweight=90\tdisplayName=Interop VIP\n'
    printf 'group.node\tinterop-vip\tinterop.admin=true\n'
    printf 'group.parent\tinterop-vip\tinterop\n'
    printf 'track\tinterop-track\tgroups=interop,interop-vip\n'
    printf 'user\t00000000-0000-4000-8000-0000000000a1\tusername=InteropPlayer\tprimaryGroup=interop\n'
} >>"$WORK_DIR/read.expected"

printf 'interop-check: Gate importing %s\n' "$EXPORT_FILE"
run_checker "Gate's ImportFromFile rejected $EXPORT_FILE" \
    "$WORK_DIR/import-plain" import "$EXPORT_FILE"
sed 's/^/  /' "$WORK_DIR/import-plain.raw"
expect "import summary of export.json" "$WORK_DIR/import.expected" "$WORK_DIR/import-plain.actual"

# .json.gz is a separate code path on both sides: gzip on write here, gzip.NewReader on read
# in gate-stonyperms/manager/bulk_ops.go.
printf 'interop-check: Gate importing %s\n' "$EXPORT_GZIP"
run_checker "Gate's ImportFromFile rejected $EXPORT_GZIP" \
    "$WORK_DIR/import-gzip" import "$EXPORT_GZIP"
sed 's/^/  /' "$WORK_DIR/import-gzip.raw"
expect "import summary of export.json.gz" "$WORK_DIR/import.expected" "$WORK_DIR/import-gzip.actual"

printf 'interop-check: Gate reading %s\n' "$DATABASE"
run_checker "Gate's NewSQLStorage could not read $DATABASE" \
    "$WORK_DIR/read" read "$DATABASE"
sed 's/^/  /' "$WORK_DIR/read.raw"
expect "records read from fixture.db" "$WORK_DIR/read.expected" "$WORK_DIR/read.actual"

printf 'interop-check: PASSED - Gate read the export bundle (plain and gzip) and the SQLite database\n'
