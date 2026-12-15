-- Automation backlog (Tier S/A/B): reminders, feedback rules, LAN devices,
-- sensor samples, SMS money ledger, inbox seen-files.

CREATE TABLE IF NOT EXISTS reminders (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    text TEXT NOT NULL,
    due_at TEXT NOT NULL, -- RFC3339 UTC (%Y-%m-%dT%H:%M:%SZ)
    status TEXT NOT NULL DEFAULT 'pending', -- pending|done|cancelled
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS idx_reminders_status_due ON reminders(status, due_at);

CREATE TABLE IF NOT EXISTS feedback_rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL, -- mute|pin
    match_type TEXT NOT NULL, -- keyword|source
    pattern TEXT NOT NULL, -- normalized lowercase
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE(kind, match_type, pattern)
);

CREATE TABLE IF NOT EXISTS lan_devices (
    mac TEXT PRIMARY KEY,
    ip TEXT NOT NULL,
    first_seen TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_seen TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS sensor_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL, -- power_cut|power_restored|isp_down|isp_up|noise_db|battery_percent|memory_percent
    value REAL,
    meta TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS idx_sensor_samples_kind_created ON sensor_samples(kind, created_at DESC);

CREATE TABLE IF NOT EXISTS transactions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sms_hash TEXT NOT NULL UNIQUE,
    amount REAL NOT NULL,
    direction TEXT NOT NULL, -- debit|credit
    merchant TEXT,
    balance REAL,
    sender TEXT,
    raw TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS idx_transactions_created ON transactions(created_at DESC);

CREATE TABLE IF NOT EXISTS inbox_files (
    content_hash TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
