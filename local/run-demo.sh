#!/usr/bin/env bash
# Runs broker + engine + simulator inside WSL (no Docker, no cameras).
# Ctrl+C stops everything. With "vision" as the argument, the simulator is
# left out and local/vision/engine.yml is used (run local/vision/app.py alongside).
set -euo pipefail
MODE="${1:-demo}"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUN="$HOME/arivien-run"
export CARGO_TARGET_DIR="$RUN/target"
mkdir -p "$RUN/data"

(cd "$REPO/engine" && "$HOME/.cargo/bin/cargo" build --release --locked)

# Same config as the project, pointed at this machine instead of Docker hosts.
if [ "$MODE" = vision ]; then
  sed "s#__DB__#$RUN/data/vision.db#" "$REPO/local/vision/engine.yml" > "$RUN/arivien.local.yml"
else
  sed -e "s#^database: .*#database: $RUN/data/arivien.db#" \
      -e 's#^  host: mosquitto#  host: 127.0.0.1#' \
      "$REPO/config/arivien.yml" > "$RUN/arivien.local.yml"
fi
printf 'listener 1883 127.0.0.1\nallow_anonymous true\npersistence false\n' > "$RUN/mosquitto.conf"

trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
trap 'exit 0' INT TERM HUP

LD_LIBRARY_PATH="$(find "$RUN/broker" -name '*.so*' -printf '%h\n' | sort -u | paste -sd:)" \
  "$RUN/broker/usr/sbin/mosquitto" -c "$RUN/mosquitto.conf" &
sleep 1
"$CARGO_TARGET_DIR/release/arivien-engine" --config "$RUN/arivien.local.yml" --host 127.0.0.1 --port 8080 &
sleep 1
if [ "$MODE" != vision ]; then
  "$CARGO_TARGET_DIR/release/arivien-simulate" --host 127.0.0.1 --loop &
fi
echo "Dashboard: http://localhost:8080"
wait -n
echo "One of the processes stopped; shutting down." >&2
exit 1
