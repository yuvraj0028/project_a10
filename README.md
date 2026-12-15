# Project A10 — `a10-node`

**Rust-powered personal AI automation node for an Android (Termux) device.**

Project A10 turns an old Android phone (developed and tested on a Samsung
Galaxy A10s: octa-core, 2–3 GB RAM) into a lightweight, always-on personal
automation server. A single Rust binary runs scheduled monitoring workers,
persists deduplicated events in SQLite, optionally enriches them with Groq
AI summaries, and delivers alerts plus remote control through a Telegram bot.

> Don't waste hardware. Repurpose it into infrastructure.

## Features

| Worker | What it does | Default interval |
|---|---|---|
| **RSS** | Polls configured feeds (RSS/Atom/JSON), detects new articles; optional keyword include/exclude gate (preset-friendly: arXiv/HN/Reddit feeds) | 60 min |
| **GitHub** | Watches releases of configured repositories; optional issues, PRs and CI check-runs | 30 min |
| **Jobs** | Finds new postings from official public APIs (RemoteOK, Arbeitnow, Remotive) with keyword/exclude/location filters and 0–100 skill-match scoring | 60 min |
| **Health** | DB + network probes, memory (`/proc/meminfo`), battery (Termux:API/sysfs); alerts only on state transitions | 5 min |
| **Sentinel** (opt-in) | Home witness: power-cut/restore alerts + battery-health coach, ISP/router outage diary, unknown-LAN-device alerts (`/proc/net/arp`), optional local smoke-alarm tone detection | 1 min |
| **Reminders** | `/remind …` (also by voice note) stored in SQLite, delivered when due | 1 min |
| **Digest / Weekly** (opt-in) | Automatic morning digest at `DIGEST_HOUR_LOCAL` (optional spoken briefing on home Wi-Fi) and a weekly report (events, AI spend, power/ISP/noise/money stats) | 1–5 min tick |
| **Weather** (opt-in) | Open-Meteo forecast + air quality near home (rain/AQI alerts), snapshot reused by the dashboard | 6 h |
| **Registries** (opt-in) | crates.io + npm new-version watcher | 6 h |
| **Calendar** (opt-in) | Private ICS feed → upcoming-event alerts (next 7 days) | 30 min |
| **Uptime / Certs / WebWatch** (opt-in) | External URL probes with transition alerts; TLS expiry at 30/7/1 days (via `openssl`); generic website-change watcher | 5 min – 1 day |
| **Inbox** (opt-in) | Watches `~/storage/downloads`: new text/PDF/image files are excerpted/summarized to Telegram | 5 min |
| **SMS + Money** (opt-in) | Forwards SMS previews (OTPs redacted by default); parses bank/UPI SMS into a local ₹ ledger — `/spend`, recurring-debit and subscription-renewal alerts | 5 min |
| **Location** (opt-in) | Geofence: left-home / arrived-home transitions; first fix seeds home coordinates for Weather/Sky | 15 min |
| **Sky** (opt-in) | ISS overhead passes + USGS earthquakes near home | 5 min |
| **Plant** (opt-in) | Daily camera snapshot; Monday ffmpeg growth collage sent as a Telegram photo | 1 h tick |
| **Noise diary** (opt-in) | Hourly 2 s mic loudness samples (audio never retained), loud-noise alerts, stats in the weekly report | 1 h |

Plus: **Wake-on-LAN** (`/wake <name>`), **feedback learning** (`/mute`/`/pin`
rules persisted in SQLite and applied in the event pipeline), **event
clustering** in digests/reports, a read-only **ambient dashboard**
(`ENABLE_DASHBOARD`, localhost by default), and optional **torch/vibrate**
signals for critical alerts. Hardware workers degrade silently when
Termux:API commands/permissions are absent — the node still runs anywhere.

Cross-cutting behaviour:

