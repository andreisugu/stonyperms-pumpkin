#!/usr/bin/env bash
#
# live-check.sh - boot the real Pumpkin host and prove the adapter inside it.
#
# Everything here is reachable only from a running server: that a component built from this
# worktree loads, that the command tree answers, that bridge mode really talks to a Gate over
# HTTP, and that the standalone stores appear on disk where the config says they do.
#
# The check drives the host through its console. Pumpkin's console reads a TTY, so the host is
# started under `script`, which gives it a pipe that behaves like one. Piping straight into the
# binary does not work: the console never reads anything and no command is ever executed.
#
# What a run does, in order:
#
#   1. resolves the host (`PUMPKIN_BIN`) and the server directory (`PUMPKIN_SERVER`);
#   2. builds the component for wasm32-wasip3, with `--features sqlite` when asked;
#   3. starts scripts/harness/mock_gate.py on a free loopback port and waits for /v1/health;
#   4. backs up plugins/data/stonyperms-pumpkin/config.toml and plugins/stonyperms_pumpkin.wasm,
#      then installs its own copy of both;
#   5. boots the host and feeds the console:
#
#        stonyperms status
#        stonyperms health         (bridge mode only)
#        stonyperms group list
#        stop
#
#   6. asserts on the output, and on the sqlite file when that store is under test;
#   7. restores the two files it replaced, removes what it created, and fails if a Pumpkin
#      process is still alive.
#
# The assertions, one per claim:
#
#   plugin loaded      "StonyPerms Pumpkin adapter loaded" and "Loaded stonyperms-pumpkin"
#   status usable      "Mode: <mode> | Server: <server_name> | Source: <source>"
#   known group        "======== Groups (2) ========" plus the group line the mode must produce
#   Gate reachable     "[SP] Hub health: ok | schema 1 | revision 7 | write false | sse true"  (bridge)
#   sqlite on disk     <storage_dir>/stonyperms.db with the 16 prefixed tables, version 1
#
# Usage:
#   ./scripts/live-check.sh [--mode bridge|standalone] [--storage json|sqlite] [--require] [--keep]
#
# Defaults: --mode bridge --storage json, which needs no wasi-sdk and no database.
#
# Environment:
#   PUMPKIN_BIN      the host binary. Default: <repo>/.test/pumpkin, then the main checkout's
#                    .test/pumpkin when this is a git worktree of that repository.
#   PUMPKIN_SERVER   the server directory the host runs from. Default: <dir of PUMPKIN_BIN>/server.
#   WASI_SDK         wasi-sdk 35 or newer, used for --storage sqlite. Default: $HOME/wasi-sdk-35.
#
# Without a usable host binary, server directory, or (for sqlite) wasi-sdk, the script prints
# what is missing and exits 0, so a machine that only wants the Rust tests is never blocked.
# `--require` turns that into a failure. CI never runs this: the contract is a 226 MB Pumpkin
# release binary plus a generated world, which CI has no way to obtain.
#
# Exit status: 0 checked and passed, or skipped; 1 checked and failed, or skipped while
# --require was given; 2 bad usage.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

MODE=bridge
STORAGE=json
REQUIRE=0
KEEP=0

# Generous enough for a world that is already generated: the host reaches its console in about
# half a second here, and takes longer the first time it has to generate one.
BOOT_TIMEOUT=120
COMMAND_TIMEOUT=30
STOP_TIMEOUT=60

SERVER_NAME=pumpkin-live-check
# Fixed and obviously fake. It has to clear the API's 16-character minimum, nothing more.
TOKEN=0123456789abcdef0123456789abcdef
# A directory of its own under the plugin data folder, so a run never reads or writes the
# store an operator already has, and so removing it at the end restores the tree exactly.
STORAGE_DIR_NAME=live-check
WASM_NAME=stonyperms_pumpkin.wasm

