#!/usr/bin/env sh
# Project A10 supervisor for Termux (Samsung A10s).
#
# Runs a10-node in a restart loop with capped exponential backoff, a
# single-instance pidfile, simple log rotation, and clean signal forwarding.
# Android can kill Termux at any time; this script (started at boot via
# termux-boot-a10.sh) brings the node back automatically.
#
# Usage:
#   ./scripts/run-a10.sh
#
# Environment:
#   A10_BIN        path to a10-node binary (default: ./target/release/a10-node,
#                  falls back to ./target/debug/a10-node)
#   A10_WAKE_LOCK  set to 1 to hold a termux wakelock while running (default: 0;
#                  note this increases battery drain and does NOT prevent
#                  Android from killing the process)
set -eu

PROJECT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$PROJECT_DIR"

mkdir -p logs data

LOG_FILE="logs/a10.log"
PID_FILE="logs/a10.pid"
MAX_LOG_BYTES=10485760   # 10 MiB, then rotate to a10.log.1

log_line() {
    printf '%s [run-a10] %s\n' "$(date '+%Y-%m-%dT%H:%M:%S%z' 2>/dev/null || echo '?')" "$*" >> "$LOG_FILE"
}

# --- single instance guard ---------------------------------------------------
if [ -f "$PID_FILE" ]; then
    old_pid=$(cat "$PID_FILE" 2>/dev/null || echo "")
    if [ -n "$old_pid" ] && kill -0 "$old_pid" 2>/dev/null; then
        echo "[run-a10] already running (pid $old_pid, $PID_FILE); refusing to start a second instance" >&2
        exit 1
    fi
    rm -f "$PID_FILE"
fi
printf '%s\n' "$$" > "$PID_FILE"

CHILD_PID=""
SLEEP_PID=""
cleanup() {
    if [ -n "$CHILD_PID" ]; then
        kill "$CHILD_PID" 2>/dev/null || true
        wait "$CHILD_PID" 2>/dev/null || true
    fi
    if [ -n "$SLEEP_PID" ]; then
        kill "$SLEEP_PID" 2>/dev/null || true
    fi
    if [ "${A10_WAKE_LOCK:-0}" = "1" ] && command -v termux-wake-unlock >/dev/null 2>&1; then
        termux-wake-unlock >/dev/null 2>&1 || true
    fi
    rm -f "$PID_FILE"
}
handle_signal() {
    trap - INT TERM
    cleanup
    exit 0
}
trap cleanup EXIT
trap handle_signal INT TERM

# --- locate binary ------------------------------------------------------------
BIN="${A10_BIN:-}"
if [ -z "$BIN" ]; then
    if [ -x "./target/release/a10-node" ]; then
        BIN="./target/release/a10-node"
    elif [ -x "./target/debug/a10-node" ]; then
        BIN="./target/debug/a10-node"
    else
        echo "[run-a10] no binary found; build first: cargo build --release" >&2
        exit 1
    fi
fi

# --- log rotation (once at startup) -------------------------------------------
if [ -f "$LOG_FILE" ]; then
    size=$(wc -c < "$LOG_FILE" 2>/dev/null || echo 0)
    size=$(printf '%s' "$size" | tr -d ' ')
    if [ "$size" -gt "$MAX_LOG_BYTES" ] 2>/dev/null; then
        mv "$LOG_FILE" "$LOG_FILE.1" 2>/dev/null || true
        log_line "rotated oversized log to a10.log.1"
    fi
fi

# --- optional wakelock ---------------------------------------------------------
if [ "${A10_WAKE_LOCK:-0}" = "1" ] && command -v termux-wake-lock >/dev/null 2>&1; then
    termux-wake-lock >/dev/null 2>&1 || true
    log_line "termux wakelock acquired (A10_WAKE_LOCK=1)"
fi

# --- supervision loop ----------------------------------------------------------
log_line "supervisor starting (bin=$BIN pid=$$)"
attempt=0
while :; do
    attempt=$((attempt + 1))
    started_at=$(date +%s 2>/dev/null || echo 0)

    log_line "starting a10-node (attempt $attempt)"
    "$BIN" >> "$LOG_FILE" 2>&1 &
    CHILD_PID=$!
    set +e
    wait "$CHILD_PID"
    status=$?
    set -e
    CHILD_PID=""

    ended_at=$(date +%s 2>/dev/null || echo 0)
    ran_for=$((ended_at - started_at))
    log_line "a10-node exited status=$status after ${ran_for}s"

    # If it ran healthily for at least a minute, reset backoff.
    if [ "$ran_for" -ge 60 ]; then
        attempt=0
    fi

    # Exponential backoff: 5, 10, 20, 40, 80, 160, 300(cap)
    shift_n=$attempt
    if [ "$shift_n" -gt 6 ]; then shift_n=6; fi
    delay=$((5 << shift_n))
    if [ "$delay" -gt 300 ]; then delay=300; fi

    log_line "restarting in ${delay}s"
    sleep "$delay" &
    SLEEP_PID=$!
    wait "$SLEEP_PID" 2>/dev/null || true
    SLEEP_PID=""
done
