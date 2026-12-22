#!/usr/bin/env bash
# Set up the Arivien live screen (local/vision/app.py) natively on Linux:
# Python packages, AI models, MiniCPM-V runner, the alert engine, and an
# anonymous MQTT broker in Docker. Safe to run again: finished steps and
# correct downloads are skipped.
#
# Usage: ./local/setup-local.sh
# Guide: docs/local-setup.md (cleanup: docs/local-cleanup.md)

set -euo pipefail

usage() {
    sed -n '2,8p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

case "${1:-}" in
    "") ;;
    --help|-h) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
esac

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VISION="$REPO/local/vision"
RUN="$HOME/arivien-run"
VENV="$VISION/.venv"
ENGINE="$RUN/target/release/arivien-engine"
BROKER_NAME="arivien-local-mosquitto"
BROKER_IMAGE="eclipse-mosquitto:2"
ENGINE_IMAGE="arivien/engine:0.3.0"

HF="https://huggingface.co"
CLIP="$HF/Xenova/clip-vit-base-patch16/resolve/main"
MINI="$HF/openbmb/MiniCPM-V-4.7-1B-gguf/resolve/main"
LLAMA_TAG="b13368"
LLAMA_URL="https://github.com/ggml-org/llama.cpp/releases/download/$LLAMA_TAG"
LLAMA_ARCHIVE="llama-$LLAMA_TAG-bin-ubuntu-cuda-13.5-x64.tar.gz"
CUDART_ARCHIVE="cudart-llama-$LLAMA_TAG-bin-ubuntu-cuda-13.5-x64.tar.gz"

step() { printf '\n== %s\n' "$1"; }
fail() { printf '\nSTOPPED: %s\n' "$1" >&2; exit 1; }

# ---------------------------------------------------------------------------
step "Checking this PC"
[ "$(uname -s)" = "Linux" ] || fail "This script is for Linux only."
[ "$(uname -m)" = "x86_64" ] || fail "This script is for x86_64 Linux only (the runner is an x64 build)."
for cmd in python3 curl tar sha256sum docker; do
    command -v "$cmd" >/dev/null 2>&1 || fail "'$cmd' is needed. Install it, then run this script again."
done
python3 -c 'import venv' 2>/dev/null || fail "python3-venv is needed. Install it (sudo apt install python3-venv) and run this script again."
python3 -c 'import sys; raise SystemExit(0 if (3, 11) <= sys.version_info[:2] <= (3, 13) else 1)' \
    || fail "Python 3.11, 3.12 or 3.13 is needed. Found: $(python3 --version)."
docker info >/dev/null 2>&1 || fail "Docker is not running, or this user cannot use it. Start Docker (or add this user to the docker group) and run this script again."

GPU=0
if command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi >/dev/null 2>&1; then
    GPU=1
    echo "GPU: $(nvidia-smi --query-gpu=name --format=csv,noheader | head -1)"
else
    echo "No working NVIDIA GPU found. The app will run on the CPU (slow)."
fi

# Installed footprint is ~6.8 GB (.venv ~3.8 GB with CUDA libs, models ~2.1 GB,
# runner ~0.9 GB), plus temporary download/extract headroom.
NEED_MB=0
[ -d "$VENV/lib" ] || NEED_MB=$((NEED_MB + 4500))
[ -f "$VISION/models/minicpm/eyes.gguf" ] || NEED_MB=$((NEED_MB + 2500))
[ -x "$VISION/runner/llama-server" ] || NEED_MB=$((NEED_MB + 1800))
if [ "$NEED_MB" -gt 0 ]; then
    FREE_MB="$(df -Pm "$REPO" | awk 'NR==2 {print $4}')"
    [ "${FREE_MB:-0}" -ge "$NEED_MB" ] || fail "At least ${NEED_MB} MB of free disk space is needed (found ${FREE_MB:-0} MB). Free space and run this script again."
fi