usage() {
    cat <<'USAGE'
usage: scripts/live-check.sh [options]

Boots the real Pumpkin host and checks the adapter inside it: that the component
loads, /stonyperms status answers, a known group is listed, and — for sqlite —
that the database file and its tables appear.

Options:
  --mode bridge|standalone    run the adapter against a mock Gate, or against its own
                              store (default: bridge)
  --storage json|sqlite       build and configure the standalone store; sqlite needs
                              wasi-sdk 35+ and --mode standalone (default: json)
  --require                   fail when the host binary or wasi-sdk is missing, instead
                              of skipping with exit status 0
  --keep                      leave logs, the config used, and the store behind, and
                              print where they are
  -h, --help                  show this message

Environment:
  PUMPKIN_BIN     the Pumpkin host binary (default: <repo>/.test/pumpkin)
  PUMPKIN_SERVER  the server directory it runs from (default: <dir of PUMPKIN_BIN>/server)
  WASI_SDK        wasi-sdk 35+ for --storage sqlite (default: $HOME/wasi-sdk-35)

Exit status: 0 passed or skipped, 1 failed (including a skip with --require), 2 bad usage.
USAGE
}

fail() {
    printf 'live-check: FAILED - %s\n' "$*" >&2
    exit 1
}

note() {
    printf 'live-check: %s\n' "$*"
}

# --- arguments ---------------------------------------------------------------------------

while [ "$#" -gt 0 ]; do
    case "$1" in
        --mode)
            [ "$#" -ge 2 ] || {
                printf 'live-check: --mode needs a value\n\n' >&2
                usage >&2
                exit 2
            }
            MODE=$2
            shift 2
            ;;
        --storage)
            [ "$#" -ge 2 ] || {
                printf 'live-check: --storage needs a value\n\n' >&2
                usage >&2
                exit 2
            }
            STORAGE=$2
            shift 2
            ;;
        --require)
            REQUIRE=1
            shift
            ;;
        --keep)
            KEEP=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            printf 'live-check: unknown argument: %s\n\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$MODE" in
    bridge | standalone) ;;
    *)
        printf 'live-check: --mode must be bridge or standalone, not %s\n\n' "$MODE" >&2
        usage >&2
        exit 2
        ;;
esac
case "$STORAGE" in
    json | sqlite) ;;
    *)
        printf 'live-check: --storage must be json or sqlite, not %s\n\n' "$STORAGE" >&2
        usage >&2
        exit 2
        ;;
esac
if [ "$STORAGE" = sqlite ] && [ "$MODE" != standalone ]; then
    printf 'live-check: --storage sqlite needs --mode standalone; bridge mode never opens a store\n\n' >&2
    usage >&2
    exit 2
fi

# --- host and prerequisites --------------------------------------------------------------

