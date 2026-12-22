"""Arivien live screen: webcams and CCTV streams, local AI detection, zones and
alerts. Detections go to the Arivien engine over MQTT, which owns the alerts.
Serves http://127.0.0.1:8090 on this computer only."""
import argparse
import base64
import json
import os
import queue
import re
import threading
import time
import urllib.request
from pathlib import Path
from urllib.parse import quote, urlsplit

os.environ.setdefault("OPENCV_FFMPEG_CAPTURE_OPTIONS", "rtsp_transport;tcp|timeout;8000000")
import cv2
import numpy as np
import paho.mqtt.client as mqtt
from flask import Flask, Response, abort, jsonify, request, send_from_directory
from waitress import serve

from brain import Clip, Memory, MiniCPM
from detector import ANIMALS, Detector, Tracker

HERE = Path(__file__).parent
SLOTS = 8  # cameras; must match engine.yml
ap = argparse.ArgumentParser()
ap.add_argument("--home", type=Path, default=Path.home() / "arivien-webcam")
ap.add_argument("--model", type=Path)
ap.add_argument("--port", type=int, default=8090)
ap.add_argument("--engine", default="http://127.0.0.1:8080")
ap.add_argument("--cpu", action="store_true")
args = ap.parse_args()
CONFIG = args.home / "cameras.json"
SNAPS = args.home / "snapshots"
SNAPS.mkdir(parents=True, exist_ok=True)
VEHICLES = {"bicycle", "car", "motorcycle", "bus", "truck"}
FULL = [[0, 0], [1, 0], [1, 1], [0, 1]]
lock = threading.RLock()

# ---------------------------------------------------------------- MQTT
sent = {}
bus = mqtt.Client(mqtt.CallbackAPIVersion.VERSION2, client_id="arivien-vision")
bus.will_set("frigate/available", "offline", qos=1, retain=True)


def on_connect(c, *_):
    c.subscribe("frigate/onConnect")
    c.publish("frigate/available", "online", qos=1, retain=True)
    sent.clear()


bus.on_connect = on_connect
bus.on_message = lambda *_: sent.clear()


def publish(topic, value):
    if bus.is_connected() and sent.get(topic) != value:
        sent[topic] = value
        bus.publish("frigate/" + topic, str(value), qos=1)


# ---------------------------------------------------------------- recognition
clip = describer = None
memory = Memory(args.home)
to_name, to_describe = queue.Queue(12), queue.Queue(50)


def crop_of(img, box, margin=0.06):
    h, w = img.shape[:2]
    x0, y0, x1, y1 = box
    mx, my = (x1 - x0) * margin, (y1 - y0) * margin
    return img[int(max(0, y0 - my)):int(min(h, y1 + my)) + 1, int(max(0, x0 - mx)):int(min(w, x1 + mx)) + 1]


def finer(label, vec):
    """A taught name first, then a known type (parrot), else nothing."""
    if label == "person":
        return None
    hit = memory.recognise(label, vec)
    kind = None if hit else clip.kind(label, vec)
    return dict(name=(hit or kind)[0], taught=bool(hit)) if hit or kind else None


def name_loop():
    """Name and remember tracked objects without slowing the live picture."""
    last = {}
    while True:
        camera, track, crop = to_name.get()
        try:
            vec, label = clip.image(crop), track["label"]
            got = finer(label, vec)
            if got:
                track["votes"] = track.get("votes", []) + [got["name"]]
                track["name"] = max(set(track["votes"]), key=track["votes"].count)
            if track["asks"] >= 2 and not track.get("saved") and (label == "person" or label in ANIMALS | VEHICLES or got):
                track["saved"] = True
                old = last.get((camera, label))  # the same thing sitting still is saved once a minute
                if not old or time.time() - old[0] > 60 or float(old[1] @ vec) < 0.9:
                    last[camera, label] = (time.time(), vec)
                    memory.add(camera, label, track.get("name"), crop, vec)
        except Exception as e:
            print(f"[vision] naming: {e}", flush=True)


