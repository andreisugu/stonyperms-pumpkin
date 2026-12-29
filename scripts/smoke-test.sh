#!/usr/bin/env bash
# Smoke-test a built StonyPerms Pumpkin WASM component against a real, pinned Pumpkin release.
#
# Unlike scripts/live-check.sh (which mutates an existing server checkout), this script is
# completely self-contained and CI-safe: it downloads and SHA-256-verifies the pinned Pumpkin
# release binary, boots an ephemeral server on free loopback ports, pre-approves the exact
# WASM SHA-256 in permission_cache.json, and verifies real plugin loading, WASI HTTP bridge
# calls (via scripts/harness/mock_gate.py), standalone JSON/SQLite storage, and live console
# commands.
#
# Usage:
#   scripts/smoke-test.sh [--mode bridge|standalone|both] [--storage json|sqlite] [path/to/plugin.wasm]
#
# Environment overrides:
#   PUMPKIN_VERSION   Pumpkin release tag to test (default: 0.3.1+26.4.1-26.70)
#   PUMPKIN_ASSET     Release binary asset name (default: pumpkin-X64-Linux)
#   PUMPKIN_CACHE_DIR Directory for the downloaded Pumpkin binary
#   PUMPKIN_BIN       Use an already-downloaded Pumpkin binary instead
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PUMPKIN_VERSION="${PUMPKIN_VERSION:-0.3.1+26.4.1-26.70}"
PUMPKIN_ASSET="${PUMPKIN_ASSET:-pumpkin-X64-Linux}"
CACHE_DIR="${PUMPKIN_CACHE_DIR:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/stonyperms-pumpkin-smoke-cache}"
PUMPKIN_BIN="${PUMPKIN_BIN:-$CACHE_DIR/${PUMPKIN_VERSION}-${PUMPKIN_ASSET}}"

MODE="both"
STORAGE="json"
WASM_PATH=""

usage() {
    cat <<'USAGE'
usage: scripts/smoke-test.sh [--mode bridge|standalone|both] [--storage json|sqlite] [path/to/plugin.wasm]

Tests an already-built StonyPerms Pumpkin WASM component against a real pinned Pumpkin server.
USAGE
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --mode)
            [[ $# -ge 2 ]] || { echo "error: --mode requires a value" >&2; exit 2; }
            MODE="$2"
            shift 2
            ;;
        --storage)
            [[ $# -ge 2 ]] || { echo "error: --storage requires a value" >&2; exit 2; }
            STORAGE="$2"
            shift 2
            ;;
        -*)
            echo "error: unknown flag: $1" >&2
            exit 2
            ;;
        *)
            [[ -z "$WASM_PATH" ]] || { echo "error: unexpected extra argument: $1" >&2; exit 2; }
            WASM_PATH="$1"
            shift
            ;;
    esac
done

case "$MODE" in
    bridge | standalone | both) ;;
    *) echo "error: invalid --mode '$MODE' (expected bridge, standalone, or both)" >&2; exit 2 ;;
esac
case "$STORAGE" in
    json | sqlite) ;;
    *) echo "error: invalid --storage '$STORAGE' (expected json or sqlite)" >&2; exit 2 ;;
esac
if [[ "$STORAGE" == "sqlite" && "$MODE" == "bridge" ]]; then
    echo "error: --storage sqlite requires --mode standalone" >&2
    exit 2
fi

if [[ -z "$WASM_PATH" ]]; then
    WASM_PATH="$REPO_ROOT/target/wasm32-wasip3/release/stonyperms_pumpkin.wasm"
fi
if [[ ! -s "$WASM_PATH" ]]; then
    echo "error: plugin WASM not found or empty: $WASM_PATH" >&2
    exit 1
fi
WASM_PATH="$(cd "$(dirname "$WASM_PATH")" && pwd)/$(basename "$WASM_PATH")"

for cmd in curl python3 script; do
    command -v "$cmd" >/dev/null 2>&1 || { echo "error: required tool missing: $cmd" >&2; exit 1; }
