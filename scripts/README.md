# Supervision scripts (Android / Termux)

Android can kill Termux and its processes at any time. The Rust binary cannot
survive its own process being killed, so supervision lives outside the app:
a small shell supervisor restarts the node with backoff, and a Termux:Boot
hook starts the supervisor after reboot.

## Files

- `run-a10.sh` — supervisor loop: single-instance pidfile (`logs/a10.pid`),
  log rotation at 10 MiB (`logs/a10.log` → `logs/a10.log.1`), exponential
  restart backoff (5s → 300s cap, reset after a ≥60s healthy run), clean
  SIGINT/SIGTERM forwarding to the node. Optional wakelock via `A10_WAKE_LOCK=1`.
- `termux-boot-a10.sh` — copy to `~/.termux/boot/a10-node` (see header) so the
  supervisor starts at boot.
- `backup-db.sh` — online SQLite backup (`sqlite3 .backup`, integrity-checked)
  to `data/backups/`, keeping the newest 7. Run manually or from cron/Termux.
  Requires `pkg install sqlite`.

## Manual start (no boot hook)

```sh
cd ~/project_a10
cargo build --release
./scripts/run-a10.sh
```

Stop with `Ctrl+C` (or `kill $(cat logs/a10.pid)`).

## Notes

- Build the binary first (`cargo build --release` on-device, or copy a
  cross-compiled binary to `target/release/a10-node`); the supervisor looks
  for release, then debug, builds automatically (`A10_BIN` overrides).
- Disable Battery Optimization for Termux in Android Settings, otherwise
  Android will kill the node aggressively regardless of supervision.
- A wakelock (`A10_WAKE_LOCK=1`) only reduces doze-related kills while
  plugged in; it does not guarantee survival and drains battery. Prefer
  keeping the device on charger with battery-protection limits enabled.
- Logs: `logs/a10.log` (node + supervisor), `logs/boot.log` (boot hook).
