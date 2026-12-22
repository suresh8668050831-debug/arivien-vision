# Local Linux setup guide (live screen + alert engine)

This guide sets up the Arivien live screen (`local/vision/app.py`) natively on
a Linux PC. It runs the AI models on the PC and the alert engine as a local
program. It does not use the Docker Compose stack for the live screen.

For the Windows + WSL setup, see [local/vision/README.md](../local/vision/README.md).
For the full Docker Compose + Frigate stack, see [README.md](../README.md).

## What you get

| Part | Where | Purpose |
|---|---|---|
| Live screen | `local/vision/app.py` on port 8090 | Webcam / CCTV view, test photos, teach, questions |
| RF-DETR medium | `local/vision/models/rfdetr_m.onnx` | Finds people, animals, vehicles and objects |
| CLIP ViT-B/16 | `local/vision/models/clip/` | Search in words, bird types, taught things |
| MiniCPM-V 1B | `local/vision/models/minicpm/` | Alert descriptions and answers about a picture |
| llama.cpp runner | `local/vision/runner/llama-server` | Runs MiniCPM-V (uses the GPU) |
| MQTT broker | Docker container `arivien-local-mosquitto` on `127.0.0.1:1883` | Carries messages from the app to the engine |
| Alert engine | `~/arivien-run/target/release/arivien-engine` on `127.0.0.1:8080` | Alert rules, tower light, alert log |

The alert rules use RF-DETR only. They never use MiniCPM-V.

## Requirements

- Linux x86_64 (tested on Ubuntu 24.04, Python 3.12).
- Python 3.11, 3.12 or 3.13, with the `venv` module (`sudo apt install python3-venv`).
- `curl`, `tar`, and `sha256sum`.
- Docker, usable by your user (`docker info` must work without `sudo`).
- NVIDIA graphics card with a driver that supports CUDA 13 (tested on RTX 4060 Ti).
  Without one the app runs on the CPU with `--cpu`, but it is slow.
- A webcam or RTSP camera.
- At least 9 GB of free disk space for the first setup (the installed footprint
  is ~6.8 GB, plus temporary download/extract headroom).
- Internet access during setup only.

## Quick start

Run these commands from the project folder (`~/arivien-vision`):

```bash
# 1. Setup (first time only; safe to run again)
./local/setup-local.sh

# 2. Start the alert engine in the background
~/arivien-run/target/release/arivien-engine \
  --config ~/arivien-run/arivien.local.yml \
  --host 127.0.0.1 --port 8080 > /tmp/arivien-engine.log 2>&1 &

# 3. Start the live screen (keep this terminal open)
cd local/vision && ./start.sh
```

Open `http://localhost:8090` in your browser.

Check that the engine is connected:

```bash
curl -s http://127.0.0.1:8080/api/status | head -c 120; echo
curl -s http://127.0.0.1:8090/api/state | python3 -c 'import json,sys; d=json.load(sys.stdin); print({k: d.get(k) for k in ("engine", "device")})'
```

In the live-screen output, look for `'engine': True` and `'device': 'GPU'`.
The webcam starts as a restricted area, so an alert when you appear is correct.

> Do not run `docker compose up arivien` or `local/setup-engine.sh` for this
> setup. The Compose engine needs port 8080 and a dashboard login. If it was
> started before, stop it once with `docker compose stop arivien`.

## What the setup script does

`local/setup-local.sh` is safe to run again. It skips finished steps and files
whose checksum is correct.

1. Checks Linux, Python, `curl`, `tar`, `sha256sum`, Docker, the GPU, and free
   disk space (scales required space based on what still needs to be installed).
2. Creates `local/vision/.venv` and installs `local/vision/requirements-linux.txt`
   (ONNX Runtime GPU, OpenCV, Flask and the NVIDIA CUDA libraries — about 3.8 GB).
3. Downloads the AI models to `local/vision/models/` and checks every SHA-256
   checksum (about 2.1 GB).
4. Downloads the llama.cpp `b13368` CUDA 13.5 x64 runner and its CUDA runtime
   libraries to `local/vision/runner/` (about 0.9 GB unpacked; ~670 MB download).
5. Gets `arivien-engine` into `~/arivien-run/target/release/`:
   copies it from the Docker image `arivien/engine:0.3.0` (or pulls the image),
   or builds it with `cargo` if Rust is installed.
6. Writes `~/arivien-run/arivien.local.yml` from `local/vision/engine.yml`
   (this points the database at `~/arivien-run/data/vision.db`) and checks it
   with `arivien-engine --check`.
7. Creates the anonymous Docker broker `arivien-local-mosquitto` (if missing) and
   starts it on `127.0.0.1:1883`. Its config is `~/arivien-run/mosquitto.conf`.
8. Warns if a Docker Compose `arivien` engine container is running on port 8080.

If the script stops with `STOPPED: ...`, fix the cause it prints and run it again.

## Everyday commands

### Start the broker (after a reboot)