def describe_loop():
    while True:
        alert, img = to_describe.get()
        try:
            for _ in range(120):  # it takes up to a minute to load after a start
                if describer.ready():
                    break
                time.sleep(1)
            memory.note(alert, describer(img))
        except Exception as e:
            print(f"[vision] describing: {e}", flush=True)


# ---------------------------------------------------------------- cameras
def mask_url(src):
    return re.sub(r"//[^/@]*@", "//•••@", str(src))


class Camera:
    def __init__(self, slot, name, source, zone=None, armed=True, animals=False):
        self.slot, self.name, self.source = slot, name, source
        self.zone, self.armed, self.animals = zone or FULL, armed, animals
        self.frame, self.frame_no, self.done_no = None, 0, 0
        self.jpeg, self.raw, self.objects, self.inside = None, None, [], 0
        self.online, self.error, self.fps = False, "Connecting…", 0.0
        self.tracker, self.last, self.stop = Tracker(), 0, threading.Event()
        threading.Thread(target=self.read, daemon=True).start()

    def saved(self):
        return dict(slot=self.slot, name=self.name, source=self.source, zone=self.zone,
                    armed=self.armed, animals=self.animals)

    def open(self):
        if isinstance(self.source, int):
            # Use V4L2 on Linux, auto-detect on other platforms
            backend = cv2.CAP_V4L2 if hasattr(cv2, 'CAP_V4L2') else 0
            cap = cv2.VideoCapture(self.source, backend)
            cap.set(cv2.CAP_PROP_FRAME_WIDTH, 1280)
            cap.set(cv2.CAP_PROP_FRAME_HEIGHT, 720)
            return cap
        return cv2.VideoCapture(self.source, cv2.CAP_FFMPEG)

    def read(self):
        """Keep only the newest picture, and reconnect for ever if it drops."""
        wait = 1
        while not self.stop.is_set():
            cap = self.open()
            bad = 0
            while cap.isOpened() and not self.stop.is_set():
                ok, img = cap.read()
                if ok:
                    bad, wait = 0, 1
                    self.frame, self.frame_no, self.last = img, self.frame_no + 1, time.time()
                    self.online, self.error = True, ""
                else:
                    bad += 1
                    if bad > 20:
                        break
                    time.sleep(0.05)
            cap.release()
            self.online = False
            self.error = ("Webcam unavailable. Is another app using it?" if isinstance(self.source, int)
                          else "No video. Check the address, user name and password.")
            self.stop.wait(wait)
            wait = min(wait * 2, 20)

    def in_zone(self, box, shape):
        """True when at least 15% of the object is inside the zone, so leaning
        or stepping partly in counts, but brushing the edge does not."""
        h, w = shape[:2]
        k = 160 / w
        m = np.zeros((max(1, int(h * k)), 160), np.uint8)
        pts = (np.array(self.zone) * [160, m.shape[0]]).astype(np.int32)
        cv2.fillPoly(m, [pts], 1)
        x0, y0, x1, y1 = (int(v * k) for v in box)
        part = m[y0:max(y1, y0 + 1), x0:max(x1, x0 + 1)]
        return part.size > 0 and part.mean() >= 0.15

    def process(self, detect):
        img, self.done_no, t = self.frame, self.frame_no, time.time()
        found = self.tracker.update(detect(img), t)
        view, people, animals, objs = img.copy(), 0, 0, []
        s = max(img.shape[1] / 1280, 0.5)
        for o in found:
            if clip and o.get("asks", 0) < 5 and t - o.get("asked", 0) > 0.7:
                crop = crop_of(img, o["box"])
                if min(crop.shape[:2]) > 24 and not to_name.full():
                    o["asks"], o["asked"] = o.get("asks", 0) + 1, t
                    to_name.put_nowait((self.name, o, crop.copy()))
            hit = self.in_zone(o["box"], img.shape)
            person, animal = o["label"] == "person", o["label"] in ANIMALS
            bad = self.armed and hit and (person or (animal and self.animals))
            people += person and hit
            animals += animal and hit
            colour = (60, 60, 240) if bad else (120, 200, 60) if person else (60, 180, 240) if animal else (170, 160, 150)
            x0, y0, x1, y1 = map(int, o["box"])
            cv2.rectangle(view, (x0, y0), (x1, y1), colour, max(1, round(2 * s)))
            text = f'{o.get("name") or o["label"]} {o["score"]:.0%}'
            (tw, th), _ = cv2.getTextSize(text, 0, 0.6 * s, max(1, round(1.5 * s)))
            ty = y0 if y0 > th + 10 else y0 + th + 10
            cv2.rectangle(view, (x0, ty - th - 10), (x0 + tw + 10, ty), colour, -1)
            cv2.putText(view, text, (x0 + 5, ty - 6), 0, 0.6 * s, (20, 20, 20), max(1, round(1.5 * s)), cv2.LINE_AA)
            objs.append(dict(label=o["label"], name=o.get("name"), score=round(o["score"], 2), inside=bool(hit)))
        if view.shape[1] > 1280:
            view = cv2.resize(view, (1280, int(view.shape[0] * 1280 / view.shape[1])))
        self.jpeg = cv2.imencode(".jpg", view, [cv2.IMWRITE_JPEG_QUALITY, 80])[1].tobytes()
        self.raw, self.objects = img, objs
        self.inside = people if self.armed else 0
        publish(f"cam{self.slot}_restricted/person", self.inside)
        publish(f"cam{self.slot}_restricted/animal", animals if self.armed and self.animals else 0)
        self.fps = 0.8 * self.fps + 0.2 / max(time.time() - getattr(self, "t_prev", t - 1), 1e-3)
        self.t_prev = time.time()

    def public(self):
        return dict(slot=self.slot, name=self.name, kind="webcam" if isinstance(self.source, int) else "cctv",
                    source="Webcam" if isinstance(self.source, int) else mask_url(self.source),
                    zone=self.zone, armed=self.armed, animals=self.animals, online=self.live(),
                    error=self.error, objects=self.objects if self.live() else [], fps=round(self.fps, 1),
                    size=[self.frame.shape[1], self.frame.shape[0]] if self.frame is not None else None)

    def live(self):
        return self.online and time.time() - self.last < 6


