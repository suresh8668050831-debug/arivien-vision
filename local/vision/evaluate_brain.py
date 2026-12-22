"""Check naming, search and descriptions on labelled COCO photos: python evaluate_brain.py HOME"""
import itertools, json, sys, time
from pathlib import Path
import cv2, numpy as np
from brain import Clip, MiniCPM
home = Path(sys.argv[1])
d = json.load(open(home / "eval/annotations/instances_val2017.json"))
names = {c["id"]: c["name"] for c in d["categories"]}
have = {int(p.stem): p for p in (home / "eval/img").glob("*.jpg")}
crops = []
for a in d["annotations"]:
    if a["image_id"] in have and not a["iscrowd"] and a["area"] > 5000 and names[a["category_id"]] in ("person", "bird", "cat", "dog", "bottle", "chair"):
        im = cv2.imread(str(have[a["image_id"]])); x, y, w, h = map(int, a["bbox"])
        crops.append((names[a["category_id"]], a["image_id"], im[y:y + h + 1, x:x + w + 1]))
gpu, cpu = Clip(home / "models/clip"), Clip(home / "models/clip", False)
print("graphics card vs CPU agreement:", round(float(gpu.image(crops[0][2]) @ cpu.image(crops[0][2])), 4))
t = time.time(); vec = np.stack([gpu.image(c[2]) for c in crops]); print(len(crops), "crops,", round((time.time() - t) / len(crops) * 1000), "ms each")
lab = np.array([c[0] for c in crops])
for q, want in (("a dog", "dog"), ("a cat", "cat"), ("a bird", "bird"), ("a bottle", "bottle"), ("a chair", "chair"), ("a person", "person")):
    top = lab[np.argsort(-(vec @ gpu.text([f"a photo of {q}"])[0]))[:10]]
    print(f"search '{q}': {np.mean(top == want):.0%} of the first 10 are right")
for k in ("cat", "dog", "bird"):  # different animals of one type, in different photos
    ix = [i for i in range(len(crops)) if lab[i] == k]
    s = np.array([vec[a] @ vec[b] for a, b in itertools.combinations(ix, 2) if crops[a][1] != crops[b][1]])
    print(f"two different {k}s mistaken for each other:", {lim: f"{np.mean(s >= lim):.1%}" for lim in (.75, .8, .82, .85, .88, .9)})
# The same animal under small changes: mirrored, darker, cropped, blurred.
def change(im):
    h, w = im.shape[:2]
    yield im[:, ::-1]; yield (im * .55).astype(np.uint8); yield im[: int(h * .75)]; yield im[int(h * .2):, int(w * .15):]; yield cv2.GaussianBlur(im, (0, 0), max(1, w / 90))
s = np.array([[vec[i] @ gpu.image(c.copy()) for c in change(crops[i][2])] for i in range(len(crops)) if lab[i] in ("cat", "dog", "bird")])
print("same animal still recognised:", {lim: f"{np.mean(s >= lim):.0%}" for lim in (.75, .8, .82, .85, .88, .9)})
kinds = [gpu.kind("bird", v) for v, l in zip(vec, lab) if l == "bird"]
print("bird types given:", [k and f"{k[0]} {k[1]:.0%}" for k in kinds][:24])
desc = MiniCPM(home, 9932)
while not desc.ready(): time.sleep(1)
for i in list(have)[:: max(1, len(have) // 6)][:6]:
    t = time.time(); print(i, sorted({names[a["category_id"]] for a in d["annotations"] if a["image_id"] == i}), "->", desc(cv2.imread(str(have[i]))), f"({time.time() - t:.1f}s)")
