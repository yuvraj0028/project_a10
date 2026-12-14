#!/data/data/com.termux/files/usr/bin/sh
# Termux:Boot starter for Project A10.
#
# Install (on the phone, inside Termux):
#   pkg install termux-api   # optional, for battery readings; needs the Termux:API app too
#   # install the Termux:Boot app from F-Droid/Play, open it once, grant permissions
#   mkdir -p ~/.termux/boot
#   cp scripts/termux-boot-a10.sh ~/.termux/boot/a10-node
#   chmod +x ~/.termux/boot/a10-node
#
# The node then starts automatically after reboot via scripts/run-a10.sh
# (which itself restarts a10-node if Android/the app kills it).
# Override the project location with A10_PROJECT_DIR if needed.
export PATH="/data/data/com.termux/files/usr/bin:$PATH"

PROJECT_DIR="${A10_PROJECT_DIR:-$HOME/project_a10}"

cd "$PROJECT_DIR" 2>/dev/null || exit 0
mkdir -p logs

# Avoid double-start if the supervisor is already running.
if [ -f logs/a10.pid ] && kill -0 "$(cat logs/a10.pid 2>/dev/null)" 2>/dev/null; then
    exit 0
fi

nohup ./scripts/run-a10.sh >> logs/boot.log 2>&1 &
exit 0
