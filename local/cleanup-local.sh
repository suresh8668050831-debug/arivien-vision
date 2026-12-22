#!/usr/bin/env bash
# Remove what local/setup-local.sh and the local live screen create.
#
# Default:
#   - stops the local live screen, MiniCPM-V runner and alert engine
#   - removes the anonymous broker container arivien-local-mosquitto
#   - removes ~/arivien-run (engine binary, engine config, alert database)
#
# --all also removes the Python venv, AI models, llama.cpp runner and the
# live-screen data (memory.db, sightings, snapshots, cameras.json, logs).
#
# Usage: ./local/cleanup-local.sh [--all] [--yes]
# Guide: docs/local-cleanup.md

set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VISION="$REPO/local/vision"
RUN="$HOME/arivien-run"
BROKER_NAME="arivien-local-mosquitto"
BROKER_IMAGE="eclipse-mosquitto:2"
ENGINE_IMAGE="arivien/engine:0.3.0"
ALL=0
YES=0

step() { printf '\n== %s\n' "$1"; }
usage() {
    sed -n '2,14p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --all) ALL=1; shift ;;
        --yes|-y) YES=1; shift ;;
        --help|-h) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

[ "$(uname -s)" = "Linux" ] || { echo "STOPPED: This script is for Linux only." >&2; exit 1; }
[ -n "$VISION" ] && [ -d "$VISION" ] || { echo "STOPPED: cannot find $VISION." >&2; exit 1; }

# ---------------------------------------------------------------------------
# Build the removal list and ask before anything changes.
step "This cleanup will remove"
TARGETS=()
[ -e "$RUN" ] && TARGETS+=("$RUN")
if [ "$ALL" = 1 ]; then
    for p in "$VISION/.venv" "$VISION/models" "$VISION/runner" "$VISION/memory.db" \
             "$VISION/sightings" "$VISION/snapshots" "$VISION/cameras.json" \
             "$VISION/minicpm.log" "$VISION/__pycache__"; do
        [ -e "$p" ] && TARGETS+=("$p")
    done
fi

for p in "${TARGETS[@]}"; do
    echo "  $p"
done
if command -v docker >/dev/null 2>&1 && docker container inspect "$BROKER_NAME" >/dev/null 2>&1; then
    echo "  Docker container $BROKER_NAME"
else
    echo "  (Docker container $BROKER_NAME: not found)"
fi
echo "  Local processes: live screen, MiniCPM-V runner, alert engine"
echo
echo "Docker images, the Docker Compose stack, rules in local/vision/engine.yml and all source files stay."

if [ "${#TARGETS[@]}" -eq 0 ] && ! (command -v docker >/dev/null 2>&1 && docker container inspect "$BROKER_NAME" >/dev/null 2>&1); then
    echo
    echo "Nothing on disk to remove."
fi

if [ "$YES" != 1 ]; then
    ans=""
    read -r -p $'\nRemove these? Type y to continue: ' ans || ans=""
    case "$ans" in
        y|Y|yes|YES) ;;
        *) echo "Nothing was removed."; exit 0 ;;
    esac
fi

# ---------------------------------------------------------------------------
step "Stopping local processes"
stop_proc() {  # pattern, label
    local pattern="$1" label="$2" i
    local -a pids=()
    mapfile -t pids < <(pgrep -f -- "$pattern" 2>/dev/null || true)
    if [ "${#pids[@]}" -eq 0 ]; then
        echo "$label: not running"
        return 0
    fi
    echo "stopping $label"
    kill "${pids[@]}" 2>/dev/null || true
    for i in 1 2 3 4 5 6 7 8 9 10; do
        pgrep -f -- "$pattern" >/dev/null 2>&1 || return 0
        sleep 0.5
    done
    kill -9 "${pids[@]}" 2>/dev/null || true
}

stop_proc "app.py --home $VISION" "live screen"
stop_proc "$VISION/runner/llama-server" "MiniCPM-V runner"
stop_proc "arivien-engine --config $RUN/arivien.local.yml" "alert engine"

# ---------------------------------------------------------------------------
step "Removing broker container and files"
if command -v docker >/dev/null 2>&1 && docker container inspect "$BROKER_NAME" >/dev/null 2>&1; then
    docker rm -f -v "$BROKER_NAME" >/dev/null
    echo "removed: Docker container $BROKER_NAME"
else
    echo "broker container: not found"
fi

for p in "${TARGETS[@]}"; do
    rm -rf -- "$p"
    echo "removed: $p"
done

# ---------------------------------------------------------------------------
step "Cleanup complete"
echo "Kept: Docker images ($BROKER_IMAGE, $ENGINE_IMAGE), the Docker Compose stack,"
echo "      local/vision/engine.yml and all source files."
echo "To set up again, run ./local/setup-local.sh (see docs/local-setup.md)."