cameras = {}


def save():
    tmp = CONFIG.with_suffix(".tmp")
    tmp.write_text(json.dumps([c.saved() for c in cameras.values()], indent=2))
    tmp.replace(CONFIG)


def detect_loop(detect):
    while True:
        worked = False
        for c in list(cameras.values()):
            publish(f"cam{c.slot}/classification/stream", "online" if c.live() else "offline")
            if not c.live():  # never leave a stale count behind
                c.objects, c.inside = [], 0
                publish(f"cam{c.slot}_restricted/person", 0)
                publish(f"cam{c.slot}_restricted/animal", 0)
            elif c.frame_no != c.done_no:
                try:
                    c.process(detect)
                except Exception as e:  # one bad frame must not stop the others
                    print(f"[vision] {c.name}: {e}", flush=True)
                worked = True
        time.sleep(0.005 if worked else 0.03)


# ---------------------------------------------------------------- engine
engine = dict(up=False)


def engine_loop():
    """Follow the engine's alerts and keep one picture per new alert."""
    seen = None
    while True:
        try:
            with urllib.request.urlopen(args.engine + "/api/status", timeout=3) as r:
                s = json.load(r)
            ids = {a["id"] for a in s["active"]}
            for a in s["active"]:
                slot = re.match(r"cam(\d+)_", a["rule_id"])
                cam = cameras.get(int(slot[1])) if slot else None
                snap = SNAPS / f'{int(a["started_at"])}-{a["id"]}.jpg'
                if (seen is None or a["id"] not in seen) and cam and cam.jpeg and cam.live() and not snap.exists():
                    if memory.room():
                        snap.write_bytes(cam.jpeg)
                    if describer and cam.raw is not None and not to_describe.full():
                        to_describe.put_nowait((snap.stem, cam.raw.copy()))
            seen = ids
            for old in sorted(SNAPS.glob("*.jpg"))[:-300]:
                old.unlink()
            s["up"] = True
        except Exception:
            s = dict(up=False)
        globals()["engine"] = s
        time.sleep(0.4)