The broker has restart policy `unless-stopped`, so Docker starts it on boot.

```bash
docker start arivien-local-mosquitto
```

### Start the engine

```bash
~/arivien-run/target/release/arivien-engine \
  --config ~/arivien-run/arivien.local.yml \
  --host 127.0.0.1 --port 8080 > /tmp/arivien-engine.log 2>&1 &
```

### Start the live screen

```bash
cd ~/arivien-vision/local/vision && ./start.sh
```

Add `--cpu` if there is no GPU, `--port 9000` to use another port, or
`--home /path/to/data` to store cameras, memories and snapshots elsewhere.

### Check logs

```bash
tail -30 /tmp/arivien-engine.log      # alert engine
tail -30 /tmp/vision-app.log          # live screen (if you started it with > /tmp/vision-app.log)
tail -20 ~/arivien-vision/local/vision/minicpm.log   # MiniCPM-V runner
```

### Stop everything

Press `Ctrl+C` in the live-screen terminal, then stop the engine:

```bash
pkill -f "arivien-engine --config $HOME/arivien-run/arivien.local.yml"
docker stop arivien-local-mosquitto
```

To remove files as well, use `./local/cleanup-local.sh` (see
[local-cleanup.md](local-cleanup.md)).

## Change the alert rules

Rules are in `local/vision/engine.yml` (26 rules total: 24 camera rules
across 8 cameras × person/animal/offline, plus `frigate_offline` and
`broker_link`). After you edit the file:

```bash
python3 - "$HOME/arivien-vision/local/vision/engine.yml" "$HOME/arivien-run/arivien.local.yml" "$HOME/arivien-run/data/vision.db" <<'PY'
import pathlib, sys
src, dst, db = sys.argv[1:]
pathlib.Path(dst).write_text(pathlib.Path(src).read_text().replace("__DB__", db))
PY
~/arivien-run/target/release/arivien-engine --config ~/arivien-run/arivien.local.yml --check
pkill -f "arivien-engine --config $HOME/arivien-run/arivien.local.yml"
~/arivien-run/target/release/arivien-engine \
  --config ~/arivien-run/arivien.local.yml \
  --host 127.0.0.1 --port 8080 > /tmp/arivien-engine.log 2>&1 &
```

Cameras are added from the live-screen page and are saved in
`local/vision/cameras.json`.

## Update the project

```bash
cd ~/arivien-vision && git pull
./local/setup-local.sh        # safe; updates packages and config
```

Then stop and start the engine and the live screen.

## Troubleshooting

| Problem | Fix |
|---|---|
| Page says "alert engine is not running" | Start the engine command above. Check `curl -s http://127.0.0.1:8080/api/status`. Check that the broker is up: `docker ps --filter name=arivien-local-mosquitto`. |
| Engine will not start; port 8080 in use | The Docker Compose engine is probably running. Run `docker compose stop arivien`, then start the local engine again. |
| Engine log says MQTT connection refused | Run `docker start arivien-local-mosquitto`. Check `~/arivien-run/mosquitto.conf` has `allow_anonymous true`. |
| Detector runs on CPU, not GPU | Re-run `./local/setup-local.sh` (installs the NVIDIA packages). Start without `--cpu`. The ONNX warning `No registered plugin EP device found for 'CUDAExecutionProvider'` can still appear while detection reports `GPU`. |
| "MiniCPM-V is still loading" | It needs up to a minute after the live screen starts. Check `local/vision/minicpm.log`. |
| MiniCPM-V answers are slow | Confirm the log shows GPU offload; the runner must use `-ngl 99` (the app sets this). |
| App stops with "python3.12 stopped unexpectedly" | Read the last lines of the live-screen terminal or log, and run `journalctl -k | grep -i -E 'segfault|oom' | tail`. Start the live screen with `PYTHONFAULTHANDLER=1` to get a traceback. |
| Camera shows no picture | Check the camera is not used by another app. Use the page's **Add camera**; for CCTV use the RTSP sub-stream (640x360). |
| Download stops or checksum does not match | Run `./local/setup-local.sh` again. The bad `.part` file was deleted and will be downloaded again. |
| Camera list or memories are lost | `local/cleanup-local.sh --all` removes them. Keep a backup first. |

## Disk use and privacy

- `local/vision/.venv/` about 3.8 GB (includes ~3.0 GB of NVIDIA CUDA/cuDNN
  packages), `local/vision/models/` about 2.1 GB, `local/vision/runner/` about
  0.9 GB, `~/arivien-run/` about 12 MB (total ~6.8 GB).
- `local/vision/cameras.json` stores camera addresses and CCTV passwords
  **unencrypted**.
- Alert pictures (latest 300), sightings (latest 3,000) and `memory.db` stay on
  this PC. The live screen listens on the local computer only.
- Check local rules before you film people.

## Remove the setup

See [local-cleanup.md](local-cleanup.md) and run `./local/cleanup-local.sh`.
