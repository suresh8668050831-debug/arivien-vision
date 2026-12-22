# One box, ten industries

Every Arivien poster promises the same three checks, aimed at a different
place, plus a light or buzzer on site and a message on the phone. Each poster
has a ready-made setup in `config/examples/`:

| Poster | File | 1. Wrong item | 2. Empty desk / station | 3. Restricted entry | On site | Phone |
|---|---|---|---|---|---|---|
| Campus | `campus.yml` | lab kit / rack tray | admin helpdesk | server / store room | room chime (buzzer only) | admin numbers |
| Logistics | `logistics.yml` | parcel on the wrong chute, **one rule per chute** | manifest bay | loading bay at night | **one buzzer per lane** | leads |
| Key & dispatch | `key-dispatch.yml` | key on the wrong hook | dispatch counter | key board out of hours | desk buzzer + red lamp | owner, **audit log** |
| Warehouse | `warehouse.yml` | wrong SKU / tote | dispatch bay | high-value aisle | floor tower | supervisors |
| Remote owner | `remote-owner.yml` | wrong parcel at dispatch | branch counter | locked room after hours | red lamp + buzzer | owner, with the branch name |
| Retail | `retail.yml` | wrong or **missing** item in an order | billing counter | stockroom at night | chime & light | WhatsApp photo |
| Pharma | `pharma.yml` | wrong bottle / cap / label | filling line operator | compounding room | floor tower | line leads, QA |
| Medical | `medical.yml` | mismatched surgical tray | triage desk (24x7) | supply / lab room at night | floor tower | text only, **no photos** |
| Automobile | `automobile.yml` | wrong / missing part, **per work cell** | line station | press / robot zone in shift | **one tower per cell** | supervisors |
| Aerospace | `aerospace.yml` | missing / wrong fastener, **per bay** | cleanroom **below 2 people** | controlled hangar zone | **one tower per bay** | security |

To use one:

```bash
cp config/examples/retail.yml config/arivien.yml
docker compose run --rm arivien arivien-engine --config /config/arivien.yml --check
docker compose up -d
```

Then draw the zones and train the tray model in Frigate (`http://<box>:8971`)
with exactly the names used in the file (`camera`, `zone`, `model`, states).

## The settings behind the posters

### Several towers: lanes, bays, rooms

```yaml
tower:                       # the main tower ("default")
  driver: gpio
  pins: { red: 17, green: 27, buzzer: 22 }
towers:                      # extra towers, any names
  lane_1: { driver: serial, port: /dev/ttyUSB1, relays: { red: 1, buzzer: 2 } }
  lane_2: { driver: serial, port: /dev/ttyUSB1, relays: { red: 3, buzzer: 4 } }

rules:
  - id: chute_2_sort
    tower: lane_2            # true (main tower), false (none), a name, or a list
```

- Towers on the same USB relay board (same `port`) share it.
- The lane towers in the examples sit on a second USB relay board
  (`LANE_RELAY_PORT`, default `/dev/ttyUSB1`). Start with `compose.lanes.yml`
  so the container can reach it:
  `docker compose -f docker-compose.yml -f compose.hailo.yml -f compose.lanes.yml up -d`.
  Without a second board, set `LANE_TOWER_DRIVER=mock` (lanes show on the
  dashboard only) or wire the lanes to spare GPIO pins with `driver: gpio`.
- A tower only needs the channels it has: `pins: { buzzer: 22 }` is a room chime.
- "Monitoring link lost" and "Frigate offline" light **every** tower, because
  every lane is blind.
- The dashboard shows each lane with its own Test button.

### Who gets which alert

```yaml
rules:
  - id: high_value_aisle
    notify: [whatsapp, ntfy]          # true (all), false (none), or a list of channels
    notify_to:
      whatsapp: ["919800000001", "919800000002"]   # these numbers instead of notify.whatsapp.to
      ntfy: supervisors                            # this topic instead of notify.ntfy.topic
```

A blank number (an unset `${VAR:-}`) falls back to the normal recipients, so a
missing setting never silences an alert.

### Fewer than N

```yaml
  - id: cleanroom_presence
    type: absence
    zone: cleanroom_bench
    min_count: 2      # alert when fewer than 2 people are there
```

For missing parts or packs in a tray, train the tray model with a
`missing_part` / `missing_item` state and list it in `bad_states`.

### Audit trail

Dashboard → **Download log (CSV)**, or `GET /api/alerts.csv?since=<unix>&until=<unix>`.
One row per alert: start, end, duration, when it was acknowledged, rule, type,
severity, camera, message. Local times, opens in Excel (Indian scripts
included).

## What the posters say that the box does not do

Be clear with customers about these:

- **"Unapproved" or "unauthorized" person.** The box sees *a person* in the
  zone. It does not know who they are (no face recognition, no badge reader).
  Use `schedule` for "outside working hours", or `max_count` for "more than N
  people". Linking to an access-control system would be a later feature.
- **"Active" robot or press zone.** The rule follows a time schedule (the
  shift), not the machine's actual running state.
- **"Run another city" / remote owner.** Each branch needs its own box. The
  owner gets every branch's alerts on WhatsApp with the branch name. Opening a
  branch's dashboard from another city needs a VPN (e.g. Tailscale) or the
  Option B cloud tier, which isn't built yet.
- **PPE checks** need a PPE detector model, which is not included.
- **Wrong item / missing part** accuracy depends on the tray model trained in
  Frigate for that site: plan for about 50 example photos per state, including
  a hand over the tray (`occluded`).