# ---------------------------------------------------------------------------
step "Python packages (~3.8 GB on Linux due to NVIDIA CUDA libraries)"
if [ ! -x "$VENV/bin/python" ]; then
    echo "creating: local/vision/.venv"
    python3 -m venv "$VENV"
fi
"$VENV/bin/python" -m pip install -q --disable-pip-version-check -r "$VISION/requirements-linux.txt" \
    || fail "The Python packages did not install. Check the internet connection and run this script again."
echo "Python packages are ready."

# ---------------------------------------------------------------------------
step "AI models (about 2.2 GB the first time)"
download() {  # url, destination, sha256
    local url="$1" dest="$2" sha="$3" got
    if [ -f "$dest" ] && [ "$(sha256sum "$dest" | awk '{print $1}')" = "$sha" ]; then
        echo "already here: ${dest#"$REPO"/}"
        return 0
    fi
    mkdir -p "$(dirname "$dest")"
    echo "downloading: ${dest#"$REPO"/}"
    curl -fL --retry 3 --progress-bar -o "$dest.part" "$url" \
        || fail "Could not download ${dest##*/}. Check the internet connection and run this script again."
    got="$(sha256sum "$dest.part" | awk '{print $1}')"
    if [ "$got" != "$sha" ]; then
        rm -f "$dest.part"
        fail "${dest##*/} did not match its checksum, so it was deleted. Run this script again."
    fi
    mv -f "$dest.part" "$dest"
}

download "$HF/onnx-community/rfdetr_medium-ONNX/resolve/main/onnx/model.onnx" \
    "$VISION/models/rfdetr_m.onnx" \
    768928acf337ac86d069c9d55a929e11e563c1e1d272a3ffc9366248d66b2654
download "$CLIP/onnx/vision_model_fp16.onnx" \
    "$VISION/models/clip/vision.onnx" \
    3e261924f7d66d04f10bb131f7f212162d9ee82199544771aa2dd318bb7e2b7b
download "$CLIP/onnx/text_model_fp16.onnx" \
    "$VISION/models/clip/text.onnx" \
    9e423931894ecbfc018894006883082edf010fce63f9cba02ffb6659582d8101
download "$CLIP/tokenizer.json" \
    "$VISION/models/clip/tokenizer.json" \
    72ed5c96db5729294468543e4bc75fce14ca63f58e37300290189ba1c1e52b85
download "$MINI/MiniCPM-V-4_7-1B-Q4_K_M.gguf" \
    "$VISION/models/minicpm/model.gguf" \
    f18f594747e5317ab490cff9c06339c9cfb89acbe2f02ebc48a4e167bc23576d
download "$MINI/mmproj-model-f16.gguf" \
    "$VISION/models/minicpm/eyes.gguf" \
    fb9cc047a3cdad5317fd8433a4aeda2d22f00f02ca4bd93b34ad84165b25a900

# ---------------------------------------------------------------------------
step "MiniCPM-V runner (llama.cpp $LLAMA_TAG, CUDA 13.5 x64, about 670 MB the first time)"
mkdir -p "$VISION/runner"
if [ ! -x "$VISION/runner/llama-server" ] || [ ! -f "$VISION/runner/libggml-cuda.so" ] || [ ! -f "$VISION/runner/libcudart.so.13" ]; then
    TMP="$(mktemp -d)"
    trap 'rm -rf "$TMP"' EXIT
    for archive in "$LLAMA_ARCHIVE" "$CUDART_ARCHIVE"; do
        echo "downloading: $archive"
        curl -fL --retry 3 --progress-bar -o "$TMP/$archive" "$LLAMA_URL/$archive" \
            || fail "Could not download $archive. Check the internet connection and run this script again."
        tar -xzf "$TMP/$archive" -C "$VISION/runner" --strip-components=1 \
            || fail "Could not unpack $archive. Run this script again."
    done
    rm -rf "$TMP"
    trap - EXIT
    chmod +x "$VISION/runner"/llama-* "$VISION/runner/llama" "$VISION/runner/ggml-rpc-server" 2>/dev/null || true
    echo "runner is ready."
else
    echo "already here: local/vision/runner"
