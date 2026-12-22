# Arivien Vision: AI Box software

Software for the **Arivien AI Box**: an appliance that connects to ordinary
CCTV/IP cameras and catches process errors (wrong item in a tray) and
human/zone problems (unmanned station, unauthorised entry). It alerts through a
red/green tower light and buzzer, plus webhook, WhatsApp, or phone push.

The design builds on [Frigate](https://github.com/blakeblackshear/frigate)
(MIT licence) rather than forking it. Frigate already does the hard video work
well on exactly the hardware in the spec. Arivien adds the parts Frigate lacks:
business rules, timers, the shop-floor tower, and SME notifications.

```
 IP cameras ──RTSP──▶ Frigate 0.18 (unmodified Docker image)
 (Hikvision PoE,       • RTSP/ONVIF ingest, recording, live view
  Tapo, existing CCTV) • YOLO detection on Hailo-8/8L, Jetson, or CPU
                       • Zones drawn in the browser (with inertia)
                       • State classification: few-shot "right vs wrong" models
                              │ MQTT (zone counts, classification states, health)
                              ▼
                     Mosquitto (local only)
                              │
                              ▼
                     Arivien engine (this repo, engine/)
                       • Rules: absence, restricted zone, tray check, Frigate offline
                       • Debounce state machine (false-positive control)
                       • Shift schedules
                       • Tower light + buzzer: GPIO / USB relay
                       • Webhook / WhatsApp Cloud API / ntfy push, with snapshot
                       • Alert log (SQLite) + local dashboard :8080
```

## How each V1 use case maps

| Spec use case | How it's built |
|---|---|
| 1. Product & placement verification | Frigate **state classification** model over the tray crop (classes `correct`, `wrong_item`, `occluded`) → `classification` rule |
| 2. Station absence / dwell | Frigate **zone** over the workstation; engine watches `frigate/<zone>/person` and alerts if it is 0 for longer than `trigger_after` → `absence` rule |
| 3. Restricted zone | Frigate zone over the stockroom → `restricted_zone` rule, optionally limited to after-hours with `schedule` |
| 4. Physical + digital alerting | `tower` (red/green/buzzer via Pi GPIO or LCUS USB relay) + `notify` (webhook, WhatsApp, ntfy) |
| Option A (offline edge) | All of the above runs on the box. Notifications are optional; with none configured, no camera data leaves the LAN. Internet is needed once at setup: Frigate downloads the Hailo detection model and the MobileNetV2 weights used to train tray models. Do the setup (and any re-training) before the box goes on an isolated network. |

PPE detection (optional in the spec) needs a PPE-trained detector model, which
isn't included yet.

## Ready-made setups for ten industries

`config/examples/` has one file per Arivien poster: campus, logistics, key &
dispatch, warehouse, remote owner, retail, pharma, medical, automobile and
aerospace. They use these features:

- one tower per lane, bay or work cell (`towers:` and `tower: <name>` on a rule)
- alerts sent to the right people (`notify: [whatsapp]`, `notify_to:`)
- "fewer than N" checks (`min_count`)
- an audit log download (**Download log (CSV)** on the dashboard)

Check a file before installing it with `arivien-engine --config <file> --check`.
See [docs/use-cases.md](docs/use-cases.md), including what the posters promise
that the box does not do, such as recognising *who* a person is.

## Safety nets

The box must never show "all clear" while it is actually blind. These checks
are built in and raise a critical alert (red light, buzzer, notification):

| Check | Fires when |
|---|---|
| Monitoring link lost | The engine cannot reach the MQTT broker for 30 s (`broker_link`) |
| Frigate offline | Frigate reports offline, or has not reported within 60 s of startup (`frigate_offline`) |

Also:
- Garbage or oversized camera messages are ignored.
- **Phone messages are never lost to an outage.** Every message is kept in the
  alert database until it is delivered. It is retried (2, 5, 15, 30 s, then
  every minute) for up to 24 hours (`notify.give_up_after_seconds`), also
  across a reboot or power cut. One that arrives late starts with "⏱ Sent …
  late". The dashboard shows how many are waiting. A message the service
  refuses outright (for example a wrong token) is logged and not retried.
- Each channel has its own queue, so one dead service never delays the others.
- **After an engine restart the counts are known at once.** The engine asks
  Frigate who is in each zone right now (`frigate/onConnect` →
  `frigate/camera_activity`), so an already-empty station still alarms.
- Dashboard buttons refuse requests from other websites.
- `scripts/setup.sh` gives the dashboard a random password and shows it once.
  If it is left empty, the dashboard and the log show a warning.

## Quick start

### 1. Demo with no cameras (any machine with Docker)

```bash
./scripts/setup.sh
```

```bash
docker compose --profile demo up -d --build mosquitto arivien simulator
```

Open http://localhost:8080. The simulator replays a scripted shift: an
occluded tray (ignored), a wrong bottle, a stockroom entry, and an operator
walking away. You can watch the tower light and alerts react.

### 2. Real box

1. `./scripts/setup.sh`, then edit `.env` (camera passwords, notification keys).
2. Edit camera IPs in `config/frigate/config.yml` and keep the detector block
   that matches your hardware.
3. Start:
   - Raspberry Pi 5 + AI HAT+: `docker compose -f docker-compose.yml -f compose.hailo.yml up -d`
   - Jetson Orin Nano: `docker compose -f docker-compose.yml -f compose.jetson.yml up -d`
   - Laptop PoC: `docker compose up -d` (switch the detector to `cpu`)
4. In the Frigate UI (`https://<box-ip>:8971`, from a phone or laptop on the
   same Wi-Fi), redraw the zones and create the tray classification model
   (see [docs/installer-guide.md](docs/installer-guide.md)).
5. Edit the rules in `config/arivien.yml` and run `docker compose restart arivien`.
6. Open the Arivien dashboard at `http://<box-ip>:8080` and press **Test tower**.

## Answers to the spec's open architecture questions (§5)

**1. How does a shop owner teach a new "right vs wrong" item?**
With Frigate state classification. In the browser: name the model, drag a
rectangle over the tray, and click on example frames for each class. Training
takes 1–3 minutes on the box, then the model runs offline on the CPU. There is
no labelling tool and no cloud. Add an `occluded` class trained on frames with
a hand or arm over the tray. A cloud vision-LLM (Option B) can be added later
as a different rule source without changing the engine.

**2. How are false alarms from occlusion handled?** In three layers:
- Frigate zone `inertia`: a person must be inside the zone for N consecutive
  frames to count.
- Every rule has `trigger_after` / `clear_after`. The problem must persist
  continuously (a 3 s wrong-item, a 2 min absence) and a single blip resets the
  timer. Clearing also needs a steady state, so the light doesn't flicker.
- Neutral classification states (e.g. `occluded`) pause the timers. A hand
  over the tray can neither raise nor clear an alert.

These are covered by tests in `engine/tests/engine.rs`.

**3. Hailo vs Jetson pipeline?** Both use stock Frigate images, so there is
nothing to compile ourselves:
- Pi 5 + AI HAT+ (Hailo-8 26 TOPS or Hailo-8L 13 TOPS): Frigate downloads a
  precompiled YOLOv6n `.hef` from the Hailo Model Zoo. 2–5 FPS per camera for
  4 cameras is well within its capacity. This is the recommended V1 box.
- Jetson Orin Nano (`-tensorrt-jp6` image): for 4–8+ cameras. It also gives
  hardware H.264 decode, which the Pi 5 lacks.

Use the camera sub-stream (640×360) for detection and the main stream only for
recording.

**4. Updates and fleet management?** Everything is Docker Compose, so an
update is `git pull && docker compose pull && docker compose up -d --build`.
Zones are drawn in Frigate's UI from any phone on the LAN. Rules are YAML.
Fleet OTA (e.g. a Watchtower/balena-style agent) is a later step.

## Repository layout

```
docker-compose.yml        Frigate + Mosquitto + engine (+ demo simulator)
compose.hailo.yml         Pi 5 + AI HAT+ overrides (Hailo device, GPIO)
compose.jetson.yml        Jetson overrides (TensorRT image, USB relay)
compose.lanes.yml         Second USB relay board for lane / bay towers
config/arivien.yml        Rules, tower, notifications
config/examples/          Ready-made setups, one per industry poster
config/frigate/config.yml Cameras, zones, detector, recording
engine/                   Arivien engine (Rust): arivien-engine and arivien-simulate
docs/                     Installer guide, wiring, WhatsApp setup, use cases
```

## Engine development

The engine is one Rust program (stable Rust 1.80 or newer). It has no runtime
dependencies: the dashboard page, SQLite and TLS are built in.

```bash
cd engine && cargo test
```

```bash
cargo run --release -- --config ../config/arivien.yml --port 8080
```

```bash
cargo run --release -- --config ../config/arivien.yml --check
```

`--check` validates a config and lists its rules and towers without touching
the live database. `arivien-simulate --host localhost` (also in the Docker
image) replays the demo scenario as fake Frigate messages.

Engine layout: `src/rules.rs` (rules, debounce, schedules), `src/engine.rs`
(routing and alerts), `src/outputs.rs` (towers: mock, GPIO, USB relay),
`src/notify.rs` (webhook, WhatsApp, ntfy and the outbox), `src/store.rs`
(alert log), `src/web.rs` (dashboard and API), `src/mqtt.rs`, `src/app.rs`.

To try the GPIO driver without a Raspberry Pi, set
`ARIVIEN_GPIO_PIN_FACTORY=mock`: pin levels are then written to the log.

API: `GET /api/status`, `GET /api/alerts`, `GET /api/alerts.csv` (audit log),
`POST /api/alerts/{id}/ack`, `POST /api/ack`, `POST /api/tower/test[?name=lane_1]`. POST requests must send the header
`X-Arivien-Action: 1`.

## User-level test suite

`qa/` drives the real engine process with a real Mosquitto broker, fake
Frigate / webhook / ntfy / WhatsApp servers and a real Chromium browser:
setup mistakes, every rule, hostile input, broker/Frigate/internet/power
failures, the dashboard, relay hardware (virtual serial port, mock GPIO),
notifications, load and a soak run. The suite itself is Python: it tests the
engine only from the outside, as a user would. Needs `mosquitto`, Node
Playwright and a release build of the engine.

```bash
cd engine && cargo build --release
```

```bash
cd qa && python run.py --label mine
```