def describe(a):
    m = re.match(r"cam(\d+)_(\w+)", a["rule_id"])
    cam = cameras.get(int(m[1])) if m else None
    what = dict(person="Person in restricted area", animal="Animal in restricted area",
                offline="Camera offline",
                frigate_offline="Detection stopped, no cameras watched").get(m[2] if m else a["rule_id"], a["rule_name"])
    snap = f'{int(a["started_at"])}-{a["id"]}.jpg'
    return dict(id=a["id"], what=what, camera=cam.name if cam else (f"Camera {m[1]}" if m else "System"),
                slot=int(m[1]) if m else None, severity=a["severity"], started=a["started_at"],
                ended=a["ended_at"], acked=a["acked_at"], text=memory.note(snap[:-4]), snapshot=snap if (SNAPS / snap).exists() else None)


# ---------------------------------------------------------------- web
web = Flask(__name__, static_folder=None)
web.config["MAX_CONTENT_LENGTH"] = 60 * 1024 * 1024
PATHS = dict(hikvision="/Streaming/Channels/102", dahua="/cam/realmonitor?channel=1&subtype=1",
             tapo="/stream2", generic="/")


@web.before_request
def guard():
    if request.host.split(":")[0] not in ("127.0.0.1", "localhost"):
        abort(403)
    if request.method != "GET" and request.headers.get("X-Arivien-Action") != "1":
        abort(403)


@web.get("/")
def index():
    return send_from_directory(HERE, "index.html")


@web.get("/api/state")
def state():
    e = engine
    with lock:
        return jsonify(cameras=[c.public() for c in cameras.values()], device=detector.device,
                       engine=e["up"], active=[describe(a) for a in e.get("active", [])],
                       history=[describe(a) for a in e.get("history", [])][:40])


@web.get("/api/cameras/<int:slot>/frame.jpg")
def frame(slot):
    c = cameras.get(slot)
    if not c or not c.jpeg or not c.live():
        abort(404)
    return Response(c.jpeg, mimetype="image/jpeg", headers={"Cache-Control": "no-store"})


@web.get("/snapshots/<name>")
def snapshot(name):
    return send_from_directory(SNAPS, name)


@web.post("/api/cameras")
def add():
    d = request.get_json()
    name = str(d.get("name", "")).strip()[:40]
    if d.get("kind") == "webcam":
        source = int(d.get("index", 0))
    elif d.get("url"):
        source = str(d["url"]).strip()
        if urlsplit(source).scheme not in ("rtsp", "rtsps", "http", "https"):
            return jsonify(error="The address must start with rtsp:// or http://"), 400
    else:
        host = str(d.get("host", "")).strip()
        if not re.fullmatch(r"[\w.\-]+(:\d{1,5})?", host):
            return jsonify(error="Enter the camera's IP address, for example 192.168.1.64"), 400
        user = quote(str(d.get("user", "")), safe="")
        login = f'{user}:{quote(str(d.get("password", "")), safe="")}@' if user else ""
        source = f'rtsp://{login}{host if ":" in host else host + ":554"}{PATHS.get(d.get("brand"), "/")}'
    with lock:
        if any(c.source == source for c in cameras.values()):
            return jsonify(error="That camera is already added."), 400
        slot = next((i for i in range(1, SLOTS + 1) if i not in cameras), None)
        if slot is None:
            return jsonify(error=f"All {SLOTS} camera places are in use."), 400
        cameras[slot] = Camera(slot, name or f"Camera {slot}", source)
        save()
    return jsonify(slot=slot)


