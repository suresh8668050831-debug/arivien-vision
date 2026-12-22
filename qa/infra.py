"""Test infrastructure for black-box / user-level QA of the Arivien engine.

Everything here runs the real thing: a real Mosquitto broker with a password,
the engine as a separate OS process started exactly as in production, real
HTTP servers standing in for Frigate / webhook / ntfy / WhatsApp, and a real
Chromium browser for the dashboard.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import httpx
import paho.mqtt.client as mqtt
import yaml

QA = Path(__file__).resolve().parent
ROOT = QA.parent
ENGINE_DIR = ROOT / "engine"
# The engine under test: the Rust release build (cargo build --release).
ENGINE_BIN = Path(os.environ.get("ARIVIEN_ENGINE_BIN", ENGINE_DIR / "target" / "release" / "arivien-engine"))
OUT = QA / "out"
EVID = OUT / "evidence"
MOSQUITTO = shutil.which("mosquitto") or "/usr/sbin/mosquitto"
MOSQ_PASSWD = shutil.which("mosquitto_passwd") or "/usr/bin/mosquitto_passwd"

BROKER_PORT = 18830
ENGINE_PORT = 18080
MOCK_PORT = 18999
MQTT_USER, MQTT_PASS = "arivien", "s3cret-pw"


def port_open(port: int, host="127.0.0.1") -> bool:
    with socket.socket() as s:
        s.settimeout(0.3)
        return s.connect_ex((host, port)) == 0


def wait_until(fn, timeout=10.0, step=0.1):
    """Poll fn() until truthy. Returns (value, seconds_waited)."""
    t0 = time.time()
    while True:
        try:
            v = fn()
        except Exception:
            v = None
        if v:
            return v, time.time() - t0
        if time.time() - t0 > timeout:
            return v, time.time() - t0
        time.sleep(step)


# --------------------------------------------------------------------- broker

class Broker:
    def __init__(self, port=BROKER_PORT):
        self.port = port
        self.dir = OUT / "broker"
        self.proc: subprocess.Popen | None = None

    def start(self):
        if self.proc and self.proc.poll() is None:
            return
        self.dir.mkdir(parents=True, exist_ok=True)
        pw = self.dir / "passwd"
        pw.unlink(missing_ok=True)
        subprocess.run([MOSQ_PASSWD, "-b", "-c", str(pw), MQTT_USER, MQTT_PASS], check=True,
                       capture_output=True)
        os.chmod(pw, 0o600)
        try:  # mosquitto drops root privileges to its own user and must read this
            shutil.chown(pw, "mosquitto", "mosquitto")
        except (LookupError, PermissionError):
            pass
        conf = self.dir / "m.conf"
        conf.write_text(f"listener {self.port} 127.0.0.1\nallow_anonymous false\npassword_file {pw}\n")
        self.proc = subprocess.Popen([MOSQUITTO, "-c", str(conf)], stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL)
        ok, _ = wait_until(lambda: port_open(self.port), 5)
        if not ok:
            raise RuntimeError("mosquitto did not start")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            self.proc.wait(5)
        wait_until(lambda: not port_open(self.port), 5)

    def kill(self):
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGKILL)
            self.proc.wait(5)
        wait_until(lambda: not port_open(self.port), 5)

    @property
    def running(self):
        return self.proc is not None and self.proc.poll() is None


class Pub:
    """Plays the part of Frigate on the broker."""

    def __init__(self, port=BROKER_PORT, user=MQTT_USER, password=MQTT_PASS, client_id="qa-frigate"):
        self.c = mqtt.Client(mqtt.CallbackAPIVersion.VERSION2, client_id=client_id)
        self.c.username_pw_set(user, password)
        self.c.connect("127.0.0.1", port)
        self.c.loop_start()

    def pub(self, topic, payload, retain=False, qos=1):
        info = self.c.publish(topic, payload, qos=qos, retain=retain)
        info.wait_for_publish(5)

    def clear_retained(self, topic):
        self.pub(topic, b"", retain=True)

    def close(self):
        self.c.loop_stop()
        self.c.disconnect()


# ------------------------------------------------------------- mock HTTP

JPEG = bytes.fromhex("ffd8ffe000104a46494600010100000100010000ffd9")


class MockHTTP:
    """One server standing in for Frigate API, webhook, ntfy and WhatsApp.

    mode: ok | 500 | slow | hang ; `down()` closes the socket entirely.
    """

    def __init__(self, port=MOCK_PORT):
        self.port = port
        self.requests: list[dict] = []
        self.mode = "ok"
        self.slow_seconds = 20
        self.snapshot_mode = "ok"
        self.server = None
        self.lock = threading.Lock()

    def up(self):
        if self.server:
            return
        mock = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def _handle(self):
                n = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(n) if n else b""
                rec = {"t": time.time(), "method": self.command, "path": self.path,
                       "headers": dict(self.headers), "body": body}
                with mock.lock:
                    mock.requests.append(rec)
                if self.path.startswith("/api/") and self.path.split("?")[0].endswith("latest.jpg"):
                    if mock.snapshot_mode != "ok":
                        self.send_response(503); self.end_headers(); return
                    self.send_response(200)
                    self.send_header("Content-Type", "image/jpeg")
                    self.send_header("Content-Length", str(len(JPEG)))
                    self.end_headers(); self.wfile.write(JPEG); return
                if mock.mode == "500":
                    self.send_response(500); self.end_headers(); self.wfile.write(b"boom"); return
                if mock.mode == "slow":
                    time.sleep(mock.slow_seconds)
                if mock.mode == "hang":
                    time.sleep(3600)
                out = b"{}"
                if self.path.endswith("/media"):
                    out = b'{"id":"MEDIA123"}'
                elif self.path.endswith("/messages"):
                    out = b'{"messages":[{"id":"wamid.1"}]}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(out)))
                self.end_headers(); self.wfile.write(out)

            do_GET = do_POST = do_PUT = _handle

        self.server = ThreadingHTTPServer(("127.0.0.1", self.port), H)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def down(self):
        if self.server:
            self.server.shutdown()
            self.server.server_close()
            self.server = None

    def reset(self):
        with self.lock:
            self.requests.clear()
        self.mode = "ok"
        self.snapshot_mode = "ok"

    def find(self, path_part, method=None):
        with self.lock:
            return [r for r in self.requests if path_part in r["path"]
                    and (method is None or r["method"] == method)]

    def webhooks(self):
        out = []
        for r in self.find("/hook", "POST"):
            try:
                out.append(json.loads(r["body"]))
            except ValueError:
                pass
        return out


# ------------------------------------------------------------------ engine

def base_cfg(name: str, **over) -> dict:
    db = OUT / "db" / f"{name}.db"
    db.parent.mkdir(parents=True, exist_ok=True)
    db.unlink(missing_ok=True)  # every test case starts with an empty alert history
    cfg = {
        "site_name": "QA Workshop",
        "timezone": "Asia/Kolkata",
        "database": str(OUT / "db" / f"{name}.db"),
        "mqtt": {"host": "127.0.0.1", "port": BROKER_PORT, "username": MQTT_USER,
                 "password": MQTT_PASS, "topic_prefix": "frigate"},
        "frigate": {"api_url": f"http://127.0.0.1:{MOCK_PORT}", "ui_url": "http://192.168.1.50:8971"},
        "tower": {"driver": "mock", "buzzer_seconds": 2},
        "notify": {"cooldown_seconds": 0, "notify_on_clear": True, "attach_snapshot": True,
                   "retry_delays": [1, 2, 4],
                   "webhook": {"url": f"http://127.0.0.1:{MOCK_PORT}/hook"}},
        "frigate_offline": {"enabled": True, "trigger_after": 3, "clear_after": 1, "startup_grace": 5},
        "broker_link": {"enabled": True, "trigger_after": 3, "clear_after": 1},
        "rules": [
            {"id": "tray_check", "name": "Wrong bottle in white tray", "type": "classification",
             "camera": "bench", "model": "white_tray", "bad_states": ["wrong_item"],
             "good_states": ["correct"], "trigger_after": 2, "clear_after": 2, "severity": "critical"},
            {"id": "packing_absence", "name": "Packing station unmanned", "type": "absence",
             "camera": "bench", "zone": "packing_station", "trigger_after": 4, "clear_after": 2},
            {"id": "stockroom_entry", "name": "Stockroom entry", "type": "restricted_zone",
             "camera": "stockroom", "zone": "stockroom_floor", "trigger_after": 1, "clear_after": 2,
             "severity": "critical"},
        ],
    }
    for k, v in over.items():
        cfg[k] = v
    return cfg


class Engine:
    def __init__(self, name: str, cfg: dict | None = None, port=ENGINE_PORT, raw_config: str | None = None,
                 env: dict | None = None, config_path: str | None = None):
        self.name = name
        self.port = port
        (OUT / "db").mkdir(parents=True, exist_ok=True)
        (OUT / "cfg").mkdir(parents=True, exist_ok=True)
        (OUT / "logs").mkdir(parents=True, exist_ok=True)
        self.cfg_path = Path(config_path) if config_path else OUT / "cfg" / f"{name}.yml"
        if config_path is None:
            if raw_config is not None:
                self.cfg_path.write_text(raw_config)
            else:
                self.cfg_path.write_text(yaml.safe_dump(cfg or base_cfg(name), allow_unicode=True))
        self.log_path = OUT / "logs" / f"{name}.log"
        self.log_path.write_bytes(b"")  # each test case starts with a fresh log
        self.env = env or {}
        self.proc: subprocess.Popen | None = None
        self.url = f"http://127.0.0.1:{port}"

    def start(self, wait=True, timeout=10):
        env = {**os.environ, **self.env}
        self._log = open(self.log_path, "ab")
        self.proc = subprocess.Popen(
            [str(ENGINE_BIN), "--config", str(self.cfg_path), "--port", str(self.port),
             "--host", "127.0.0.1"],
            cwd=ENGINE_DIR, stdout=self._log, stderr=subprocess.STDOUT, env=env)
        if wait:
            ok, _ = wait_until(self.healthy, timeout)
            if not ok:
                raise RuntimeError(f"engine {self.name} not healthy:\n{self.log()[-2000:]}")
        return self

    def healthy(self):
        try:
            return httpx.get(self.url + "/healthz", timeout=1).status_code == 200
        except httpx.HTTPError:
            return False

    def wait_exit(self, timeout=10):
        try:
            return self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            return None

    def status(self):
        return httpx.get(self.url + "/api/status", timeout=3).json()

    def rule(self, rid):
        return next(r for r in self.status()["rules"] if r["id"] == rid)

    def active_ids(self):
        return sorted(a["rule_id"] for a in self.status()["active"])

    def tower(self):
        return self.status()["tower"]

    def api(self, method, path, **kw):
        return httpx.request(method, self.url + path, timeout=5, **kw)

    def log(self):
        try:
            return self.log_path.read_text(errors="replace")
        except FileNotFoundError:
            return ""

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(8)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(3)
        wait_until(lambda: not port_open(self.port), 5)

    def kill9(self):
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGKILL)
            self.proc.wait(5)
        wait_until(lambda: not port_open(self.port), 5)

    def __enter__(self):
        if self.proc is None or self.proc.poll() is not None:
            self.start()
        return self

    def __exit__(self, *exc):
        self.stop()


# ------------------------------------------------------------------ browser

def browser(steps: list[dict], viewport=(1280, 900), timeout=60) -> dict:
    """Run a scripted browser session (see ui.js). Returns its JSON result."""
    spec = {"viewport": {"width": viewport[0], "height": viewport[1]}, "steps": steps}
    p = subprocess.run(["node", str(QA / "ui.js")], input=json.dumps(spec), capture_output=True,
                       text=True, timeout=timeout, cwd=QA)
    if p.returncode != 0:
        raise RuntimeError(f"browser failed: {p.stderr[-1500:]}")
    return json.loads(p.stdout)