- **Event pipeline** — validate → dedupe (`content_hash`) → persist → optional AI → notify. Duplicates never re-alert or re-spend AI tokens, even across restarts.
- **Rule-gated AI** — Groq is called only for events worth analyzing (e.g. articles with enough body, non-low priority releases/jobs). Output is structured (`Category` / `Relevance` / `Summary`); relevance can adjust priority. Any AI failure falls back to the plain notification. Token usage is recorded (`/cost`).
- **Telegram control plane** — long-polling (no public inbound port on the phone), authorized-user guard (numeric IDs and/or usernames), notification dispatcher with persisted retry. Beyond text commands it accepts **voice notes** (Whisper → command interpretation), **photos** (vision extraction → reminders), and **text documents** (summarized). It also has a **plain-English chatbot** (`/chat`, or just ask without a slash — by text or voice): tool-calling over the node's own data (events search, status, reminders, spend, LAN, weather), file Q&A over your downloads/notes/photos folders (path-confined, PDF via pdftotext), and actions (create reminders, pause/resume, mute/pin, Wake-on-LAN, camera snapshot), with per-chat conversation history. Needs a tool-capable chat model (`GROQ_CHAT_MODEL=openai/gpt-oss-20b`).
- **Reliability** — scheduler overlap guard + exponential backoff, restart-safe cursors (`worker_state`), startup recovery (stale-state reset, pending-notification replay, SQLite integrity check), retention pruning, online DB backups.
- **Supervision** — `scripts/run-a10.sh` restarts the node with backoff; a Termux:Boot hook starts it after reboot. Android can kill Termux at any time, so the design assumes the process *will* die and must recover cleanly.

## Architecture

```text
                    INTERNET
                       |
                Samsung A10s (Termux)
                       |
                 Rust binary (Tokio)
                       |
        +--------+--------+--------+--------+
        | RSS    | GitHub | Jobs   | Health |   workers (configurable intervals)
        +---+----+---+----+---+----+---+----+
            |        |        |        |
            +--------+--------+--------+
                     |  events (dedupe by content_hash)
                     v
              SQLite (WAL) ──► rule-gated ──► Groq API (optional)
                     |        AI summary / category / relevance
                     v
              Notification queue ──► Telegram Bot API ──► you
```

## Quick start (desktop / dev)

```bash
# 1) Configure
cp .env.example .env
# edit .env — see Configuration below

# 2) Run
cargo run

# or build the release binary (≈8.5 MiB stripped)
cargo build --release
```

> **First-run note:** on the first tick the node processes up to
> `RSS_MAX_ITEMS_PER_FEED` (default 20), `GITHUB_MAX_RELEASES_PER_POLL`
> (default 5) and `JOB_MAX_PER_POLL` (default 10/source) newest items — each
> new item triggers a notification and possibly a Groq call. Set the caps
> low (e.g. `3` / `2` / `3`) for a gentle first test. Later ticks only alert
> on genuinely new items.

## Deployment on Android (Termux)

```bash
pkg update
pkg install -y rust git openssh sqlite termux-api

git clone <this-repo> ~/project_a10
cd ~/project_a10
cp .env.example .env      # fill in real values (see below)

cargo build --release     # on-device build is slow; alternatively cross-build
                          # on a PC and copy the binary to target/release/

# Supervision + autostart after reboot (install the Termux:Boot app, open it once):
mkdir -p ~/.termux/boot
cp scripts/termux-boot-a10.sh ~/.termux/boot/a10-node
chmod +x ~/.termux/boot/a10-node

./scripts/run-a10.sh      # start now; stop with Ctrl+C
```

Important Android notes:

- **Disable Battery Optimization for Termux** (Settings → Apps → Termux → Battery → Unrestricted), otherwise Android kills the node aggressively.
- Keep the device on charger with any battery-protection limit enabled, ventilated. Optional wakelock: `A10_WAKE_LOCK=1 ./scripts/run-a10.sh` (drains battery; not a guarantee against kills).
- The Termux:**API app** (plus the `termux-api` package) enables battery readings in the health worker / `/status`.
- Remote admin via SSH: `pkg install openssh && passwd && sshd` (port **8022**), then `ssh -p 8022 <user>@<phone-ip>` from your PC.