done

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{ print $1 }'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{ print $1 }'
    else
        echo "error: sha256sum or shasum is required" >&2
        return 1
    fi
}

free_tcp_port() {
    python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}

ensure_pumpkin_bin() {
    if [[ -x "$PUMPKIN_BIN" ]]; then
        return 0
    fi
    mkdir -p "$(dirname "$PUMPKIN_BIN")"
    local encoded_version="${PUMPKIN_VERSION//+/%2B}"
    local base_url="https://github.com/Pumpkin-MC/Pumpkin/releases/download/${encoded_version}"
    local checksums_file="${PUMPKIN_BIN}.checksums.sha256"

    if [[ ! -s "$checksums_file" ]]; then
        echo "[pumpkin-smoke] Fetching checksums for Pumpkin $PUMPKIN_VERSION..."
        curl -fsSL --retry 3 "$base_url/checksums.sha256" -o "$checksums_file"
    fi

    local expected_sha
    expected_sha="$(awk -v asset="$PUMPKIN_ASSET" '$2 == asset { print $1; exit }' "$checksums_file")"
    if [[ -z "$expected_sha" ]]; then
        echo "error: no checksum found for $PUMPKIN_ASSET in $checksums_file" >&2
        exit 1
    fi

    echo "[pumpkin-smoke] Downloading Pumpkin $PUMPKIN_VERSION ($PUMPKIN_ASSET)..."
    local tmp_bin="${PUMPKIN_BIN}.download.$$"
    curl -fsSL --retry 3 "$base_url/$PUMPKIN_ASSET" -o "$tmp_bin"
    chmod +x "$tmp_bin"

    local actual_sha
    actual_sha="$(sha256_file "$tmp_bin")"
    if [[ "$actual_sha" != "$expected_sha" ]]; then
        echo "error: checksum mismatch for $PUMPKIN_ASSET (expected $expected_sha, got $actual_sha)" >&2
        rm -f "$tmp_bin"
        exit 1
    fi
    mv "$tmp_bin" "$PUMPKIN_BIN"
}

ensure_pumpkin_bin
WASM_SHA="$(sha256_file "$WASM_PATH")"
echo "[pumpkin-smoke] Testing $(basename "$WASM_PATH") (sha256=${WASM_SHA:0:12}...) on Pumpkin $PUMPKIN_VERSION"

ACTIVE_PIDS=()
WORK_DIRS=()
cleanup() {
    local code=$?
    for pid in "${ACTIVE_PIDS[@]:-}"; do
        if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
            kill -TERM "$pid" 2>/dev/null || true
            sleep 0.5
            kill -KILL "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    for dir in "${WORK_DIRS[@]:-}"; do
        [[ -n "$dir" ]] && rm -rf "$dir"
    done
    exit "$code"
}
trap cleanup EXIT INT TERM

strip_ansi_file() {
    LC_ALL=C sed -e 's/\x1B\[[0-9;]*[A-Za-z]//g' -e 's/\r$//' "$1" > "$2"
}

