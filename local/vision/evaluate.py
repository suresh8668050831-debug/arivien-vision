"""Score models on labelled COCO photos: python evaluate.py HOME [n_images]"""
import json, random, sys, time, urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import cv2, numpy as np
from detector import Detector, COCO, iou
home = Path(sys.argv[1]); n = int(sys.argv[2]) if len(sys.argv) > 2 else 40
d = json.load(open(home / "eval/annotations/instances_val2017.json"))
names = {c["id"]: c["name"] for c in d["categories"]}
ann = {}
for a in d["annotations"]:
    ann.setdefault(a["image_id"], []).append(a)
def labels(i): return {names[a["category_id"]] for a in ann.get(i, [])}
random.seed(1); ids = sorted(ann); random.shuffle(ids); pick = []
for need in ({"bird"}, {"cat"}, {"dog"}, {"person"}, {"bottle"}):
    pick += [i for i in ids if need <= labels(i)][:n]
empty = [i for i in ids if "chair" in labels(i) and "person" not in labels(i)][: 2 * n]
pick = list(dict.fromkeys(pick + empty))
pics = home / "eval/img"; pics.mkdir(exist_ok=True)
def get(i):
    p = pics / f"{i:012}.jpg"
    if not p.exists():
        p.write_bytes(urllib.request.urlopen(f"http://images.cocodataset.org/val2017/{p.name}", timeout=30).read())
with ThreadPoolExecutor(12) as ex: list(ex.map(get, pick))
print(len(pick), "photos;", len(empty), "with chairs and no person")

class Tiny:  # the first version's model, for comparison
    def __init__(s, m):
        import onnxruntime as ort
        s.net = ort.InferenceSession(str(m), providers=["CPUExecutionProvider"]); s.device = "CPU"; g, st = [], []
        for k in (8, 16, 32):
            y, x = np.mgrid[0:416 // k, 0:416 // k]; g.append(np.stack((x, y), 2).reshape(-1, 2)); st.append(np.full(((416 // k) ** 2, 1), k))
        s.g, s.s = np.concatenate(g), np.concatenate(st)
    def __call__(s, img, conf=.3):
        h, w = img.shape[:2]; r = 416 / max(h, w); sm = cv2.resize(img, (int(w * r), int(h * r)))
        pad = np.full((416, 416, 3), 114, np.uint8); pad[:sm.shape[0], :sm.shape[1]] = sm
        o = s.net.run(None, {s.net.get_inputs()[0].name: pad.transpose(2, 0, 1)[None].astype(np.float32)})[0][0]
        xy, wh = (o[:, :2] + s.g) * s.s / r, np.exp(o[:, 2:4]) * s.s / r; out = []
        p = o[:, 4:5] * o[:, 5:]; c, q = p.argmax(1), p.max(1)
        for i in np.argsort(-q):
            if q[i] < conf: break
            b = (*(xy[i] - wh[i] / 2), *(xy[i] + wh[i] / 2))
            if all(iou(b, x[2]) < .6 for x in out): out.append((COCO[c[i]], float(q[i]), b))
        return out

models = [("first version (yolox_tiny)", Tiny(home / "yolox_tiny.onnx"), .45)]
for m in (sys.argv[3].split(",") if len(sys.argv) > 3 else ["rfdetr_m"]):
    det = Detector(home / f"models/{m}.onnx")
    models += [(m, det, .5), (m, det, .6)]
cache = {}
for name, det, conf in models:
    key = id(det)
    if key not in cache:
        imgs = {i: cv2.imread(str(pics / f"{i:012}.jpg")) for i in pick}
        det(imgs[pick[0]]); t = time.time(); cache[key] = {i: det(im) for i, im in imgs.items()}
        cache[key, "ms"] = (time.time() - t) / len(pick) * 1000
    res = {i: [o for o in v if o[1] >= conf] for i, v in cache[key].items()}
    line = []
    for lab in ("person", "bird", "cat", "dog", "bottle"):
        tp = fp = miss = 0
        for i in pick:
            gt = [a for a in ann[i] if names[a["category_id"]] == lab]
            big = [a for a in gt if not a["iscrowd"] and a["area"] > 1024]
            bx = lambda a: (a["bbox"][0], a["bbox"][1], a["bbox"][0] + a["bbox"][2], a["bbox"][1] + a["bbox"][3])
            left = list(big)
            for o in res[i]:
                if o[0] != lab: continue
                m = max(left, key=lambda a: iou(bx(a), o[2]), default=None)
                if m and iou(bx(m), o[2]) > .5: left.remove(m); tp += 1
                elif not any(iou(bx(a), o[2]) > .3 or a["iscrowd"] for a in gt): fp += 1
            miss += len(left)
        line.append(f"{lab}: right {tp/max(1,tp+fp):.0%} found {tp/max(1,tp+miss):.0%}")
    ghosts = sum(any(o[0] == "person" for o in res[i]) for i in empty)
    print(f"{name} @{conf} on {det.device} {cache[key,'ms']:.0f} ms | " + " | ".join(line) + f" | false person in {ghosts}/{len(empty)} chair photos")