## Configuration

All configuration is via environment variables / `.env` (see `.env.example`
for the annotated list). Essentials:

| Variable | Purpose |
|---|---|
| `TELEGRAM_BOT_TOKEN`, `TELEGRAM_AUTHORIZED_USERS` | Telegram bot; comma-separated numeric IDs and/or `@username`s. Numeric IDs make push delivery work right after a restart — username-only auth needs one `/start` per session to register the chat. |
| `GROQ_API_KEY`, `GROQ_MODEL`, `GROQ_TIMEOUT_SECONDS`, `GROQ_MAX_TOKENS` | Groq inference. Model is configurable — provider catalogues change; default is the small/fast `allam-2-7b` (larger options like `openai/gpt-oss-20b` trade speed/quotas for quality). Set `ENABLE_AI=false` to disable AI entirely. |
| `GROQ_MIN_INTERVAL_MS`, `GROQ_MAX_CALLS_PER_TICK`, `GROQ_MAX_CALLS_PER_DAY` | AI pacing + budgets (defaults 15000 ms ≈ 4/min, 5/tick, 100/day; `0` = unlimited). Beyond budget, events are stored/notified without AI instead of spending tokens or hitting rate limits. |
| `RSS_FEEDS`, `RSS_MAX_ITEMS_PER_FEED` | RSS sources and per-feed cap |
| `GITHUB_REPOS`, `GITHUB_TOKEN` (optional), `GITHUB_MAX_RELEASES_PER_POLL` | `owner/repo` list; token raises rate limits |
| `JOB_SOURCES`, `JOB_KEYWORDS`, `JOB_EXCLUDE_KEYWORDS`, `JOB_LOCATIONS`, `JOB_MAX_PER_POLL` | Jobs sources (subset of `remoteok,arbeitnow,remotive`) and filters. Example for early-career backend roles: keywords `backend,rust,golang,...`, excludes `staff,senior,principal,lead,intern` |
| `ENABLE_GITHUB/RSS/JOBS/HEALTH`, `INTERVAL_*_SECONDS` | Worker toggles and schedules |
| Automation backlog flags (`ENABLE_SENTINEL`, `ENABLE_DIGEST`, `ENABLE_WEATHER`, `ENABLE_SMS`, …) + `LOCAL_UTC_OFFSET_MINUTES`, `HOME_LATITUDE/LONGITUDE`, `HOME_WIFI_SSID`, `ROUTER_IP`, `WOL_TARGETS`, `GROQ_WHISPER_MODEL`, `GROQ_VISION_MODEL` | Opt-in workers (most default off), local-time scheduling, home context, wake targets, voice/vision models — see `.env.example` for the annotated list |
| `A10_DB_PATH` (default `data/a10.db`), `A10_RETENTION_DAYS` (default 90), `A10_LOG_LEVEL`, `A10_HTTP_TIMEOUT_SECONDS` | Storage, retention pruning, logging, HTTP timeouts |

## Telegram commands

| Command | Function |
|---|---|
| `/start`, `/help` | Initialize / list commands |
| `/status` | Node + worker status and latest health snapshot |
| `/agents` | Per-worker enabled/status/interval/last-run |
| `/digest` | Latest recorded events |
| `/weekly` | Weekly report preview (events, AI, power/ISP/noise/money) |
| `/cost` | AI usage totals (calls, tokens, last model) |
| `/chat <question>` (or just ask in plain English) | Chatbot with function calling: answers from live node data + your files, can act (reminders, pause/resume, wake, snapshot) |
| `/remind 30m <text>`, `/remind tomorrow 9am <text>` | Set a reminder (also: `in 45 minutes…`, explicit dates) |
| `/reminders`, `/cancelreminder <id>` | List / cancel reminders |
| `/mute <keyword\|source:name>`, `/pin …` (+ `/unmute`, `/unpin`, `/mutes`, `/pins`) | Feedback learning: silence or boost matching alerts |
| `/wake <name>` | Wake-on-LAN a configured target |
| `/lan`, `/power`, `/spend` | LAN devices, power/ISP history (7d), SMS money ledger (7d/30d + recurring) |
| `/record start`, `/record stop` | Record microphone audio → Whisper transcript + AI summary (audio deleted after) |
| `/snapshot` | Capture a camera snapshot now |
| `/live start [secs]`, `/live stop` | Pseudo-live camera feed in-chat (one photo message edited with fresh frames every 3–30s); browser MJPEG alternative at dashboard `/stream`. Needs camera permission + unlocked screen |
| 🎙️ voice note / 📸 photo | Voice: transcribed + interpreted as a command ("pause jobs", "remind me tomorrow 9am…"). Photo: text/tasks extracted (needs `GROQ_VISION_MODEL`); task lines become tomorrow-09:00 reminders |
| `/pause <name>`, `/resume <name>` | Pause/resume a worker (persisted) |

