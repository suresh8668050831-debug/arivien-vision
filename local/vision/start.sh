#!/usr/bin/env bash
# Start Arivien Vision on Linux
# Usage: ./start.sh [--port 8090] [--home /path/to/home] [--cpu]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOME_DIR="${SCRIPT_DIR}"
PORT=8090
CPU_FLAG=""

while [[ $# -gt 0 ]]; do
    case $1 in
        --home) HOME_DIR="$2"; shift 2 ;;
        --port) PORT="$2"; shift 2 ;;
        --cpu) CPU_FLAG="--cpu"; shift ;;
        *) echo "Unknown option: $1"; exit 1 ;;
    esac
done

NVIDIA_LIBS="$(find "${SCRIPT_DIR}/.venv" -type d -name lib -path "*nvidia*" 2>/dev/null | tr '\n' ':')"
export LD_LIBRARY_PATH="${SCRIPT_DIR}/runner:${NVIDIA_LIBS}${LD_LIBRARY_PATH:-}"
cd "${SCRIPT_DIR}"
source .venv/bin/activate
exec python3 app.py --home "${HOME_DIR}" --port "${PORT}" ${CPU_FLAG}