run_case() {
    local case_mode="$1"
    local case_storage="$2"
    local server_name="pumpkin-smoke"
    local token="0123456789abcdef0123456789abcdef"
    local store_dir_name="smoke-store"

    local work_dir
    work_dir="$(mktemp -d "${TMPDIR:-/tmp}/stonyperms-pumpkin-smoke.XXXXXX")"
    WORK_DIRS+=("$work_dir")

    local srv_dir="$work_dir/server"
    local raw_log="$work_dir/host.raw.log"
    local clean_log="$work_dir/host.log"
    local mock_log="$work_dir/mock-gate.log"
    local fifo="$work_dir/console.fifo"
    mkdir -p "$srv_dir/plugins/data/stonyperms-pumpkin"

    # Bind to a free loopback TCP port, disable Bedrock/LAN/telemetry, and pre-approve the
    # plugin's exact capability set via Pumpkin's native [plugins.overrides] config.
    local jport
    jport="$(free_tcp_port)"
    cat > "$srv_dir/pumpkin.toml" <<TOML
[networking.java]
enabled = true
address = "127.0.0.1:${jport}"
online_mode = false

[networking.bedrock]
enabled = false

[networking.lan_broadcast]
enabled = false

[plugins]
enabled = true
ask_permission_confirmation = false
allow_unsigned = true

[plugins.overrides."stonyperms-pumpkin"]
allowed_permissions = ["http.outbound", "fs.read.data", "fs.write.data"]

[update_checker]
enabled = false

[telemetry]
enabled = false
TOML

    cp "$WASM_PATH" "$srv_dir/plugins/stonyperms-pumpkin.wasm"

    local mock_pid="" gate_url=""
    if [[ "$case_mode" == "bridge" ]]; then
        python3 "$REPO_ROOT/scripts/harness/mock_gate.py" \
            --port 0 \
            --token "$token" \
            --server-name "$server_name" >"$mock_log" 2>&1 &
        mock_pid=$!
        ACTIVE_PIDS+=("$mock_pid")

        for _ in $(seq 1 100); do
            if grep -q 'listening on 127\.0\.0\.1:' "$mock_log" 2>/dev/null; then
                break
            fi
            if ! kill -0 "$mock_pid" 2>/dev/null; then
                echo "FAIL: mock_gate.py exited early" >&2
                cat "$mock_log" >&2
                exit 1
            fi
            sleep 0.1
        done
        local mock_port
        mock_port="$(sed -n 's/.*listening on 127\.0\.0\.1:\([0-9]\{1,\}\).*/\1/p' "$mock_log" | head -n 1)"
        [[ -n "$mock_port" ]] || { echo "FAIL: could not determine mock Gate port" >&2; cat "$mock_log" >&2; exit 1; }
        gate_url="http://127.0.0.1:${mock_port}"

        cat > "$srv_dir/plugins/data/stonyperms-pumpkin/config.toml" <<TOML
mode = "bridge"
server_name = "${server_name}"

[api]
base_url = "${gate_url}"
token = "${token}"
write_enabled = false
sse_enabled = false

[bridge]
fail_closed = true
refresh_seconds = 30
TOML
    else
        cat > "$srv_dir/plugins/data/stonyperms-pumpkin/config.toml" <<TOML
mode = "standalone"
server_name = "${server_name}"

[standalone]
storage_type = "${case_storage}"
storage_dir = "${store_dir_name}"
storage_file = "stonyperms.db"
table_prefix = "stonyperms_"
TOML
    fi

    mkfifo "$fifo"
    exec 9<>"$fifo"
    : > "$raw_log"

    echo "[pumpkin-smoke] Booting Pumpkin ($case_mode/$case_storage) on 127.0.0.1:${jport}..."
    (
        cd "$srv_dir"
        exec script -qec "$PUMPKIN_BIN" /dev/null
    ) <"$fifo" >"$raw_log" 2>&1 &
    local host_pid=$!
    ACTIVE_PIDS+=("$host_pid")

    wait_log() {
        local desc="$1" needle="$2" timeout_s="${3:-45}"
        for _ in $(seq 1 $((timeout_s * 5))); do
            strip_ansi_file "$raw_log" "$clean_log"
            if grep -qF -- "$needle" "$clean_log" 2>/dev/null; then
                echo "  ok: $desc"
                return 0
            fi
            if grep -qE 'Failed to load plugin|Failed to initialize plugin' "$clean_log" 2>/dev/null; then
                echo "FAIL ($case_mode/$case_storage): plugin failed to load/initialize" >&2
                tail -n 60 "$clean_log" >&2
                exit 1
            fi
            if ! kill -0 "$host_pid" 2>/dev/null; then
                break
            fi
            sleep 0.2
        done
        strip_ansi_file "$raw_log" "$clean_log"
        echo "FAIL ($case_mode/$case_storage): timed out waiting for '$needle' ($desc)" >&2
        tail -n 60 "$clean_log" >&2
        exit 1
    }

    wait_log "Pumpkin server reached console" "Server is now running" 90
    wait_log "StonyPerms adapter initialized" "StonyPerms Pumpkin adapter loaded" 10
    wait_log "Pumpkin registered stonyperms-pumpkin" "Loaded stonyperms-pumpkin" 10

    if [[ "$case_mode" == "bridge" ]]; then
        printf 'stonyperms status\n' >&9
        wait_log "status reports bridge + mock Gate URL" "Mode: bridge | API: ${gate_url}" 30
        wait_log "status reports configured server" "Server: ${server_name}" 30
        printf 'stonyperms health\n' >&9
        wait_log "health reaches mock Gate over wasi:http" "[SP] Hub health: ok | schema 1 | revision 7 | write false | sse true" 30
        printf 'stonyperms group list\n' >&9
        wait_log "group list returns mock Gate groups" "======== Groups (2) ========" 30
        wait_log "vip group visible" "  vip (weight=10, display=VIP)" 30
    else
        local expected_source="json (${store_dir_name})"
        if [[ "$case_storage" == "sqlite" ]]; then
            expected_source="sqlite (${store_dir_name}/stonyperms.db)"
        fi
        printf 'stonyperms status\n' >&9
        wait_log "status reports standalone store" "Mode: standalone | Storage: ${expected_source}" 30
        wait_log "status reports configured server" "Server: ${server_name}" 30
        printf 'stonyperms group list\n' >&9
        wait_log "group list returns seeded groups" "======== Groups (2) ========" 30
        wait_log "admin group visible" "  admin (weight=100, display=Admin)" 30
    fi

    printf 'stop\n' >&9 || true
    exec 9>&-
    for _ in $(seq 1 100); do
        kill -0 "$host_pid" 2>/dev/null || break
        sleep 0.2
    done
    if kill -0 "$host_pid" 2>/dev/null; then
        kill -TERM "$host_pid" 2>/dev/null || true
        sleep 1
        kill -KILL "$host_pid" 2>/dev/null || true
    fi
    wait "$host_pid" 2>/dev/null || true

    if [[ -n "$mock_pid" ]]; then
        kill -TERM "$mock_pid" 2>/dev/null || true
        wait "$mock_pid" 2>/dev/null || true
    fi

    if [[ "$case_mode" == "standalone" ]]; then
        local store_path="$srv_dir/plugins/data/stonyperms-pumpkin/${store_dir_name}"
        if [[ "$case_storage" == "json" ]]; then
            [[ -s "$store_path/groups.json" ]] || { echo "FAIL: missing $store_path/groups.json" >&2; exit 1; }
            echo "  ok: JSON store written to disk (groups.json)"
        else
            local db_path="$store_path/stonyperms.db"
            [[ -s "$db_path" ]] || { echo "FAIL: missing SQLite database $db_path" >&2; exit 1; }
            python3 - "$db_path" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")}
expected = {
    "stonyperms_schema_meta", "stonyperms_groups", "stonyperms_group_parents",
    "stonyperms_group_nodes", "stonyperms_group_affixes", "stonyperms_group_meta",
    "stonyperms_group_meta_entries", "stonyperms_users", "stonyperms_user_parents",
    "stonyperms_user_nodes", "stonyperms_user_affixes", "stonyperms_user_meta",
    "stonyperms_user_meta_entries", "stonyperms_tracks", "stonyperms_track_groups",
    "stonyperms_logs",
}
missing = sorted(expected - tables)
assert not missing, f"missing SQLite tables: {missing}"
versions = [r[0] for r in conn.execute("SELECT version FROM stonyperms_schema_meta")]
assert versions == [1], f"unexpected schema_meta versions: {versions}"
groups = [r[0] for r in conn.execute("SELECT name FROM stonyperms_groups ORDER BY weight DESC")]
assert "admin" in groups and "default" in groups, f"unexpected seeded groups: {groups}"
PY
            echo "  ok: SQLite database verified (16 tables, schema_version=1)"
        fi
    fi

    echo "[pumpkin-smoke] PASS ($case_mode/$case_storage) on Pumpkin $PUMPKIN_VERSION"
}

if [[ "$MODE" == "both" ]]; then
    run_case standalone "$STORAGE"
    run_case bridge json
else
    run_case "$MODE" "$STORAGE"
fi