Commands from non-authorized users are rejected.

## Operations

- **Logs:** `logs/a10.log` (node + supervisor, rotated at 10 MiB), `logs/boot.log` (boot hook).
- **Backup:** `./scripts/backup-db.sh` — online SQLite backup with integrity check, keeps the newest 7 in `data/backups/`.
- **Retention:** at startup, events/notifications(except pending)/execution logs older than `A10_RETENTION_DAYS` are pruned; `ai_usage` is kept for cost accounting.
- **Stop:** `Ctrl+C` in the supervisor terminal, or `kill $(cat logs/a10.pid)`.

## Project layout

```text
.
├── Cargo.toml
├── .env.example              # copy to .env (never commit .env)
├── migrations/               # SQLite schema migrations
├── scripts/
│   ├── run-a10.sh            # supervisor (restart loop, rotation, pidfile)
│   ├── termux-boot-a10.sh    # Termux:Boot autostart hook
│   └── backup-db.sh          # integrity-checked online backups
└── src/
    ├── main.rs               # entry point: config, tracing, DB, engine
    ├── config.rs             # env config (incl. Telegram auth parsing)
    ├── engine.rs             # lifecycle, Telegram loops, command handling
    ├── scheduler.rs          # per-worker intervals, overlap guard, backoff
    ├── agents/               # rss, github, jobs, health + sentinel, reminders, digest,
    │                         #   weather, registries, calendar, uptime, certs, webwatch,
    │                         #   inbox, sms, location, sky, plant, noise
    ├── device.rs             # Termux:API helpers (battery/wifi/location/camera/mic/TTS/torch…) + pure parsers
    ├── dashboard.rs          # optional read-only ambient status page
    ├── timeutil.rs           # fixed-offset local-time scheduling
    ├── ai/                   # AIProvider trait + Groq implementation
    ├── events/               # event processor (dedupe → gated AI → notify)
    ├── models/               # Event / Priority / AgentInfo
    ├── notifications/        # Telegram Bot API client (polling + send)
    ├── storage/              # SQLite pool + repositories
    └── monitoring/           # health snapshot types
```

## Development

```bash
cargo test        # unit tests: parsers, filters, AI gating/output, pruning
cargo run         # dev run (uses ./.env if present)
```

Design rules worth knowing:

- Workers are small and stateless; cursors live in SQLite (`worker_state`), dedupe in `events.content_hash` — restarts are always safe.
- AI is an enhancement, never a dependency: every path falls back to plain notifications.
- External sources must be official APIs/feeds — no scraping protected sites; respect rate limits and source terms.
- Dependencies stay lightweight and feature-minimal (rustls-only HTTPS, WAL SQLite, bounded payloads/queues) for 2 GB-class hardware.

## Security

- Secrets live only in `.env` (gitignored); never commit tokens/keys or the database.
- Telegram commands require an allowlisted user ID/username; the bot exposes no inbound ports (outbound long-polling only).
- HTTPS everywhere, explicit timeouts, capped response sizes, rate-limit awareness.
- Administer the phone over SSH on a private network (or VPN/Tailscale) — don't expose it to the public internet.

## License

MIT — see [LICENSE](LICENSE).