@web.post("/api/cameras/<int:slot>")
def change(slot):
    d = request.get_json()
    with lock:
        c = cameras.get(slot) or abort(404)
        if "zone" in d:
            z = [[min(1, max(0, float(x))), min(1, max(0, float(y)))] for x, y in d["zone"]]
            if not 3 <= len(z) <= 20:
                return jsonify(error="A zone needs at least 3 corners."), 400
            c.zone = z
        for k in ("armed", "animals"):
            if k in d:
                setattr(c, k, bool(d[k]))
        if d.get("name"):
            c.name = str(d["name"])[:40]
        save()
    return jsonify(ok=True)


@web.delete("/api/cameras/<int:slot>")
def remove(slot):
    with lock:
        c = cameras.pop(slot, None) or abort(404)
        c.stop.set()
        save()
    publish(f"cam{slot}_restricted/person", 0)
    publish(f"cam{slot}_restricted/animal", 0)
    publish(f"cam{slot}/classification/stream", "online")
    return jsonify(ok=True)


def picture(f):
    img = cv2.imdecode(np.frombuffer(f.read(), np.uint8), cv2.IMREAD_COLOR)
    if img is None:
        raise ValueError(f"{f.filename}: this is not a picture I can open. Use JPG or PNG.")
    k = 1600 / max(img.shape[:2])
    return cv2.resize(img, None, fx=k, fy=k, interpolation=cv2.INTER_AREA) if k < 1 else img


@web.post("/api/test")
def test_photo():
    try:
        img = picture(request.files["photo"])
    except ValueError as e:
        return jsonify(error=str(e)), 400
    view, objs = img.copy(), []
    s = max(img.shape[:2]) / 1000
    for label, score, box in detector(img, 0.5):
        got = finer(label, clip.image(crop_of(img, box))) if clip else None
        x0, y0, x1, y1 = map(int, box)
        colour = (120, 200, 60) if label == "person" else (60, 180, 240)
        text = f'{got["name"] if got else label} {score:.0%}'
        cv2.rectangle(view, (x0, y0), (x1, y1), colour, max(2, round(2.5 * s)))
        (tw, th), _ = cv2.getTextSize(text, 0, 0.7 * s, max(1, round(1.6 * s)))
        ty = max(y0, th + 12)
        cv2.rectangle(view, (x0, ty - th - 12), (x0 + tw + 10, ty), colour, -1)
        cv2.putText(view, text, (x0 + 5, ty - 6), 0, 0.7 * s, (20, 20, 20), max(1, round(1.6 * s)), cv2.LINE_AA)
        objs.append(dict(label=label, name=got and got["name"], taught=bool(got and got["taught"]), score=round(score, 2)))
    jpg = cv2.imencode(".jpg", view, [cv2.IMWRITE_JPEG_QUALITY, 85])[1].tobytes()
    text = "" if describer.ready() else "MiniCPM is still loading. Try again in a minute."
    try:
        text = text or describer(img, str(request.form.get("question", "")).strip()[:300] or None)
    except Exception as e:
        print(f"[vision] describing: {e}", flush=True)
    return jsonify(objects=objs, text=text,
                   picture="data:image/jpeg;base64," + base64.b64encode(jpg).decode())


@web.post("/api/cameras/<int:slot>/ask")
def ask(slot):
    c = cameras.get(slot) or abort(404)
    q = str(request.get_json().get("question", "")).strip()[:300]
    if not c.live() or c.raw is None:
        return jsonify(error="This camera has no picture right now."), 400
    if not describer.ready():
        return jsonify(error="MiniCPM is still loading. Try again in a minute."), 503
    return jsonify(answer=describer(c.raw.copy(), q and q + " Answer briefly, using only what is visible."))


