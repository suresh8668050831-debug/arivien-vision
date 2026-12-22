"""Object detection plus tracking. No network access; runs on the local GPU/CPU."""
import threading
from pathlib import Path

import cv2
import numpy as np
import onnxruntime as ort

COCO = ("person,bicycle,car,motorcycle,airplane,bus,train,truck,boat,traffic light,fire hydrant,"
        "stop sign,parking meter,bench,bird,cat,dog,horse,sheep,cow,elephant,bear,zebra,giraffe,"
        "backpack,umbrella,handbag,tie,suitcase,frisbee,skis,snowboard,sports ball,kite,baseball bat,"
        "baseball glove,skateboard,surfboard,tennis racket,bottle,wine glass,cup,fork,knife,spoon,bowl,"
        "banana,apple,sandwich,orange,broccoli,carrot,hot dog,pizza,donut,cake,chair,couch,potted plant,"
        "bed,dining table,toilet,tv,laptop,mouse,remote,keyboard,cell phone,microwave,oven,toaster,sink,"
        "refrigerator,book,clock,vase,scissors,teddy bear,hair drier,toothbrush").split(",")
ANIMALS = {"bird", "cat", "dog", "horse", "sheep", "cow", "elephant", "bear", "zebra", "giraffe"}


# Shared by every model: two running at once crash the NVIDIA driver (DirectML).
GPU = threading.Lock()


def iou(a, b):
    x0, y0 = max(a[0], b[0]), max(a[1], b[1])
    x1, y1 = min(a[2], b[2]), min(a[3], b[3])
    inter = max(0, x1 - x0) * max(0, y1 - y0)
    area = (a[2] - a[0]) * (a[3] - a[1]) + (b[2] - b[0]) * (b[3] - b[1]) - inter
    return inter / area if area > 0 else 0


# RF-DETR numbers its classes with COCO's original ids, which have gaps.
GAPS = {12, 26, 29, 30, 45, 66, 68, 69, 71, 83}
COCO91 = dict(zip([i for i in range(1, 91) if i not in GAPS], COCO))
MEAN = np.array([0.485, 0.456, 0.406], np.float32).reshape(3, 1, 1)
STD = np.array([0.229, 0.224, 0.225], np.float32).reshape(3, 1, 1)


class Detector:
    """RF-DETR or D-FINE (both Apache-2.0) as ONNX: every query gives one best class."""

    def __init__(self, model, cpu=False):
        self.rf = "rfdetr" in Path(model).name
        opts = ort.SessionOptions()
        opts.log_severity_level = 3
        opts.intra_op_num_threads = 2
        opts.inter_op_num_threads = 1
        have, want = ort.get_available_providers(), ["CPUExecutionProvider"]
        if not cpu and "CUDAExecutionProvider" in have:
            ort.preload_dlls(directory="")
            want.insert(0, "CUDAExecutionProvider")
        elif not cpu and "DmlExecutionProvider" in have and self.rf:
            # D-FINE silently returns nothing on DirectML, so it is never used there.
            opts.enable_mem_pattern = False
            want.insert(0, ("DmlExecutionProvider", {"performance_preference": "high_performance"}))
        self.net = ort.InferenceSession(str(model), opts, providers=want)
        self.device = "CPU" if self.net.get_providers()[0].startswith("CPU") else "GPU"
        self.input = self.net.get_inputs()[0].name
        self.size = 576 if self.rf else 640

    def __call__(self, img, conf=0.3):
        """Return [(label, score, (x0, y0, x1, y1))], best first, in pixels of img."""
        h, w = img.shape[:2]
        rgb = cv2.cvtColor(cv2.resize(img, (self.size, self.size)), cv2.COLOR_BGR2RGB)
        blob = rgb.transpose(2, 0, 1).astype(np.float32) / 255
        if self.rf:
            blob = (blob - MEAN) / STD
        with GPU:
            logits, boxes = self.net.run(["logits", "pred_boxes"], {self.input: blob[None]})
        prob = 1 / (1 + np.exp(-logits[0]))
        cls, score = prob.argmax(1), prob.max(1)
        out = []
        for i in np.argsort(-score):
            if score[i] < conf:
                break
            label = COCO91.get(int(cls[i])) if self.rf else COCO[cls[i]]
            if not label:
                continue
            cx, cy, bw, bh = boxes[0][i]
            box = (max(0, (cx - bw / 2) * w), max(0, (cy - bh / 2) * h),
                   min(w, (cx + bw / 2) * w), min(h, (cy + bh / 2) * h))
            # One object gets one label: the strongest class wins, so a chair
            # is not also reported as a weak "person" on the same spot.
            if all(iou(box, o[2]) < 0.75 for o in out):
                out.append((label, float(score[i]), tuple(map(float, box))))
        return out


class Tracker:
    """Follows objects between frames. An object only counts once it has been
    seen several times with good confidence, which removes one-frame mistakes."""

    def __init__(self, start=0.6, keep=0.4, hits=3, hold=0.8):
        self.start, self.keep, self.hits, self.hold = start, keep, hits, hold
        self.tracks, self.next_id = [], 1

    def update(self, found, now):
        free = [t for t in self.tracks]
        for label, score, box in found:
            if score < self.keep:
                continue
            best = max((t for t in free if t["label"] == label), default=None,
                       key=lambda t: iou(t["box"], box))
            if best and iou(best["box"], box) > 0.25:
                free.remove(best)
                best.update(box=box, seen=now, hits=best["hits"] + 1,
                            score=0.7 * best["score"] + 0.3 * score)
                best["peak"] += score >= self.start
            elif score >= self.start:
                self.tracks.append(dict(id=self.next_id, label=label, score=score, box=box,
                                        seen=now, hits=1, peak=1))
                self.next_id += 1
        self.tracks = [t for t in self.tracks if now - t["seen"] < self.hold]
        return [t for t in self.tracks if t["peak"] >= self.hits]