fi

# ---------------------------------------------------------------------------
step "Alert engine"
mkdir -p "$RUN/data" "$RUN/target/release"
if [ ! -x "$ENGINE" ]; then
    GOT=0
    if docker image inspect "$ENGINE_IMAGE" >/dev/null 2>&1 || docker pull "$ENGINE_IMAGE" >/dev/null 2>&1; then
        CID="$(docker create "$ENGINE_IMAGE")"
        if docker cp "$CID:/usr/local/bin/arivien-engine" "$ENGINE"; then
            chmod +x "$ENGINE"
            GOT=1
            echo "engine copied from Docker image $ENGINE_IMAGE"
        fi
        docker rm "$CID" >/dev/null 2>&1 || true
    fi
    if [ "$GOT" = 0 ] && command -v cargo >/dev/null 2>&1; then
        echo "Building the alert engine (a few minutes the first time)..."
        (cd "$REPO/engine" && CARGO_TARGET_DIR="$RUN/target" cargo build --release --locked --bin arivien-engine) \
            || fail "The alert engine did not build. The lines above say why."
        GOT=1
    fi
    [ "$GOT" = 1 ] || fail "Could not get arivien-engine. Install Rust (or pull the Docker image $ENGINE_IMAGE), then run this script again."
else
    echo "already here: ~/arivien-run/target/release/arivien-engine"
fi

# ---------------------------------------------------------------------------
step "Broker and engine config"
python3 - "$VISION/engine.yml" "$RUN/arivien.local.yml" "$RUN/data/vision.db" <<'PY'
import pathlib, sys
src, dst, db = sys.argv[1:]
text = pathlib.Path(src).read_text(encoding="utf-8")
pathlib.Path(dst).write_text(text.replace("__DB__", db), encoding="utf-8")
PY
printf 'listener 1883 0.0.0.0\nallow_anonymous true\npersistence false\n' > "$RUN/mosquitto.conf"
"$ENGINE" --config "$RUN/arivien.local.yml" --check \
    || fail "The generated engine config is not valid. Check local/vision/engine.yml."

if docker container inspect "$BROKER_NAME" >/dev/null 2>&1; then
    docker start "$BROKER_NAME" >/dev/null
else
    docker run -d --name "$BROKER_NAME" --restart unless-stopped \
        -p 127.0.0.1:1883:1883 \
        -v "$RUN/mosquitto.conf:/mosquitto/config/mosquitto.conf:ro" \
        "$BROKER_IMAGE" >/dev/null
fi
echo "broker $BROKER_NAME is running on 127.0.0.1:1883"

# The Docker Compose stack has its own engine on port 8080. It blocks the local one.
COMPOSE_ENGINE="$(docker ps --filter "label=com.docker.compose.service=arivien" --format '{{.Names}}' | head -n 1 || true)"
if [ -n "$COMPOSE_ENGINE" ]; then
    echo
    echo "NOTE: the Docker Compose engine ($COMPOSE_ENGINE) is running."
    echo "      It uses port 8080 and needs a login. Stop it before you start the local engine:"
    echo "      docker compose stop arivien"
fi

# ---------------------------------------------------------------------------
step "Setup complete"
if [ "$GPU" = 1 ]; then
    echo "Start the alert engine in the background:"
    echo "  $ENGINE --config $RUN/arivien.local.yml --host 127.0.0.1 --port 8080 > /tmp/arivien-engine.log 2>&1 &"
    echo
    echo "Start the live screen (keep this terminal open):"
    echo "  cd $VISION && ./start.sh"
else
    echo "No NVIDIA GPU was found. Start the engine the same way, then start the live screen with CPU mode:"
    echo "  $ENGINE --config $RUN/arivien.local.yml --host 127.0.0.1 --port 8080 > /tmp/arivien-engine.log 2>&1 &"
    echo "  cd $VISION && ./start.sh --cpu"
fi
echo
echo "Then open http://localhost:8090 in your browser."
echo "See docs/local-setup.md for stop, restart, rule changes and troubleshooting."
