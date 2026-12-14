#!/usr/bin/env sh
# Online SQLite backup for Project A10 (safe while the node is running).
#
# Usage:
#   ./scripts/backup-db.sh
#
# Environment:
#   A10_DB_PATH     source DB (default: data/a10.db, relative to project root)
#   A10_BACKUP_DIR  destination dir (default: data/backups)
#   A10_BACKUP_KEEP number of backups to keep (default: 7)
set -eu

PROJECT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$PROJECT_DIR"

DB="${A10_DB_PATH:-data/a10.db}"
BACKUP_DIR="${A10_BACKUP_DIR:-data/backups}"
KEEP="${A10_BACKUP_KEEP:-7}"

case "$DB" in
    /*) ;;
    *) DB="$PROJECT_DIR/$DB" ;;
esac
case "$BACKUP_DIR" in
    /*) ;;
    *) BACKUP_DIR="$PROJECT_DIR/$BACKUP_DIR" ;;
esac

if ! command -v sqlite3 >/dev/null 2>&1; then
    echo "[backup-db] sqlite3 not found; install it: pkg install sqlite" >&2
    exit 1
fi
if [ ! -f "$DB" ]; then
    echo "[backup-db] database not found: $DB" >&2
    exit 1
fi

mkdir -p "$BACKUP_DIR"
ts=$(date '+%Y%m%d-%H%M%S' 2>/dev/null || echo manual)
OUT="$BACKUP_DIR/a10-$ts.db"

# .backup uses SQLite's online backup API: consistent even with WAL + live writers.
sqlite3 "$DB" ".backup '$OUT'"

check=$(sqlite3 "$OUT" "PRAGMA integrity_check;" 2>/dev/null || echo "?")
if [ "$check" != "ok" ]; then
    echo "[backup-db] WARNING: integrity_check on backup returned: $check" >&2
    exit 1
fi
echo "[backup-db] backup written: $OUT ($(wc -c < "$OUT" | tr -d ' ') bytes, integrity ok)"

# Rotate: keep newest KEEP backups.
count=$(ls -1 "$BACKUP_DIR"/a10-*.db 2>/dev/null | wc -l | tr -d ' ')
if [ "$count" -gt "$KEEP" ]; then
    excess=$((count - KEEP))
    ls -1t "$BACKUP_DIR"/a10-*.db | tail -n "$excess" | while IFS= read -r old; do
        rm -f "$old"
        echo "[backup-db] rotated out: $old"
    done
fi
