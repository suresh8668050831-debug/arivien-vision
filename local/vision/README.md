# Arivien live screen (Windows PC, no Docker)

Watches webcams and CCTV (RTSP) cameras, recognises people, animals, vehicles
and objects, and raises restricted-area alerts through the Arivien engine.
Everything runs on this computer. Screen: http://localhost:8090

| Part | Used for |
|---|---|
| RF-DETR medium | Live detection (80 kinds of things) |
| CLIP ViT-B/16 | Search in plain words, bird types, things you teach it |
| MiniCPM-V 4.7 1B | Alert descriptions and questions about a picture |
| Arivien engine | Alert rules, tower light, alert log |

Alerts depend only on RF-DETR and fixed rules, never on MiniCPM-V.

## Try it on your PC

You need Windows 10 or 11, about 5 GB of free disk space, a webcam or CCTV
camera, and ideally a graphics card with 4 GB of memory. Without one it still
runs, but slowly.

1. Install [Python 3.13](https://www.python.org/downloads/) if you don't have it.
2. Install WSL Ubuntu if you don't have it: open PowerShell as administrator,
   run `wsl --install -d Ubuntu`, restart, then open Ubuntu once and choose a
   user name.
3. Get this branch: `git clone -b live-screen https://github.com/txrunx/arivien-vision.git`
4. In the `local` folder, double-click **install.bat**. It downloads about
   2.2 GB, checks every file, and can be run again if it stops.
5. Double-click **start.bat**. The page opens at http://localhost:8090.
   MiniCPM-V needs up to a minute more before it answers questions.

Your webcam starts as a restricted area, so an alert as soon as you appear is
correct. To stop, close the two Arivien windows.

If Windows warns about the .bat files, you can read them first: they only run
`install.ps1`, `setup-engine.sh`, `run-demo.sh` and `vision/app.py` from here.

### What to test, and what to send back

- Your pets and objects in **Test photos**: what did it get wrong?
- Walk in and out of a restricted area: was any alert missed or false?
- A real CCTV camera with **Add camera**: brand, model, and did it show a picture?
- Your graphics card, and the "checks/s" number under the picture.

Send wrong results with the photo only if you are happy to share it. Never post
camera addresses or passwords.

### Remove it

Delete the `arivien-webcam` folder in your Windows user folder, and
`~/arivien-run` inside Ubuntu.

## Known limits

- Not yet tested with a real CCTV camera.
- MiniCPM-V can be wrong or make things up. Do not use it for safety decisions.
- Taught names work best for dogs, birds and objects. Different cats look very
  alike to the model. Teaching specific people is deliberately not supported.
- No helmet or vest alerts. Those need a specially trained model.
- Two models must never use the graphics card at once from the same program
  (DirectML crashes the NVIDIA driver); `detector.GPU` guards this.

## Privacy

Alert pictures (latest 300) and sightings of people, animals and vehicles
(latest 3,000) are saved in `~/arivien-webcam`. Camera addresses, **including
CCTV passwords, are stored there unencrypted** in `cameras.json`. The screen only
opens on the computer it runs on. Check local rules before filming people.

## Accuracy tests

`evaluate.py` and `evaluate_brain.py` score the models on COCO val2017 photos.
They need `instances_val2017.json` in `~/arivien-webcam/eval/annotations`; run
`evaluate.py` first, as it downloads the photos.
