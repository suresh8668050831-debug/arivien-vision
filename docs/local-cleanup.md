# Local cleanup guide (live screen + alert engine)

This guide removes what the local Linux setup creates ([local-setup.md](local-setup.md),
`local/setup-local.sh`). Use `local/cleanup-local.sh`; the manual commands are
below in case you cannot use the script.

## Keep a backup first (if you need it)

Cleanup deletes the alert log, camera list, taught memories and sightings.
Note that `cameras.json` contains CCTV passwords in **plain text**, so store
any backup safely. Copy what you want to keep, for example:

```bash
mkdir -p ~/arivien-backup
cp -a ~/arivien-vision/local/vision/cameras.json ~/arivien-backup/ 2>/dev/null || true
cp -a ~/arivien-vision/local/vision/memory.db ~/arivien-backup/ 2>/dev/null || true
cp -a ~/arivien-vision/local/vision/engine.yml ~/arivien-backup/ 2>/dev/null || true
cp -a ~/arivien-run/data/vision.db ~/arivien-backup/ 2>/dev/null || true
cp -a ~/arivien-vision/local/vision/sightings ~/arivien-backup/ 2>/dev/null || true
cp -a ~/arivien-vision/local/vision/snapshots ~/arivien-backup/ 2>/dev/null || true
```

## What cleanup removes

| Item | Default | With `--all` |
|---|---|---|
| Local processes: live screen, MiniCPM-V runner, alert engine | yes (stopped) | yes (stopped) |
| Docker container `arivien-local-mosquitto` (and its anonymous volumes) | yes | yes |
| `~/arivien-run/` (engine binary, `arivien.local.yml`, alert database) | yes | yes |
| `local/vision/.venv/` (Python packages + CUDA libs, about 3.8 GB) | no | yes |
| `local/vision/models/` (AI models, about 2.1 GB) | no | yes |
| `local/vision/runner/` (llama.cpp runner, about 0.9 GB) | no | yes |
| `local/vision/memory.db` (taught things and search memory) | no | yes |
| `local/vision/sightings/` and `local/vision/snapshots/` | no | yes |
| `local/vision/cameras.json` (camera list, with passwords) | no | yes |
| `local/vision/minicpm.log` and `local/vision/__pycache__/` | no | yes |

With `--all`, roughly **6.8 GB** of disk space is freed.

Cleanup does **not** remove:

- Docker images (`eclipse-mosquitto:2`, `arivien/engine:0.3.0`).
- Optional log files in `/tmp` (such as `/tmp/arivien-engine.log` or
  `/tmp/vision-app.log`).
- The Docker Compose stack (Frigate, compose Mosquitto, compose engine) and its
  data in `config/frigate/`.
- Source files, `local/vision/engine.yml`, `requirements-linux.txt`,
  `start.sh`, `local/setup-local.sh`, `local/cleanup-local.sh`, and the docs.

## Use the cleanup script

Run from the project folder:

```bash
cd ~/arivien-vision

# Default: stop the local processes, remove the broker container and ~/arivien-run
./local/cleanup-local.sh

# Also remove venv, models, runner and live-screen data
./local/cleanup-local.sh --all

# Do not ask for confirmation (for example in a script)
./local/cleanup-local.sh --all --yes
```

The script first prints the full list of items to remove and asks for `y`.
If you answer anything else, it exits without changes.

Example output with `--all`:

```
== This cleanup will remove
  /home/<user>/arivien-run
  /home/<user>/arivien-vision/local/vision/.venv
  /home/<user>/arivien-vision/local/vision/models
  /home/<user>/arivien-vision/local/vision/runner
  /home/<user>/arivien-vision/local/vision/memory.db
  /home/<user>/arivien-vision/local/vision/sightings
  /home/<user>/arivien-vision/local/vision/snapshots
  /home/<user>/arivien-vision/local/vision/cameras.json
  /home/<user>/arivien-vision/local/vision/minicpm.log
  /home/<user>/arivien-vision/local/vision/__pycache__
  Docker container arivien-local-mosquitto
  Local processes: live screen, MiniCPM-V runner, alert engine
```

## Manual cleanup

Use these commands if you do not want to use the script.

### 1. Stop the local processes

Replace `$HOME/arivien-vision` below if you cloned the repository elsewhere:

```bash
pkill -f "app.py --home $HOME/arivien-vision/local/vision"
pkill -f "$HOME/arivien-vision/local/vision/runner/llama-server"
pkill -f "arivien-engine --config $HOME/arivien-run/arivien.local.yml"
```

Check that they are gone (no lines must show):

```bash
pgrep -af 'app.py --home|llama-server|arivien-engine'
```

### 2. Remove the broker container

```bash
docker rm -f -v arivien-local-mosquitto
```

If you see `No such container`, it was already removed.

### 3. Remove the engine files

```bash
rm -rf ~/arivien-run
```

### 4. Optional: remove everything else (`--all` equivalent)

```bash
cd ~/arivien-vision/local/vision
rm -rf .venv models runner memory.db sightings snapshots __pycache__
rm -f cameras.json minicpm.log
rm -f /tmp/arivien-engine.log /tmp/vision-app.log
```

Never remove `engine.yml`, `app.py`, `brain.py`, `detector.py`, `start.sh`,
`index.html` or the other source files. Setup needs them.

### 5. Optional: remove the Docker images

Only do this if no other project uses them:

```bash
docker rmi eclipse-mosquitto:2
docker rmi arivien/engine:0.3.0
```

Do not remove Frigate or other Compose images if you still use the Docker
Compose stack.

## Check the cleanup

```bash
pgrep -af 'app.py --home|llama-server|arivien-engine' || echo "no local processes"
docker ps -a --filter name=^/arivien-local-mosquitto$       # must show nothing
ls ~/arivien-run 2>/dev/null || echo "~/arivien-run removed"
ls ~/arivien-vision/local/vision/models 2>/dev/null || echo "models removed"
```

After the default cleanup, the models, runner, venv and live-screen data are
still there. After `--all`, they are gone.

## Set up again

```bash
cd ~/arivien-vision
./local/setup-local.sh
~/arivien-run/target/release/arivien-engine \
  --config ~/arivien-run/arivien.local.yml \
  --host 127.0.0.1 --port 8080 > /tmp/arivien-engine.log 2>&1 &
cd local/vision && ./start.sh
```

If you kept a backup, copy `cameras.json`, `memory.db`, `sightings/`,
`snapshots/` and `engine.yml` back to `local/vision/`, and
`vision.db` back to `~/arivien-run/data/`. If you restore `engine.yml`, regenerate and check the engine config (the setup
script does this automatically):

```bash
python3 - "$HOME/arivien-vision/local/vision/engine.yml" "$HOME/arivien-run/arivien.local.yml" "$HOME/arivien-run/data/vision.db" <<'PY'
import pathlib, sys
src, dst, db = sys.argv[1:]
pathlib.Path(dst).write_text(pathlib.Path(src).read_text().replace("__DB__", db))
PY
~/arivien-run/target/release/arivien-engine --config ~/arivien-run/arivien.local.yml --check
```

Restoring `cameras.json` brings back saved CCTV passwords in plain text, so
keep the backup safe.