# The 226 MB host binary is not tracked, so it lives in a .test/ directory next to the checkout
# that owns it. This repository is routinely checked out as a worktree while the one host
# install stays in the main clone, so both places are tried before giving up.
main_checkout() {
    local common
    common=$(git -C "$REPO_ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || return 1
    # A worktree's common dir is <main>/.git; a bare repository has no worktree to use.
    local root
    root=$(dirname "$common")
    [ -d "$root" ] || return 1
    printf '%s\n' "$root"
}

PUMPKIN_BIN_DEFAULT=$REPO_ROOT/.test/pumpkin
if [ -z "${PUMPKIN_BIN:-}" ]; then
    PUMPKIN_BIN=
    if [ -x "$PUMPKIN_BIN_DEFAULT" ]; then
        PUMPKIN_BIN=$PUMPKIN_BIN_DEFAULT
    else
        MAIN_CHECKOUT=$(main_checkout || true)
        if [ -n "${MAIN_CHECKOUT:-}" ] && [ -x "$MAIN_CHECKOUT/.test/pumpkin" ]; then
            PUMPKIN_BIN=$MAIN_CHECKOUT/.test/pumpkin
        fi
    fi
fi

if [ -n "${PUMPKIN_BIN:-}" ]; then
    # Absolute, so the pid and error messages name one path rather than a ..-relative one.
    # The strip keeps a binary at /pumpkin from becoming //pumpkin. A path whose directory
    # does not resolve is left alone; it is reported as missing further down either way.
    if PUMPKIN_BIN_DIR=$(cd "$(dirname "$PUMPKIN_BIN")" 2>/dev/null && pwd); then
        PUMPKIN_BIN=${PUMPKIN_BIN_DIR%/}/$(basename "$PUMPKIN_BIN")
    fi
fi

if [ -n "${PUMPKIN_SERVER:-}" ]; then
    SERVER_DIR=$PUMPKIN_SERVER
elif [ -n "${PUMPKIN_BIN:-}" ]; then
    # The strip keeps a bogus binary such as /nope from reporting its server directory as
    # //server, which would be the only thing the skip message got wrong.
    SERVER_DIR=$(dirname "$PUMPKIN_BIN")
    SERVER_DIR=${SERVER_DIR%/}/server
else
    SERVER_DIR=$(dirname "$PUMPKIN_BIN_DEFAULT")/server
fi

WASI_SDK=${WASI_SDK:-$HOME/wasi-sdk-35}

MISSING=
add_missing() {
    if [ -n "$MISSING" ]; then
        MISSING="$MISSING; "
    fi
    MISSING="$MISSING$1"
}

if [ -z "${PUMPKIN_BIN:-}" ] || [ ! -x "$PUMPKIN_BIN" ]; then
    add_missing "the Pumpkin host binary at ${PUMPKIN_BIN:-$PUMPKIN_BIN_DEFAULT}"
fi
if [ ! -f "$SERVER_DIR/pumpkin.toml" ]; then
    add_missing "a host server directory at $SERVER_DIR (no pumpkin.toml in it)"
fi
for tool in python3 git cargo script; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        add_missing "the $tool command"
    fi
done
if [ "$STORAGE" = sqlite ]; then
    if [ ! -x "$WASI_SDK/bin/clang" ] || [ ! -x "$WASI_SDK/bin/llvm-ar" ]; then
        add_missing "wasi-sdk 35+ at $WASI_SDK (bin/clang and bin/llvm-ar)"
    fi
fi

if [ -n "$MISSING" ]; then
    if [ "$REQUIRE" -eq 1 ]; then
        {
            printf 'live-check: FAILED - cannot run, missing %s\n' "$MISSING"
            printf '  the host is the Pumpkin 0.3.1+26.4.1-26.70 (or 0.3.0+) release binary, placed as\n'
            printf '  .test/pumpkin next to a server directory created by one run of it:\n'
            printf '  https://github.com/Pumpkin-MC/Pumpkin/releases. Set PUMPKIN_BIN and\n'
            printf '  PUMPKIN_SERVER to point elsewhere. For --storage sqlite, install\n'
            printf '  https://github.com/WebAssembly/wasi-sdk 35+ or set WASI_SDK.\n'
        } >&2
        exit 1
    fi
    printf 'live-check: SKIPPED - missing %s\n' "$MISSING"
    printf '  this check boots the real host, so it needs the Pumpkin release binary;\n'
    printf '  the 226 MB binary and its generated world are not in the repository.\n'
    printf '  Place it at .test/pumpkin, or set PUMPKIN_BIN and PUMPKIN_SERVER, then\n'
    printf '  re-run. Pass --require to fail instead of skipping.\n'
    exit 0
fi

PLUGIN_DATA=$SERVER_DIR/plugins/data/stonyperms-pumpkin
PLUGIN_CONFIG=$PLUGIN_DATA/config.toml
PLUGIN_WASM=$SERVER_DIR/plugins/$WASM_NAME
STORE_DIR=$PLUGIN_DATA/$STORAGE_DIR_NAME
DATABASE=$STORE_DIR/stonyperms.db

[ -d "$PLUGIN_DATA" ] ||
    fail "$PLUGIN_DATA does not exist; is $SERVER_DIR a server that has loaded the plugin once?"
[ -d "$SERVER_DIR/plugins" ] || fail "$SERVER_DIR/plugins does not exist"

# Two hosts on one directory fight over ports 25565 and 19132 and over the world lock, and the
# check cannot tell its own child from a stranger's, so refuse rather than corrupt either.
if pgrep -x pumpkin >/dev/null 2>&1; then
    fail "a pumpkin process is already running (pids: $(pgrep -x pumpkin | tr '\n' ' ')); stop it first"
fi

# --- scratch space and restore-on-everything ---------------------------------------------

WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/stonyperms-live-check.XXXXXXXX")
BACKUP_DIR=$WORK_DIR/backup
mkdir -p "$BACKUP_DIR"
RAW_LOG=$WORK_DIR/host.raw.log
LOG=$WORK_DIR/host.log
MOCK_LOG=$WORK_DIR/mock-gate.log
CONFIG_USED=$WORK_DIR/config.toml.used
FIFO=$WORK_DIR/console.fifo

HOST_PID=
MOCK_PID=
FIFO_OPEN=0
RESTORED=0
# Restoring is driven by these flags, not by what happens to be in BACKUP_DIR: a run that
# fails before the backup step must leave both files completely alone, and a file that was
# absent before the run must be absent again after it.
BACKED_UP=0
CONFIG_EXISTED=0
WASM_EXISTED=0

# Put the two files the host reads back exactly as they were found. A failed run that skipped
# this would leave the operator's server pointing at a throwaway config or a half-built
# component, which is worse than not having a harness at all.
restore() {
    [ "$BACKED_UP" -eq 1 ] || return 0
    [ "$RESTORED" -eq 0 ] || return 0
    RESTORED=1
    if [ "$CONFIG_EXISTED" -eq 1 ]; then
        cp -p "$BACKUP_DIR/config.toml" "$PLUGIN_CONFIG"
    else
        rm -f "$PLUGIN_CONFIG"
    fi
    if [ "$WASM_EXISTED" -eq 1 ]; then
        cp -p "$BACKUP_DIR/wasm" "$PLUGIN_WASM"
    else
        rm -f "$PLUGIN_WASM"
    fi
}

stop_host() {
    [ -n "${HOST_PID:-}" ] || return 0
    if [ "$FIFO_OPEN" -eq 1 ]; then
        # The console is the polite way out: it saves the world and closes the log.
        printf 'stop\n' >&9 2>/dev/null || true
        for _ in $(seq 1 $((STOP_TIMEOUT * 5))); do
            if ! kill -0 "$HOST_PID" 2>/dev/null; then
                break
            fi
            sleep 0.2
        done
    fi
    if kill -0 "$HOST_PID" 2>/dev/null; then
        kill -TERM "$HOST_PID" 2>/dev/null || true
    fi
    # `script` exits before the host it started does, and a SIGTERM to script does not reach
    # the child, so the processes are stopped by name as well. Nothing else can be running:
    # pgrep -x pumpkin was empty before the host started.
    for _ in $(seq 1 30); do
        pgrep -x pumpkin >/dev/null 2>&1 || break
        sleep 0.2
    done
    if pgrep -x pumpkin >/dev/null 2>&1; then
        pkill -TERM -x pumpkin 2>/dev/null || true
        sleep 2
    fi
    if pgrep -x pumpkin >/dev/null 2>&1; then
        pkill -KILL -x pumpkin 2>/dev/null || true
    fi
    wait "$HOST_PID" 2>/dev/null || true
    HOST_PID=
}

cleanup() {
    status=$?
    trap - EXIT INT TERM
    set +e

    if [ "$FIFO_OPEN" -eq 1 ]; then
        exec 9>&-
        FIFO_OPEN=0
    fi
    stop_host

    if [ -n "${MOCK_PID:-}" ]; then
        mock_pid=$MOCK_PID
        kill "$mock_pid" 2>/dev/null
        wait "$mock_pid" 2>/dev/null
        # Checked after the wait, while the pid is still known, so a mock that ignored SIGTERM
        # is reported instead of being forgotten.
        if kill -0 "$mock_pid" 2>/dev/null; then
            printf 'live-check: FAILED - the mock Gate survived (pid %s)\n' "$mock_pid" >&2
            [ "$status" -eq 0 ] && status=1
        fi
        MOCK_PID=
    fi

    restore

    # The two files must be byte-identical again, and that is checked before the backup is
    # deleted: a silent mismatch would leave the harness broken by a run that exited 0.
    if [ "$CONFIG_EXISTED" -eq 1 ] && ! cmp -s "$BACKUP_DIR/config.toml" "$PLUGIN_CONFIG"; then
        printf 'live-check: FAILED - %s was not restored\n' "$PLUGIN_CONFIG" >&2
        [ "$status" -eq 0 ] && status=1
    fi
    if [ "$WASM_EXISTED" -eq 1 ] && ! cmp -s "$BACKUP_DIR/wasm" "$PLUGIN_WASM"; then
        printf 'live-check: FAILED - %s was not restored\n' "$PLUGIN_WASM" >&2
        [ "$status" -eq 0 ] && status=1
    fi

    if [ "$KEEP" -eq 0 ]; then
        rm -rf "$STORE_DIR"
        rm -rf "$WORK_DIR"
    fi

    if pgrep -x pumpkin >/dev/null 2>&1; then
        printf 'live-check: FAILED - a pumpkin process survived: %s\n' \
            "$(pgrep -x pumpkin | tr '\n' ' ')" >&2
        [ "$status" -eq 0 ] && status=1
    fi

    if [ "$KEEP" -eq 1 ]; then
        printf 'live-check: kept logs and artefacts in %s\n' "$WORK_DIR"
        printf '  host console: %s\n' "$LOG"
        printf '  raw console:  %s\n' "$RAW_LOG"
        printf '  mock Gate:    %s\n' "$MOCK_LOG"
        printf '  config used:  %s\n' "$CONFIG_USED"
        if [ -d "$STORE_DIR" ]; then
            printf '  store:        %s\n' "$STORE_DIR"
        fi
    fi

    exit "$status"
}

trap cleanup EXIT
# Convert the signals into an exit so the EXIT trap above runs exactly once on Ctrl-C.
trap 'exit 130' INT
trap 'exit 130' HUP
trap 'exit 143' TERM

# --- component ---------------------------------------------------------------------------

BUILD_FLAGS=(--release --locked --target wasm32-wasip3)
if [ "$STORAGE" = sqlite ]; then
    BUILD_FLAGS+=(--features sqlite)
    # rusqlite compiles SQLite's C sources for the target, so cc needs the wasi sysroot.
    export CC_wasm32_wasip3=$WASI_SDK/bin/clang
    export AR_wasm32_wasip3=$WASI_SDK/bin/llvm-ar
    export CFLAGS_wasm32_wasip3="--sysroot=$WASI_SDK/share/wasi-sysroot"
    note "building the component for $MODE mode with the sqlite feature (wasi-sdk at $WASI_SDK)"
else
    note "building the component for $MODE mode"
fi

if ! (
    cd "$REPO_ROOT"
    cargo build -p stonyperms-pumpkin "${BUILD_FLAGS[@]}"
) >"$WORK_DIR/build.log" 2>&1; then
    printf 'live-check: FAILED - the component did not build\n' >&2
    sed 's/^/  /' "$WORK_DIR/build.log" >&2
    exit 1
fi
sed 's/^/  /' "$WORK_DIR/build.log"

BUILT_WASM=$REPO_ROOT/target/wasm32-wasip3/release/stonyperms_pumpkin.wasm
[ -s "$BUILT_WASM" ] || fail "the build produced no component at $BUILT_WASM"

# --- mock Gate ---------------------------------------------------------------------------

MOCK_PORT=
GATE_URL=
if [ "$MODE" = bridge ]; then
    python3 "$REPO_ROOT/scripts/harness/mock_gate.py" \
        --port 0 \
        --token "$TOKEN" \
        --server-name "$SERVER_NAME" >"$MOCK_LOG" 2>&1 &
    MOCK_PID=$!

    for _ in $(seq 1 100); do
        if grep -q 'listening on 127.0.0.1:' "$MOCK_LOG" 2>/dev/null; then
            break
        fi
        if ! kill -0 "$MOCK_PID" 2>/dev/null; then
            printf 'live-check: FAILED - the mock Gate exited before listening\n' >&2
            sed 's/^/  /' "$MOCK_LOG" >&2
            exit 1
        fi
        sleep 0.1
    done
    MOCK_PORT=$(sed -n 's/.*listening on 127\.0\.0\.1:\([0-9]\{1,\}\).*/\1/p' "$MOCK_LOG" | head -n 1)
    [ -n "$MOCK_PORT" ] || fail "could not read the mock Gate's port from $MOCK_LOG"
    GATE_URL=http://127.0.0.1:$MOCK_PORT

    # Bound is not the same as answering: wait for a real 200 rather than the printed line.
    if ! python3 - "$MOCK_PORT" "$TOKEN" <<'PY' >>"$MOCK_LOG" 2>&1
import json
import sys
import time
import urllib.request

port, token = sys.argv[1], sys.argv[2]
deadline = time.time() + 20
last = None
while time.time() < deadline:
    try:
        request = urllib.request.Request(
            f"http://127.0.0.1:{port}/v1/health",
            headers={"Authorization": f"Bearer {token}"},
        )
        with urllib.request.urlopen(request, timeout=2) as response:
            body = json.load(response)
        print(f"ready: {body}", flush=True)
        sys.exit(0)
    except Exception as error:  # noqa: BLE001 - any failure means "not ready yet"
        last = error
        time.sleep(0.2)
print(f"not ready: {last}", file=sys.stderr)
sys.exit(1)
PY
    then
        printf 'live-check: FAILED - the mock Gate never answered /v1/health\n' >&2
        sed 's/^/  /' "$MOCK_LOG" >&2
        exit 1
    fi
    note "mock Gate ready at $GATE_URL"
fi

# --- install config and component ---------------------------------------------------------

if [ -f "$PLUGIN_CONFIG" ]; then
    cp -p "$PLUGIN_CONFIG" "$BACKUP_DIR/config.toml"
    CONFIG_EXISTED=1
fi
if [ -f "$PLUGIN_WASM" ]; then
    cp -p "$PLUGIN_WASM" "$BACKUP_DIR/wasm"
    WASM_EXISTED=1
fi
BACKED_UP=1

if [ "$MODE" = bridge ]; then
    {
        printf 'mode = "bridge"\n'
        printf 'server_name = "%s"\n\n' "$SERVER_NAME"
        printf '[api]\n'
        printf 'base_url = "%s"\n' "$GATE_URL"
        printf 'token = "%s"\n' "$TOKEN"
        # The mock has no write surface, so both sides report writes off.
        printf 'write_enabled = false\n'
        # The mock serves /v1/events, but a poll loop would make this check time-dependent.
        # Bridge reads do not need it, so it stays off and the run is deterministic.
        printf 'sse_enabled = false\n\n'
        printf '[bridge]\n'
        printf 'fail_closed = true\n'
        printf 'refresh_seconds = 30\n'
    } >"$CONFIG_USED"
else
    {
        printf 'mode = "standalone"\n'
        printf 'server_name = "%s"\n\n' "$SERVER_NAME"
        printf '[standalone]\n'
        printf 'storage_type = "%s"\n' "$STORAGE"
        printf 'storage_dir = "%s"\n' "$STORAGE_DIR_NAME"
        printf 'storage_file = "stonyperms.db"\n'
        printf 'table_prefix = "stonyperms_"\n'
    } >"$CONFIG_USED"
fi

cp "$CONFIG_USED" "$PLUGIN_CONFIG"
cp "$BUILT_WASM" "$PLUGIN_WASM"
note "installed $PLUGIN_WASM ($(wc -c <"$PLUGIN_WASM") bytes)"

# --- boot the host -----------------------------------------------------------------------

# A FIFO rather than a here-document: the commands must arrive after the server is up, and the
# console must not see EOF while it waits for them. O_RDWR on a FIFO opens without blocking.
mkfifo "$FIFO"
exec 9<>"$FIFO"
FIFO_OPEN=1
: >"$RAW_LOG"

(
    cd "$SERVER_DIR"
    exec script -qec '../pumpkin' /dev/null
) <"$FIFO" >"$RAW_LOG" 2>&1 &
HOST_PID=$!

strip_ansi() {
    LC_ALL=C sed -e 's/\x1B\[[0-9;]*[A-Za-z]//g' -e 's/\r$//' "$RAW_LOG" >"$LOG"
}

refresh_log() {
    if [ -f "$RAW_LOG" ]; then
        strip_ansi
    fi
}

# Waits for the console to print something, instead of sleeping and hoping. $2 is a fixed
# string, so a pattern never has to be escaped.
expect_output() {
    description=$1
    pattern=$2
    limit=${3:-$COMMAND_TIMEOUT}
    for _ in $(seq 1 $((limit * 5))); do
        refresh_log
        if grep -qF -- "$pattern" "$LOG" 2>/dev/null; then
            printf '  ok: %s\n' "$description"
            return 0
        fi
        if [ -n "${HOST_PID:-}" ] && ! kill -0 "$HOST_PID" 2>/dev/null; then
            break
        fi
        sleep 0.2
    done
    refresh_log
    {
        printf 'live-check: FAILED - %s\n' "$description"
        printf '  expected the host console to contain:\n'
        printf '    %s\n' "$pattern"
        printf '  last 30 lines of the console:\n'
        tail -n 30 "$LOG" 2>/dev/null | sed 's/^/    /'
    } >&2
    exit 1
}

# Sends one console line. The host echoes it as "$ <command>", which is also the marker a
# caller waits on before trusting that a command was read at all.
console() {
    [ "$FIFO_OPEN" -eq 1 ] || fail "the console is closed"
    printf '%s\n' "$1" >&9
}

note "booting the host from $SERVER_DIR"
expect_output "the host reached its console" "Server is now running" "$BOOT_TIMEOUT"
expect_output "the plugin loaded" "StonyPerms Pumpkin adapter loaded" 5
expect_output "the host registered the plugin" "Loaded stonyperms-pumpkin" 5

# --- the command sequence ----------------------------------------------------------------

if [ "$MODE" = bridge ]; then
    console 'stonyperms status'
    expect_output \
        "status reports bridge mode and the Gate URL" \
        "Mode: bridge | API: $GATE_URL"
    expect_output \
        "status reports the configured backend server" \
        "Server: $SERVER_NAME"
    console 'stonyperms health'
    expect_output \
        "health reaches the mock Gate and reads its snapshot" \
        "[SP] Hub health: ok | schema 1 | revision 7 | write false | sse true"
    console 'stonyperms group list'
    expect_output \
        "group list returns the snapshot's groups" \
        "======== Groups (2) ========"
    expect_output \
        "the vip group from the mock Gate is visible" \
        "  vip (weight=10, display=VIP)"
else
    console 'stonyperms status'
    if [ "$STORAGE" = sqlite ]; then
        SOURCE="sqlite ($STORAGE_DIR_NAME/stonyperms.db)"
    else
        SOURCE="json ($STORAGE_DIR_NAME)"
    fi
    expect_output \
        "status reports standalone mode and the store it opened" \
        "Mode: standalone | Storage: $SOURCE"
    expect_output \
        "status reports the configured backend server" \
        "Server: $SERVER_NAME"
    expect_output \
        "status names the local engine as the policy" \
        "Policy: local engine | Stale Grace: n/a"
    console 'stonyperms group list'
    expect_output \
        "group list returns the seeded store" \
        "======== Groups (2) ========"
    # The store seeds this group as "&cAdmin"; the command output strips legacy codes on
    # console, leaving clean "Admin".
    expect_output \
        "the seeded admin group is visible" \
        "  admin (weight=100, display=Admin)"
fi

# --- the store on disk -------------------------------------------------------------------

if [ "$STORAGE" = sqlite ]; then
    [ -s "$DATABASE" ] ||
        fail "no SQLite database at $DATABASE, though the plugin reported it opened one"
    note "database at $DATABASE ($(wc -c <"$DATABASE") bytes)"
    if ! python3 - "$DATABASE" <<'PY'
import sqlite3
import sys

path = sys.argv[1]
expected = [
    "schema_meta",
    "groups",
    "group_nodes",
    "group_parents",
    "group_affixes",
    "group_meta",
    "group_meta_entries",
    "users",
    "user_nodes",
    "user_parents",
    "user_affixes",
    "user_meta",
    "user_meta_entries",
    "tracks",
    "track_groups",
    "logs",
]
prefix = "stonyperms_"

connection = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
present = {
    row[0] for row in connection.execute("SELECT name FROM sqlite_master WHERE type = 'table'")
}
missing = [f"{prefix}{name}" for name in expected if f"{prefix}{name}" not in present]
if missing:
    print(f"missing tables: {', '.join(missing)}", file=sys.stderr)
    print(f"present tables: {', '.join(sorted(present))}", file=sys.stderr)
    sys.exit(1)

try:
    versions = [row[0] for row in connection.execute(f"SELECT version FROM {prefix}schema_meta")]
except sqlite3.Error as error:
    print(f"schema_meta is unreadable: {error}", file=sys.stderr)
    sys.exit(1)
if versions != [1]:
    print(f"schema_meta holds {versions}, expected [1]", file=sys.stderr)
    sys.exit(1)

groups = [row[0] for row in connection.execute(f"SELECT name FROM {prefix}groups ORDER BY weight DESC")]
print(f"  ok: {len(expected)} tables behind {prefix}, schema version 1")
print(f"  ok: groups table holds {', '.join(groups) if groups else '(nothing)'}")
PY
    then
        printf 'live-check: FAILED - the SQLite database at %s is not the expected schema\n' \
            "$DATABASE" >&2
        exit 1
    fi
else
    if [ "$MODE" = standalone ]; then
        [ -f "$STORE_DIR/groups.json" ] || fail "no JSON store at $STORE_DIR/groups.json"
        note "json store at $STORE_DIR"
    fi
fi

# --- shut the host down ------------------------------------------------------------------

console 'stop'
expect_output "the host stopped on the console's stop command" "The server has stopped." "$STOP_TIMEOUT"
exec 9>&-
FIFO_OPEN=0
wait "$HOST_PID" 2>/dev/null || true
HOST_PID=

if grep -qF 'ERROR' "$LOG" 2>/dev/null; then
    # Not fatal: the host logs unrelated plugin errors. Reported so a run that passes with
    # noise in it is visible rather than quietly green.
    printf 'live-check: note - the console logged errors:\n'
    grep -F 'ERROR' "$LOG" | sed 's/^/  /'
fi

note "PASSED - $MODE mode, $STORAGE storage, host $PUMPKIN_BIN"