@web.post("/api/teach")
def teach():
    name = request.form.get("name", "").strip()[:40]
    if not name:
        return jsonify(error="Give it a name first."), 400
    done, problems, kinds = 0, [], []
    for f in request.files.getlist("photos")[:30]:
        try:
            img = picture(f)
        except ValueError as e:
            problems.append(str(e))
            continue
        found = detector(img, 0.4)
        things = [o for o in found if o[0] != "person"]
        if not things:
            problems.append(f"{f.filename}: " + ("only a person was found. Teaching specific people is not supported."
                                                 if found else "nothing clear was found. Try a closer picture."))
            continue
        # An animal or vehicle is almost always the subject, not the sofa it is on.
        label, _, box = max(things, key=lambda o: (o[0] in ANIMALS | VEHICLES, (o[2][2] - o[2][0]) * (o[2][3] - o[2][1])))
        crop = crop_of(img, box)
        k = min(1, 240 / max(crop.shape[:2]))
        pic = cv2.imencode(".jpg", cv2.resize(crop, None, fx=k, fy=k, interpolation=cv2.INTER_AREA))[1].tobytes()
        memory.teach(name, label, clip.image(crop), pic)
        done += 1
        kinds.append(label)
    return jsonify(learned=done, kinds=sorted(set(kinds)), problems=problems), 200 if done else 400


@web.get("/api/taught")
def taught():
    return jsonify(memory.taught())


@web.get("/taught/<int:i>.jpg")
def taught_pic(i):
    return Response(memory.taught_pic(i) or abort(404), mimetype="image/jpeg")


@web.post("/api/unteach")
def unteach():
    memory.unteach(str(request.get_json().get("name", "")))
    return jsonify(ok=True)


@web.get("/api/search")
def search():
    q, hours = request.args.get("q", "").strip()[:200], request.args.get("hours", 0, float)
    if not q:
        return jsonify(memory.recent())
    since = time.time() - hours * 3600 if hours else 0
    return jsonify(memory.search(clip.text([f"a photo of {q}"])[0], since))


@web.get("/sightings/<int:i>.jpg")
def sighting(i):
    return send_from_directory(memory.pics, f"{i}.jpg")


@web.post("/api/forget")
def forget():
    memory.forget_seen()
    return jsonify(ok=True)


@web.post("/api/ack")
def ack():
    r = urllib.request.Request(args.engine + "/api/ack", method="POST", headers={"X-Arivien-Action": "1"})
    urllib.request.urlopen(r, timeout=5).read()
    return jsonify(ok=True)


if __name__ == "__main__":
    detector = Detector(args.model or args.home / "models" / "rfdetr_m.onnx", args.cpu)
    print(f"[vision] detector ready on {detector.device}", flush=True)
    time.sleep(2)
    clip = Clip(args.home / "models" / "clip", not args.cpu)
    time.sleep(2)
    describer = MiniCPM(args.home)
    print("[vision] recognition ready, MiniCPM-V loading", flush=True)
    for job in (name_loop, describe_loop):
        threading.Thread(target=job, daemon=True).start()
    if CONFIG.exists():
        for d in json.loads(CONFIG.read_text()):
            cameras[d["slot"]] = Camera(**d)
    else:
        cameras[1] = Camera(1, "Webcam", 0)
        save()
    bus.connect_async("127.0.0.1", 1883)
    bus.loop_start()
    threading.Thread(target=detect_loop, args=(detector,), daemon=True).start()
    threading.Thread(target=engine_loop, daemon=True).start()
    print(f"[vision] live screen: http://localhost:{args.port}", flush=True)
    serve(web, host="127.0.0.1", port=args.port, threads=16, _quiet=True)
