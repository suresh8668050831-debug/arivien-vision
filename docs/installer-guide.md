# Installer guide (on site, ~1 hour per box)

## 1. Cameras
- Mount the camera **above** the tray or bench, looking down at an angle, so a
  worker's body blocks the tray as little as possible.
- Use fixed lighting. Avoid windows in frame (glare changes through the day).
- Hikvision: enable the sub-stream at 640×360 H.264 and note the RTSP user/password.
- Tapo C200: create a "Camera Account" in the Tapo app (Advanced → Camera Account).

## 2. Zones (absence / restricted area)
Frigate UI → Settings → Masks / Zones → pick the camera → Add Zone.
- Name it exactly as in `config/arivien.yml` (e.g. `packing_station`).
- Draw the polygon over the **floor where the operator's feet are**. Frigate
  tests the bottom-centre of the person's box.
- Objects: `person`. Inertia: 3.

## 3. Tray check model (right vs wrong)
Frigate UI → Classification → States → Add Classification.
1. Name: `white_tray` (must match the rule's `model`).
2. Classes: `correct`, `wrong_item`, `occluded`.
3. Draw the crop tightly around the tray.
4. Assign example frames: put the right bottles, then a wrong one, then reach
   over the tray with a hand, so each class gets varied examples. Prefer 10–20
   *different* images per class over many identical ones.
5. Training runs automatically (1–3 min). Check the "Recent" tab during the
   pilot week and add any misclassified frames to the correct class.

## 4. Tune during the 7-day pilot
Watch the dashboard's Rules table: the progress bar shows how close each rule
is to firing. If alerts fire too easily, raise `trigger_after`. If they clear
during a real problem, raise `clear_after`. Then run `docker compose restart arivien`.
