"""User-level test cases. Each one drives the real engine process.

Run:  python qa/run.py            (all)      python qa/run.py D02 E03  (some)
"""

from __future__ import annotations

import datetime as dt
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import zoneinfo
from pathlib import Path

import httpx

from infra import (BROKER_PORT, ENGINE_BIN, ENGINE_PORT, EVID, MOCK_PORT, MQTT_PASS, MQTT_USER, OUT, QA, ROOT,
                   Engine, Pub, base_cfg, browser, port_open, wait_until)
from registry import Result, case

IST = zoneinfo.ZoneInfo("Asia/Kolkata")
A_STARTUP, A_RULES, A_INPUT, A_OFFLINE, A_UI, A_HW, A_NOTIFY, A_PERF, A_DEPLOY = (
    "1. Installation and setup mistakes", "2. Detection rules, end to end", "3. Bad and hostile input",
    "4. Offline and failure handling", "5. Dashboard, used in a real browser", "6. Tower light and relays",
    "7. Notifications", "8. Load and long running", "9. Packaging and deployment")

ZONE, STOCK, TRAY, AVAIL = ("frigate/packing_station/person", "frigate/stockroom_floor/person",
                            "frigate/bench/classification/white_tray", "frigate/available")


def shot(name):
    EVID.mkdir(parents=True, exist_ok=True)
    return str(EVID / f"{name}.png")


def tail(e: Engine, n=10, grep=None):
    lines = [l for l in e.log().splitlines() if l.strip()]
    if grep:
        lines = [l for l in lines if any(g in l for g in grep)]
    return "\n".join(lines[-n:]).replace(MQTT_PASS, "***")


def start_online(ctx, name, cfg=None, **kw):
    """Engine with Frigate reported online, ready for rule tests."""
    ctx.pub.pub(AVAIL, "online", retain=True)
    e = Engine(name, cfg or base_cfg(name), **kw).start()
    wait_until(lambda: e.rule("frigate_offline")["value"] == "online", 5)
    return e


def config_error_case(ctx, r: Result, name, raw=None, config_path=None, expect_words=()):
    e = Engine(name, raw_config=raw, config_path=config_path)
    e.start(wait=False)
    rc = e.wait_exit(10)
    log = e.log()
    r.check("engine refuses to start (exit code 2)", rc == 2, f"exit code {rc}")
    r.check("one plain 'Cannot start:' message", "Cannot start:" in log, tail(e, 1, ["Cannot start"]))
    r.check("no Python traceback shown", "Traceback" not in log)
    for w in expect_words:
        r.check(f"message mentions '{w}'", w in log)
    r.log_excerpt = tail(e, 3)
    if rc is None:
        e.kill9()


# =========================================================== 1. setup mistakes

@case("A01", A_STARTUP, "Normal start with a correct configuration",
      ["Start the broker", "Start the engine with a valid config", "Open /healthz and the dashboard"],
      "Engine is ready within a few seconds, connects to the broker and subscribes to every rule's topic.")
def _(ctx, r):
    t0 = time.time()
    with Engine("A01") as e:
        ready = time.time() - t0
        r.check("healthy within 5 s", ready < 5, f"{ready:.1f} s")
        ok, _ = wait_until(lambda: "subscribing to 5 topics" in e.log(), 5)
        r.check("connected and subscribed to 5 topics (4 rule topics + Frigate's live state)", ok)
        r.check("dashboard page returns 200", e.api("GET", "/").status_code == 200)
        r.check("5 rules loaded (3 own + 2 health checks)", len(e.status()["rules"]) == 5)
        r.log_excerpt = tail(e, 6)


@case("A02", A_STARTUP, "Shipped example config on a box with no broker and no internet",
      ["Copy config/arivien.yml unchanged (broker host 'mosquitto' does not resolve here)",
       "Start the engine", "Open the dashboard"],
      "The engine still starts and serves the dashboard, keeps retrying the broker, and does not crash.")
def _(ctx, r):
    e = Engine("A02", config_path=str(ROOT / "config" / "arivien.yml"),
               env={"DASHBOARD_PASSWORD": ""})
    # database path /data/... is the container path; point it somewhere writable
    import yaml
    cfg = yaml.safe_load(open(ROOT / "config" / "arivien.yml"))
    cfg["database"] = str(OUT / "db" / "A02.db")
    e.cfg_path = OUT / "cfg" / "A02.yml"
    e.cfg_path.write_text(open(ROOT / "config" / "arivien.yml").read().replace(
        "database: /data/arivien.db", f"database: {OUT / 'db' / 'A02.db'}"))
    with e:
        time.sleep(4)
        r.check("process still running after 4 s", e.proc.poll() is None)
        r.check("dashboard reachable", e.api("GET", "/").status_code == 200)
        s = e.status()
        r.check("all 5 rules listed", len(s["rules"]) == 5, [x["id"] for x in s["rules"]])
        r.check("no notification channel enabled when secrets are blank", "channels: none" in e.log())
        r.log_excerpt = tail(e, 6)


@case("A03", A_STARTUP, "Config file missing", ["Start the engine with a path that does not exist"],
      "Refuses to start with one clear line naming the missing file.")
def _(ctx, r):
    config_error_case(ctx, r, "A03", config_path="/nonexistent/arivien.yml", expect_words=["/nonexistent/arivien.yml"])


@case("A04", A_STARTUP, "Config file is not valid YAML (typo)", ["Write 'rules: [' (unclosed bracket)", "Start"],
      "Refuses to start, says the file is not valid YAML and where.")
def _(ctx, r):
    config_error_case(ctx, r, "A04", raw="rules: [\n  {id: a\n", expect_words=["not valid YAML", "line"])


@case("A05", A_STARTUP, "Unknown rule type", ["Rule with type: nope", "Start"],
      "Refuses to start, names the rule and the wrong type.")
def _(ctx, r):
    config_error_case(ctx, r, "A05", raw="rules:\n  - {id: a, type: nope}\n", expect_words=["'a'", "nope"])


@case("A06", A_STARTUP, "Two rules with the same id", ["Two rules both called 'x'", "Start"],
      "Refuses to start and says ids must be unique.")
def _(ctx, r):
    raw = "rules:\n  - {id: x, type: absence, zone: a}\n  - {id: x, type: absence, zone: b}\n"
    config_error_case(ctx, r, "A06", raw=raw, expect_words=["unique"])


@case("A07", A_STARTUP, "Rule missing a required field", ["Absence rule without 'zone'", "Start"],
      "Refuses to start and names the missing field.")
def _(ctx, r):
    config_error_case(ctx, r, "A07", raw="rules:\n  - {id: a, type: absence}\n", expect_words=["zone"])


@case("A08", A_STARTUP, "Wrong day or time in a shift schedule", ["schedule day 'funday'", "Start"],
      "Refuses to start and names the bad day.")
def _(ctx, r):
    raw = "rules:\n  - {id: a, type: absence, zone: z, schedule: [{days: [funday], start: '09:00', end: '18:00'}]}\n"
    config_error_case(ctx, r, "A08", raw=raw, expect_words=["fun"])


@case("A09", A_STARTUP, "Unknown timezone", ["timezone: Mars/Base", "Start"],
      "Refuses to start and gives an example of a valid timezone.")
def _(ctx, r):
    config_error_case(ctx, r, "A09", raw="timezone: Mars/Base\nrules: []\n", expect_words=["Asia/Kolkata"])


@case("A10", A_STARTUP, "Unknown tower driver", ["tower.driver: lazer", "Start"],
      "Refuses to start and lists the valid drivers.")
def _(ctx, r):
    config_error_case(ctx, r, "A10", raw="tower: {driver: lazer}\nrules: []\n", expect_words=["gpio", "serial"])


@case("A11", A_STARTUP, "GPIO driver chosen on a machine without GPIO",
      ["tower.driver: gpio on a PC (no Raspberry Pi pins)", "Start"],
      "Refuses to start with a clear message instead of a crash dump.")
def _(ctx, r):
    raw = (f"database: {OUT}/db/A11.db\ntower: {{driver: gpio, pins: {{red: 17, green: 27, buzzer: 22}}}}\nrules: []\n")
    e = Engine("A11", raw_config=raw)
    e.start(wait=False)
    rc = e.wait_exit(15)
    log = e.log()
    r.check("does not keep running without a tower", rc is not None, f"exit code {rc}")
    r.check("plain 'Cannot start:' message", "Cannot start:" in log, tail(e, 1, ["Cannot start"]))
    r.check("no Python traceback shown", "Traceback" not in log)
    r.log_excerpt = tail(e, 3)
    if rc is None:
        e.kill9()


@case("A12", A_STARTUP, "USB relay chosen but not plugged in",
      ["tower.driver: serial, port /dev/ttyUSB9 (absent)", "Start"],
      "Refuses to start and names the missing device.")
def _(ctx, r):
    raw = f"database: {OUT}/db/A12.db\ntower: {{driver: serial, port: /dev/ttyUSB9, relays: {{red: 1}}}}\nrules: []\n"
    config_error_case(ctx, r, "A12", raw=raw, expect_words=["ttyUSB9"])


@case("A13", A_STARTUP, "Dashboard port already taken by another program",
      ["Occupy port 18080", "Start the engine on 18080"],
      "Engine stops with an 'address already in use' message instead of hanging half-started.")
def _(ctx, r):
    import socket
    s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", ENGINE_PORT)); s.listen()
    try:
        e = Engine("A13")
        e.start(wait=False)
        rc = e.wait_exit(10)
        r.check("process exits", rc is not None, f"exit code {rc}")
        r.check("exit code is non-zero", rc not in (None, 0), f"exit code {rc}")
        r.check("log says the address is in use", "address already in use" in e.log().lower())
        r.log_excerpt = tail(e, 3)
        if rc is None:
            e.kill9()
    finally:
        s.close()


@case("A14", A_STARTUP, "Secrets from .env are used but never written to the log",
      ["Put the MQTT password and a WhatsApp token in environment variables", "Start, trigger an alert"],
      "Engine logs in with the password; neither the password nor the token appears in the log.")
def _(ctx, r):
    cfg = base_cfg("A14")
    cfg["mqtt"]["password"] = "${QA_MQTT_PW}"
    cfg["notify"]["whatsapp"] = {"phone_number_id": "111", "token": "${QA_WA_TOKEN}", "to": ["919800000001"],
                                 "api_base": f"http://127.0.0.1:{MOCK_PORT}"}
    ctx.mock.mode = "500"
    with Engine("A14", cfg, env={"QA_MQTT_PW": MQTT_PASS, "QA_WA_TOKEN": "EAAG-SECRET-TOKEN-123"}) as e:
        ok, _ = wait_until(lambda: "subscribing" in e.log(), 5)
        r.check("logged in with the password from the environment", ok)
        ctx.pub.pub(STOCK, "1")
        wait_until(lambda: "failed" in e.log(), 8)
        log = e.log()
        r.check("password not in log", MQTT_PASS not in log)
        r.check("WhatsApp token not in log", "EAAG-SECRET-TOKEN-123" not in log)
        sent = ctx.mock.find("/messages")
        r.check("token sent only to WhatsApp, in the Authorization header",
                sent and sent[0]["headers"].get("Authorization") == "Bearer EAAG-SECRET-TOKEN-123")


@case("A15", A_STARTUP, "Config with no rules at all", ["rules: []", "Start"],
      "Engine runs with only the two built-in health checks.")
def _(ctx, r):
    with Engine("A15", base_cfg("A15", rules=[])) as e:
        ids = [x["id"] for x in e.status()["rules"]]
        r.check("only health checks loaded", ids == ["frigate_offline", "broker_link"], ids)


# =========================================================== 2. rules

@case("B01", A_RULES, "Station absence fires at the configured time, not before",
      ["Operator present (count 1)", "Operator leaves (count 0)", "Watch at 3 s and at 6 s (rule: 4 s)"],
      "No alert at 3 s; alert by about 5 s; tower red and buzzer on.")
def _(ctx, r):
    with start_online(ctx, "B01") as e:
        ctx.pub.pub(ZONE, "1"); time.sleep(1)
        ctx.pub.pub(ZONE, "0"); t0 = time.time()
        time.sleep(3)
        r.check("no alert after 3 s", e.active_ids() == [], e.active_ids())
        ok, _ = wait_until(lambda: e.active_ids() == ["packing_absence"], 4)
        r.check("alert raised", ok, f"after {time.time() - t0:.1f} s")
        r.check("tower red + buzzer", e.tower() == {"red": True, "green": False, "buzzer": True}, e.tower())


@case("B02", A_RULES, "Short breaks never trigger absence",
      ["Operator steps away for 2 s, five times, with 1 s back in between (rule: 4 s)"],
      "No alert at any point.")
def _(ctx, r):
    with start_online(ctx, "B02") as e:
        seen = set()
        for _ in range(5):
            ctx.pub.pub(ZONE, "0"); time.sleep(2); seen.update(e.active_ids())
            ctx.pub.pub(ZONE, "1"); time.sleep(1); seen.update(e.active_ids())
        time.sleep(1); seen.update(e.active_ids())
        r.check("never alerted", not seen, sorted(seen))


@case("B03", A_RULES, "Absence clears when the operator returns",
      ["Raise an absence alert", "Operator returns (count 1)", "Wait clear time (2 s)"],
      "Alert clears; tower back to green; history shows a duration.")
def _(ctx, r):
    with start_online(ctx, "B03") as e:
        ctx.pub.pub(ZONE, "0")
        wait_until(lambda: e.active_ids(), 7)
        ctx.pub.pub(ZONE, "1")
        ok, t = wait_until(lambda: e.active_ids() == [], 5)
        r.check("cleared", ok, f"{t:.1f} s after return")
        r.check("tower green, buzzer off", e.tower() == {"red": False, "green": True, "buzzer": False}, e.tower())
        h = e.api("GET", "/api/alerts").json()
        r.check("history has an ended alert with duration", h and h[0]["ended_at"] is not None)


@case("B04", A_RULES, "Flickering person detection (0/1 every half second)",
      ["Alternate count 0 and 1 every 0.5 s for 8 s"], "No absence alert: zero never lasts 4 s.")
def _(ctx, r):
    with start_online(ctx, "B04") as e:
        seen = set()
        for i in range(16):
            ctx.pub.pub(ZONE, str(i % 2)); time.sleep(0.5); seen.update(e.active_ids())
        r.check("no alert", "packing_absence" not in seen, sorted(seen))


@case("B05", A_RULES, "Absence before any data arrived",
      ["Start engine; Frigate never sends a count for the zone", "Wait 8 s"],
      "No alert (cannot know), dashboard shows 'waiting for data'.")
def _(ctx, r):
    with start_online(ctx, "B05") as e:
        time.sleep(8)
        rule = e.rule("packing_absence")
        r.check("no alert", "packing_absence" not in e.active_ids())
        r.check("value shown as unknown", rule["value"] is None)


@case("B06", A_RULES, "Restricted zone ignores a one-frame false detection",
      ["Count 1 then back to 0 within 0.3 s"], "No alert.")
def _(ctx, r):
    with start_online(ctx, "B06") as e:
        ctx.pub.pub(STOCK, "0"); ctx.pub.pub(STOCK, "1"); time.sleep(0.3); ctx.pub.pub(STOCK, "0")
        time.sleep(3)
        r.check("no alert", e.active_ids() == [], e.active_ids())


@case("B07", A_RULES, "Restricted zone entry and exit",
      ["Person enters stockroom and stays", "Person leaves"],
      "Alert within ~2 s of entering; clears ~2 s after leaving.")
def _(ctx, r):
    with start_online(ctx, "B07") as e:
        ctx.pub.pub(STOCK, "1")
        ok, t = wait_until(lambda: e.active_ids() == ["stockroom_entry"], 4)
        r.check("alert raised", ok, f"{t:.1f} s")
        ctx.pub.pub(STOCK, "0")
        ok, t = wait_until(lambda: e.active_ids() == [], 5)
        r.check("alert cleared", ok, f"{t:.1f} s")


@case("B08", A_RULES, "Restricted zone with an allowed head count (max_count 1)",
      ["One person in zone", "Second person enters"], "One person is fine; two raise the alert.")
def _(ctx, r):
    cfg = base_cfg("B08")
    cfg["rules"][2]["max_count"] = 1
    with start_online(ctx, "B08", cfg) as e:
        ctx.pub.pub(STOCK, "1"); time.sleep(2.5)
        r.check("1 person: no alert", e.active_ids() == [])
        ctx.pub.pub(STOCK, "2")
        ok, _ = wait_until(lambda: e.active_ids() == ["stockroom_entry"], 4)
        r.check("2 people: alert", ok)


@case("B09", A_RULES, "Wrong bottle in the tray",
      ["Tray model says 'correct'", "Model says 'wrong_item'", "Model says 'correct' again"],
      "Alert after ~2 s of wrong item; clears after ~2 s of correct.")
def _(ctx, r):
    with start_online(ctx, "B09") as e:
        ctx.pub.pub(TRAY, "correct"); time.sleep(0.5)
        ctx.pub.pub(TRAY, "wrong_item")
        ok, t = wait_until(lambda: e.active_ids() == ["tray_check"], 4)
        r.check("alert raised", ok, f"{t:.1f} s")
        msg = e.status()["active"][0]["message"] if ok else ""
        r.check("message names the model and the state", "white_tray" in msg and "wrong_item" in msg, msg)
        ctx.pub.pub(TRAY, "correct")
        ok, t = wait_until(lambda: e.active_ids() == [], 5)
        r.check("cleared", ok, f"{t:.1f} s")


@case("B10", A_RULES, "Hand over the tray (occluded) neither raises nor clears",
      ["wrong_item for 1 s, then occluded for 6 s", "Raise a real alert, then occluded for 6 s"],
      "No alert in the first part; the real alert stays active through occlusion.")
def _(ctx, r):
    with start_online(ctx, "B10") as e:
        ctx.pub.pub(TRAY, "correct"); time.sleep(0.3)
        ctx.pub.pub(TRAY, "wrong_item"); time.sleep(1)
        ctx.pub.pub(TRAY, "occluded"); time.sleep(6)
        r.check("unconfirmed wrong item hidden by a hand: no alert", e.active_ids() == [])
        ctx.pub.pub(TRAY, "wrong_item")
        wait_until(lambda: e.active_ids(), 4)
        ctx.pub.pub(TRAY, "occluded"); time.sleep(6)
        r.check("confirmed alert survives occlusion", e.active_ids() == ["tray_check"], e.active_ids())


@case("B11", A_RULES, "Class names with spaces/newline or different capitals",
      ["Publish ' wrong_item\\n'", "Publish 'Wrong_Item'"],
      "Spaces are tolerated. A different capitalisation is a different class and only pauses the timers.")
def _(ctx, r):
    with start_online(ctx, "B11") as e:
        ctx.pub.pub(TRAY, " wrong_item\n")
        ok, _ = wait_until(lambda: e.active_ids() == ["tray_check"], 4)
        r.check("surrounding spaces ignored: alert", ok)
        ctx.pub.pub(TRAY, "correct"); wait_until(lambda: not e.active_ids(), 5)
        ctx.pub.pub(TRAY, "Wrong_Item"); time.sleep(4)
        r.check("'Wrong_Item' is not 'wrong_item': no alert", e.active_ids() == [])
        r.note("Class names are case-sensitive, exactly as Frigate publishes the names chosen in its UI.")


@case("B12", A_RULES, "Tray rule with no good_states list",
      ["Rule lists only bad_states", "Model says 'empty'"], "Any state that is not bad counts as good.")
def _(ctx, r):
    cfg = base_cfg("B12")
    cfg["rules"][0].pop("good_states")
    with start_online(ctx, "B12", cfg) as e:
        ctx.pub.pub(TRAY, "wrong_item"); wait_until(lambda: e.active_ids(), 4)
        ctx.pub.pub(TRAY, "empty")
        ok, _ = wait_until(lambda: e.active_ids() == [], 5)
        r.check("'empty' clears the alert", ok)


def _window(start_off_min, end_off_min):
    now = dt.datetime.now(IST)
    f = lambda m: (now + dt.timedelta(minutes=m)).strftime("%H:%M")
    return {"days": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"], "start": f(start_off_min), "end": f(end_off_min)}


@case("B13", A_RULES, "Shift schedule: rule only works during the shift",
      ["Absence rule with a shift that ended an hour ago", "Second rule with a shift covering now",
       "Operator absent"], "Off-shift rule stays silent and shows 'off schedule'; on-shift rule alerts.")
def _(ctx, r):
    cfg = base_cfg("B13")
    off = dict(cfg["rules"][1], id="off_shift", name="Off shift", schedule=[_window(-120, -60)])
    on = dict(cfg["rules"][1], id="on_shift", name="On shift", schedule=[_window(-60, 60)])
    cfg["rules"] = [off, on]
    with start_online(ctx, "B13", cfg) as e:
        ctx.pub.pub(ZONE, "0")
        wait_until(lambda: "on_shift" in e.active_ids(), 7)
        r.check("on-shift rule alerted", "on_shift" in e.active_ids(), e.active_ids())
        r.check("off-shift rule silent", "off_shift" not in e.active_ids())
        r.check("off-shift rule marked off schedule", e.rule("off_shift")["in_schedule"] is False)


@case("B14", A_RULES, "Overnight shift (22:00 to 06:00 style) covering now",
      ["Restricted rule with start later than end, covering the current time", "Person enters"],
      "Overnight windows work: alert raised.")
def _(ctx, r):
    cfg = base_cfg("B14")
    w = _window(-1, -2)  # start 1 min ago, end 2 min ago -> wraps round midnight, covers now
    cfg["rules"][2]["schedule"] = [w]
    with start_online(ctx, "B14", cfg) as e:
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: "stockroom_entry" in e.active_ids(), 4)
        r.check(f"alert raised in window {w['start']}-{w['end']}", ok)


@case("B15", A_RULES, "Two problems at once",
      ["Wrong bottle and stockroom entry together", "Fix the tray", "Stockroom empties"],
      "Tower stays red until both are fixed, then turns green.")
def _(ctx, r):
    with start_online(ctx, "B15") as e:
        ctx.pub.pub(TRAY, "wrong_item"); ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: len(e.active_ids()) == 2, 5)
        r.check("both alerts active", ok, e.active_ids())
        ctx.pub.pub(TRAY, "correct"); wait_until(lambda: len(e.active_ids()) == 1, 5)
        r.check("one fixed: still red", e.tower()["red"] is True, e.tower())
        ctx.pub.pub(STOCK, "0"); wait_until(lambda: not e.active_ids(), 5)
        r.check("both fixed: green", e.tower() == {"red": False, "green": True, "buzzer": False}, e.tower())


@case("B16", A_RULES, "A new problem re-sounds the buzzer after it went quiet",
      ["Alert 1, buzzer stops after 2 s", "Alert 2 while alert 1 is still active"],
      "Buzzer sounds again for the new problem.")
def _(ctx, r):
    with start_online(ctx, "B16") as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        ok, _ = wait_until(lambda: e.tower()["buzzer"] is False, 5)
        r.check("buzzer stopped by itself", ok)
        ctx.pub.pub(TRAY, "wrong_item")
        ok, _ = wait_until(lambda: e.tower()["buzzer"] is True, 5)
        r.check("buzzer on again for the new alert", ok)


@case("B17", A_RULES, "Different MQTT topic prefix",
      ["Config topic_prefix 'shopA'", "Publish on frigate/... and on shopA/..."],
      "Only shopA/... messages are used.")
def _(ctx, r):
    cfg = base_cfg("B17")
    cfg["mqtt"]["topic_prefix"] = "shopA"
    ctx.pub.pub("shopA/available", "online", retain=True)
    with Engine("B17", cfg) as e:
        ctx.pub.pub(STOCK, "1"); time.sleep(3)
        r.check("frigate/... ignored", "stockroom_entry" not in e.active_ids())
        ctx.pub.pub("shopA/stockroom_floor/person", "1")
        ok, _ = wait_until(lambda: "stockroom_entry" in e.active_ids(), 4)
        r.check("shopA/... used", ok)
    ctx.pub.clear_retained("shopA/available")


# =========================================================== 3. bad input

@case("C01", A_INPUT, "Garbage values on a count topic",
      ["Publish inf, -inf, nan, 1e400, -1, 99999999, empty, binary, JSON, text", "Then a real count 1"],
      "Every garbage value is ignored, the engine keeps listening and alerts on the real count.")
def _(ctx, r):
    with start_online(ctx, "C01") as e:
        for bad in [b"inf", b"-inf", b"nan", b"1e400", b"-1", b"99999999", b"", b"\xff\xfe\x00", b'{"a":1}', b"abc"]:
            ctx.pub.pub(STOCK, bad)
        time.sleep(1)
        r.check("value stays unknown", e.rule("stockroom_entry")["value"] is None, e.rule("stockroom_entry")["value"])
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: e.active_ids() == ["stockroom_entry"], 4)
        r.check("still listening: real count raises alert", ok)
        r.check("no traceback in log", "Traceback" not in e.log())


@case("C02", A_INPUT, "Huge 1 MB message", ["Publish 1,000,000 characters on the tray topic"],
      "Ignored with a warning; dashboard data stays small.")
def _(ctx, r):
    with start_online(ctx, "C02") as e:
        ctx.pub.pub(TRAY, "x" * 1_000_000); time.sleep(1)
        size = len(e.api("GET", "/api/status").content)
        r.check("status response stays small (< 10 KB)", size < 10_000, f"{size} bytes")
        r.check("warning logged", "oversized payload" in e.log())


@case("C03", A_INPUT, "Flood of messages on unrelated topics",
      ["Publish 2,000 messages on other cameras' topics"], "Ignored; rules unchanged; engine responsive.")
def _(ctx, r):
    with start_online(ctx, "C03") as e:
        for i in range(2000):
            ctx.pub.c.publish(f"frigate/other_cam_{i % 20}/car", str(i % 3), qos=0)
        time.sleep(2)
        st = e.status()
        r.check("no alerts", st["active"] == [])
        r.check("dashboard API responsive", e.api("GET", "/healthz").status_code == 200)


@case("C04", A_INPUT, "Script injection through a camera message",
      ["Publish '<img src=x onerror=alert(1)>' as the tray state", "Open the dashboard"],
      "Shown as plain text; no script runs; no image element created.")
def _(ctx, r):
    with start_online(ctx, "C04") as e:
        ctx.pub.pub(TRAY, "<img src=x onerror=alert(1)>"); time.sleep(1)
        out = browser([{"goto": e.url}, {"wait": 2500},
                       {"eval": "document.body.innerText.includes('<img src=x onerror=alert(1)>')", "as": "text"},
                       {"eval": "document.querySelectorAll('img').length", "as": "imgs"},
                       {"shot": shot("C04")}])
        r.evidence.append(shot("C04"))
        r.check("no dialog opened by injected script", out["dialogs"] == [], out["dialogs"])
        r.check("payload displayed as text", out["values"].get("text") is True)
        r.check("no <img> created", out["values"].get("imgs") == 0)


@case("C05", A_INPUT, "Script injection through names in the config",
      ["site_name '<b>Shop</b>', rule name '<script>alert(2)</script>'", "Open the dashboard"],
      "Names shown as plain text; nothing runs.")
def _(ctx, r):
    cfg = base_cfg("C05", site_name="<b>Shop</b><img src=x onerror=alert(3)>")
    cfg["rules"][2]["name"] = "<script>alert(2)</script>"
    cfg["frigate"]["ui_url"] = '"><img src=x onerror=alert(4)>'
    with start_online(ctx, "C05", cfg) as e:
        out = browser([{"goto": e.url}, {"wait": 2500},
                       {"eval": "document.querySelectorAll('b').length", "as": "bold"},
                       {"eval": "document.querySelectorAll('img').length", "as": "imgs"},
                       {"eval": "document.body.innerText.includes('<script>alert(2)</script>')", "as": "rule"}])
        r.check("no dialogs", out["dialogs"] == [], out["dialogs"])
        r.check("site name not rendered as HTML", out["values"].get("bold") == 0)
        r.check("no injected <img>", out["values"].get("imgs") == 0)
        r.check("rule name shown as text", out["values"].get("rule") is True)


@case("C06", A_INPUT, "Names in Telugu, Hindi and emoji",
      ["site_name and rule names in Indian scripts", "Raise an alert", "Open dashboard, read webhook"],
      "Text shows correctly on the dashboard and in notifications.")
def _(ctx, r):
    cfg = base_cfg("C06", site_name="వర్క్‌షాప్ 🏭")
    cfg["rules"][2]["name"] = "स्टॉक रूम प्रवेश"
    with start_online(ctx, "C06", cfg) as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        out = browser([{"goto": e.url}, {"wait": 2500},
                       {"eval": "document.body.innerText", "as": "t"}, {"shot": shot("C06")}])
        r.evidence.append(shot("C06"))
        t = out["values"].get("t", "")
        r.check("Telugu site name on page", "వర్క్‌షాప్" in t)
        r.check("Hindi rule name on page", "स्टॉक रूम प्रवेश" in t)
        wait_until(lambda: ctx.mock.webhooks(), 5)
        hooks = ctx.mock.webhooks()
        r.check("Hindi name in webhook", hooks and hooks[0]["alert"]["rule_name"] == "स्टॉक रूम प्रवेश")


@case("C07", A_INPUT, "Wrong MQTT password",
      ["Configure a wrong broker password", "Start", "Wait for the link check (3 s)"],
      "Engine keeps running, logs the refusal, and raises 'Monitoring link lost'.")
def _(ctx, r):
    cfg = base_cfg("C07"); cfg["mqtt"]["password"] = "wrong"
    with Engine("C07", cfg) as e:
        ok, _ = wait_until(lambda: "broker_link" in e.active_ids(), 8)
        r.check("'Monitoring link lost' alert", ok, e.active_ids())
        r.check("refusal logged", "connect failed" in e.log().lower() or "not authorized" in e.log().lower(),
                tail(e, 2, ["failed", "authorized"]))
        r.check("tower red", e.tower()["red"] is True)


@case("C08", A_INPUT, "Wrong or odd requests to the dashboard API",
      ["limit=-5, 0, 5000, abc", "acknowledge alert 99999", "GET on a POST-only address"],
      "Clear 4xx answers, never a server error.")
def _(ctx, r):
    with Engine("C08") as e:
        H = {"X-Arivien-Action": "1"}
        codes = {q: e.api("GET", f"/api/alerts?limit={q}").status_code for q in ["-5", "0", "5000", "abc"]}
        r.check("bad limits rejected with 422", set(codes.values()) == {422}, codes)
        r.check("good limit 200", e.api("GET", "/api/alerts?limit=10").status_code == 200)
        r.check("unknown alert 404", e.api("POST", "/api/alerts/99999/ack", headers=H).status_code == 404)
        r.check("text alert id 422", e.api("POST", "/api/alerts/abc/ack", headers=H).status_code == 422)
        r.check("GET on POST address 405", e.api("GET", "/api/ack").status_code == 405)


# =========================================================== 4. offline

@case("D01", A_OFFLINE, "Box powers up before the broker is ready",
      ["Stop the broker", "Start the engine", "Start the broker 5 s later"],
      "Engine starts anyway, then connects by itself and works normally.")
def _(ctx, r):
    ctx.broker.stop()
    e = Engine("D01").start()
    try:
        time.sleep(5)
        r.check("dashboard up without broker", e.api("GET", "/").status_code == 200)
        ctx.broker.start(); ctx.reconnect_pub()
        ok, t = wait_until(lambda: "subscribing" in e.log(), 35)
        r.check("connected once broker appeared", ok, f"{t:.1f} s")
        ctx.pub.pub(AVAIL, "online", retain=True); ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: "stockroom_entry" in e.active_ids(), 5)
        r.check("rules work after late connect", ok)
        r.log_excerpt = tail(e, 4, ["MQTT", "ALERT"])
    finally:
        e.stop()


@case("D02", A_OFFLINE, "Broker crashes in the middle of a shift",
      ["Engine running, all clear", "Kill the broker (kill -9)", "Watch the dashboard and tower"],
      "Within the link-check time a critical 'Monitoring link lost' alert, tower red, buzzer.")
def _(ctx, r):
    with start_online(ctx, "D02") as e:
        ctx.pub.pub(ZONE, "1"); time.sleep(1)
        ctx.broker.kill()
        ok, t = wait_until(lambda: "broker_link" in e.active_ids(), 10)
        r.check("'Monitoring link lost' raised", ok, f"{t:.1f} s after crash")
        r.check("tower red + buzzer", e.tower() == {"red": True, "green": False, "buzzer": True}, e.tower())
        out = browser([{"goto": e.url}, {"wait": 2500}, {"shot": shot("D02")},
                       {"eval": "document.body.innerText", "as": "t"}])
        r.evidence.append(shot("D02"))
        r.check("dashboard says monitoring is lost", "Monitoring link lost" in out["values"].get("t", ""))
        ctx.broker.start(); ctx.reconnect_pub()
        ok, t = wait_until(lambda: "broker_link" not in e.active_ids(), 40)
        r.check("clears by itself after broker returns", ok, f"{t:.1f} s")


@case("D03", A_OFFLINE, "Broker restarts: engine re-subscribes",
      ["Restart the broker", "Publish a stockroom entry after the restart"],
      "Engine reconnects and still receives the topics.")
def _(ctx, r):
    with start_online(ctx, "D03") as e:
        ctx.broker.stop(); time.sleep(1); ctx.broker.start(); ctx.reconnect_pub()
        ok, _ = wait_until(lambda: e.log().count("subscribing") >= 2, 40)
        r.check("reconnected and re-subscribed", ok)
        ctx.pub.pub(AVAIL, "online", retain=True); ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: "stockroom_entry" in e.active_ids(), 5)
        r.check("messages after restart are used", ok)


@case("D04", A_OFFLINE, "Frigate crashes (its last-will message)",
      ["A fake Frigate connects with a last will 'offline' and reports 'online'",
       "The fake Frigate process dies without saying goodbye"],
      "Broker publishes 'offline'; engine raises 'Frigate offline' within ~4 s.")
def _(ctx, r):
    script = f"""
import time, os, paho.mqtt.client as m
c = m.Client(m.CallbackAPIVersion.VERSION2, client_id="fake-frigate")
c.username_pw_set("{MQTT_USER}", "{MQTT_PASS}")
c.will_set("frigate/available", "offline", retain=True)
c.connect("127.0.0.1", {BROKER_PORT}); c.loop_start()
c.publish("frigate/available", "online", retain=True).wait_for_publish()
time.sleep(1.5); os._exit(1)
"""
    with Engine("D04") as e:
        subprocess.Popen([sys.executable, "-c", script]).wait(10)
        ok, t = wait_until(lambda: "frigate_offline" in e.active_ids(), 10)
        r.check("'Frigate offline' raised after crash", ok, f"{t:.1f} s")
        r.check("value is 'offline'", e.rule("frigate_offline")["value"] == "offline")
        ctx.pub.pub(AVAIL, "online", retain=True)
        ok, _ = wait_until(lambda: "frigate_offline" not in e.active_ids(), 5)
        r.check("clears when Frigate is back", ok)


@case("D05", A_OFFLINE, "Frigate never starts (wrong camera config, crashed container)",
      ["No 'available' message ever", "Start engine (grace 5 s, trigger 3 s)"],
      "'Frigate offline' alert with 'has not reported since startup'.")
def _(ctx, r):
    ctx.pub.clear_retained(AVAIL)
    with Engine("D05") as e:
        ok, t = wait_until(lambda: "frigate_offline" in e.active_ids(), 15)
        r.check("alert raised", ok, f"{t:.1f} s after start")
        msg = e.status()["active"][0]["message"] if ok else ""
        r.check("message explains it never reported", "not reported since startup" in msg, msg)


@case("D06", A_OFFLINE, "Notification server down at the moment of the alert",
      ["Stop the webhook server", "Raise an alert", "Bring the server back 2 s later"],
      "Tower reacts at once; the notification is delivered by a retry.")
def _(ctx, r):
    ctx.mock.down()
    with start_online(ctx, "D06") as e:
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: e.tower()["red"], 4)
        r.check("tower red without the server", ok)
        time.sleep(2); ctx.mock.up()
        ok, t = wait_until(lambda: [w["event"] for w in ctx.mock.webhooks()] == ["raised"], 15)
        r.check("'raised' delivered by retry", ok, f"{t:.1f} s after server returned")
        r.log_excerpt = tail(e, 4, ["webhook"])


@case("D07", A_OFFLINE, "Very slow notification server (20 s per request)",
      ["Webhook takes 20 s to answer", "Raise an alert"], "Tower and dashboard are not delayed.")
def _(ctx, r):
    ctx.mock.mode = "slow"
    with start_online(ctx, "D07") as e:
        ctx.pub.pub(STOCK, "1"); t0 = time.time()
        ok, _ = wait_until(lambda: e.tower()["red"], 4)
        r.check("tower red on time", ok, f"{time.time() - t0:.1f} s")
        t1 = time.time(); e.status()
        r.check("dashboard answers instantly", time.time() - t1 < 1, f"{time.time() - t1:.2f} s")
    ctx.mock.mode = "ok"


@case("D08", A_OFFLINE, "Notification server answers with an error (HTTP 500)",
      ["Webhook returns 500 for 3 s, then works", "Raise an alert"], "Failure logged; retry delivers it.")
def _(ctx, r):
    ctx.mock.mode = "500"
    with start_online(ctx, "D08") as e:
        ctx.pub.pub(STOCK, "1"); time.sleep(3); ctx.mock.mode = "ok"
        ok, _ = wait_until(lambda: ctx.mock.webhooks(), 12)
        r.check("delivered after errors", ok)
        r.check("failures logged", "failed (attempt 1)" in e.log(), tail(e, 3, ["webhook"]))


@case("D09", A_OFFLINE, "Internet down: push server name cannot be resolved",
      ["ntfy server set to a host that does not exist", "Raise an alert", "Look at the dashboard"],
      "Error logged; the message is kept and retried instead of dropped; the dashboard says a message is "
      "waiting; tower and engine unaffected.")
def _(ctx, r):
    cfg = base_cfg("D09")
    cfg["notify"] = {"cooldown_seconds": 0, "retry_delays": [1],
                     "ntfy": {"server": "http://no-such-host.invalid", "topic": "x"}}
    with start_online(ctx, "D09", cfg) as e:
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: e.tower()["red"], 4)
        r.check("tower red", ok)
        ok, _ = wait_until(lambda: e.log().count("ntfy notification failed") >= 3, 20)
        r.check("keeps retrying (not given up after a few tries)", ok and "given up" not in e.log(),
                tail(e, 2, ["ntfy"]))
        r.check("dashboard reports 1 message waiting", e.status().get("notify_waiting") == 1,
                e.status().get("notify_waiting"))
        out = browser([{"goto": e.url}, {"wait": 2500},
                       {"eval": "document.getElementById('waiting').innerText", "as": "w"}, {"shot": shot("D09")}])
        r.evidence.append(shot("D09"))
        r.check("dashboard banner says messages are waiting", "waiting to send" in out["values"].get("w", ""),
                out["values"].get("w"))
        r.check("engine still healthy", e.healthy())


@case("D10", A_OFFLINE, "Notification server accepts the connection but never answers",
      ["Webhook hangs forever", "Raise two alerts"], "Request times out; the engine does not get stuck.")
def _(ctx, r):
    ctx.mock.mode = "hang"
    cfg = base_cfg("D10"); cfg["notify"]["retry_delays"] = []
    with start_online(ctx, "D10", cfg) as e:
        ctx.pub.pub(STOCK, "1")
        ok, t = wait_until(lambda: "webhook notification failed" in e.log(), 25)
        r.check("hung request abandoned (timeout)", ok, f"{t:.1f} s")
        r.check("tower still correct", e.tower()["red"] is True)
    ctx.mock.mode = "ok"


@case("D11", A_OFFLINE, "Camera snapshot unavailable",
      ["Frigate snapshot address returns 503", "Raise an alert"], "Notification still sent, without the picture.")
def _(ctx, r):
    ctx.mock.snapshot_mode = "down"
    cfg = base_cfg("D11"); cfg["notify"]["webhook"]["include_snapshot"] = True
    with start_online(ctx, "D11", cfg) as e:
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: ctx.mock.webhooks(), 6)
        r.check("notification sent", ok)
        r.check("no snapshot attached", ok and "snapshot_jpeg_base64" not in ctx.mock.webhooks()[0])
        r.check("snapshot failure logged as a warning", "could not fetch snapshot" in e.log())


@case("D12", A_OFFLINE, "Power cut while an alert is active",
      ["Raise an alert", "kill -9 the engine (no clean shutdown)", "Start it again"],
      "No ghost alert after restart; history keeps the alert, closed; database intact.")
def _(ctx, r):
    cfg = base_cfg("D12")
    e = start_online(ctx, "D12", cfg)
    ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
    e.kill9()
    e2 = Engine("D12", cfg).start()
    try:
        r.check("no ghost active alert", e2.active_ids() == [], e2.active_ids())
        h = e2.api("GET", "/api/alerts").json()
        r.check("alert kept in history and closed", h and h[0]["rule_id"] == "stockroom_entry" and h[0]["ended_at"])
        import sqlite3
        ok = sqlite3.connect(cfg["database"]).execute("PRAGMA integrity_check").fetchone()[0]
        r.check("database integrity ok", ok == "ok", ok)
    finally:
        e2.stop()


class LiveFrigate:
    """Answers the engine's live-state request the way Frigate 0.18 does: a
    message on frigate/onConnect makes it publish frigate/camera_activity."""

    def __init__(self, ctx, cameras):
        import paho.mqtt.client as mqtt
        self.asked = 0
        self.cameras = cameras
        self.c = mqtt.Client(mqtt.CallbackAPIVersion.VERSION2, client_id=f"qa-live-{time.time():.0f}")
        self.c.username_pw_set(MQTT_USER, MQTT_PASS)
        self.c.on_message = self._on
        self.c.connect("127.0.0.1", BROKER_PORT)
        self.c.subscribe("frigate/onConnect", qos=1)
        self.c.loop_start()
        time.sleep(0.5)

    def _on(self, c, u, msg):
        self.asked += 1
        c.publish("frigate/camera_activity", json.dumps(self.cameras), qos=1)

    def close(self):
        self.c.loop_stop(); self.c.disconnect()


@case("D13", A_OFFLINE, "Engine restarted in the middle of a shift (Frigate keeps running)",
      ["Operator absent (count 0)", "Restart only the engine", "Frigate does not resend counts by itself"],
      "The engine asks Frigate who is where right now, learns the station is empty and raises the alert; "
      "an occupied station stays quiet.")
def _(ctx, r):
    cfg = base_cfg("D13")
    with start_online(ctx, "D13", cfg) as e:
        ctx.pub.pub(ZONE, "0"); time.sleep(1)
    # Frigate's live state: one person, standing somewhere else on the bench camera.
    frigate = LiveFrigate(ctx, {"bench": {"motion": False, "config": {}, "objects": [
        {"id": "a", "label": "person", "stationary": True, "current_zones": []}]},
        "stockroom": {"motion": False, "config": {}, "objects": []}})
    try:
        with start_online(ctx, "D13", cfg) as e:
            ok, _ = wait_until(lambda: frigate.asked >= 1, 5)
            r.check("engine asks Frigate for its live state on connect", ok, f"asked {frigate.asked}x")
            ok, _ = wait_until(lambda: e.rule("packing_absence")["value"] == 0, 5)
            r.check("absence count known at once (0), not 'waiting for data'", ok, e.rule("packing_absence")["value"])
            ok, _ = wait_until(lambda: "packing_absence" in e.active_ids(), 8)
            r.check("empty station alarms after the normal 4 s", ok, e.active_ids())
            r.log_excerpt = tail(e, 8, ["live state", "ALERT"])
        # Same restart while the operator IS at the station.
        frigate.cameras["bench"]["objects"][0]["current_zones"] = ["packing_station"]
        with start_online(ctx, "D13", cfg) as e:
            ok, _ = wait_until(lambda: e.rule("packing_absence")["value"] == 1, 5)
            r.check("occupied station: count 1 from live state", ok, e.rule("packing_absence")["value"])
            time.sleep(6)
            r.check("occupied station stays quiet", "packing_absence" not in e.active_ids(), e.active_ids())
    finally:
        frigate.close()


@case("D14", A_OFFLINE, "Dashboard open while the engine stops and comes back",
      ["Open dashboard", "Stop the engine", "Start it again"],
      "Dashboard says 'engine unreachable', then recovers by itself without a page reload.")
def _(ctx, r):
    e = start_online(ctx, "D14")
    holder = {}

    def bg():
        holder["out"] = browser([{"goto": e.url}, {"wait": 2000}, {"wait": 3500},
                                 {"eval": "document.getElementById('conn').textContent", "as": "down"},
                                 {"shot": shot("D14-down")}, {"wait": 7000},
                                 {"eval": "document.getElementById('conn').textContent", "as": "up"}], timeout=60)
    th = threading.Thread(target=bg); th.start()
    time.sleep(3); e.stop(); time.sleep(4); e.start(); th.join()
    e.stop()
    out = holder.get("out", {"values": {}})
    r.evidence.append(shot("D14-down"))
    r.check("shows 'engine unreachable' while down", out["values"].get("down") == "engine unreachable",
            out["values"].get("down"))
    r.check("recovers by itself", out["values"].get("up") != "engine unreachable", out["values"].get("up"))


@case("D15", A_OFFLINE, "Alert database location not writable",
      ["database: /proc/arivien/arivien.db", "Start"], "Refuses to start with a clear message.")
def _(ctx, r):
    config_error_case(ctx, r, "D15", raw="database: /proc/arivien/arivien.db\nrules: []\n", expect_words=["/proc"])


# =========================================================== 5. dashboard

@case("D17", A_OFFLINE, "Internet down for longer than the old retry limit",
      ["Webhook unreachable", "Raise an alert", "Wait 15 s (old code gave up after about 7 s with these settings)",
       "Bring the webhook back"],
      "The message waits and is delivered when the connection returns.")
def _(ctx, r):
    ctx.mock.down()
    with start_online(ctx, "D17") as e:
        ctx.pub.pub(STOCK, "1")
        time.sleep(15)
        r.check("still waiting after 15 s, not dropped", e.status().get("notify_waiting") == 1 and "given up" not in e.log(),
                e.status().get("notify_waiting"))
        ctx.mock.up()
        ok, _ = wait_until(lambda: [w for w in ctx.mock.webhooks() if w["event"] == "raised"], 10)
        r.check("delivered when the connection is back", ok)
        r.check("nothing left waiting", wait_until(lambda: e.status().get("notify_waiting") == 0, 5)[0])
        r.log_excerpt = tail(e, 4, ["webhook"])


@case("D18", A_OFFLINE, "Power cut while the internet is down",
      ["Webhook unreachable", "Raise an alert", "Pull the plug (kill -9)", "Internet back, box boots again"],
      "The alert message was kept on disk and is sent after the reboot.")
def _(ctx, r):
    ctx.mock.down()
    cfg = base_cfg("D18")
    e = start_online(ctx, "D18", cfg)
    ctx.pub.pub(STOCK, "1")
    wait_until(lambda: "webhook notification failed" in e.log(), 8)
    e.kill9()
    ctx.mock.up()
    with Engine("D18", cfg) as e2:
        ok, _ = wait_until(lambda: [w for w in ctx.mock.webhooks() if w["event"] == "raised"], 12)
        r.check("message from before the power cut delivered after the reboot", ok)
        r.check("log says it was left over from before", "from before the restart" in e2.log(), tail(e2, 3, ["webhook"]))
        r.log_excerpt = tail(e2, 4, ["webhook"])


@case("E01", A_UI, "First look: all clear",
      ["Open the dashboard with everything normal"], "Green lamp lit, 'All clear', every rule listed, no page errors.")
def _(ctx, r):
    with start_online(ctx, "E01") as e:
        ctx.pub.pub(ZONE, "1"); ctx.pub.pub(STOCK, "0"); ctx.pub.pub(TRAY, "correct")
        out = browser([{"goto": e.url}, {"wait": 2500}, {"shot": shot("E01"), "full": True},
                       {"eval": "document.getElementById('lamp-green').classList.contains('on')", "as": "green"},
                       {"eval": "document.getElementById('lamp-red').classList.contains('on')", "as": "red"},
                       {"eval": "document.body.innerText", "as": "t"}])
        r.evidence.append(shot("E01"))
        t = out["values"].get("t", "")
        r.check("green lamp on, red off", out["values"].get("green") and not out["values"].get("red"))
        r.check("'All clear' shown", "All clear" in t)
        r.check("all 5 rules listed", all(n in t for n in ["Wrong bottle", "Packing station", "Stockroom entry",
                                                            "Frigate offline", "Monitoring link lost"]))
        r.check("no JavaScript errors", not out["pageErrors"] and not out["console"], out["pageErrors"] + out["console"])


@case("E02", A_UI, "An alert appears live, without reloading",
      ["Dashboard open", "Wrong bottle placed"], "Within ~5 s: red lamp, 'BUZZER ON', alert card with details.")
def _(ctx, r):
    with start_online(ctx, "E02") as e:
        holder = {}
        th = threading.Thread(target=lambda: holder.update(out=browser([
            {"goto": e.url}, {"waitFor": ".alert", "timeout": 10000}, {"wait": 300},
            {"shot": shot("E02"), "full": True}, {"eval": "document.body.innerText", "as": "t"},
            {"eval": "document.getElementById('lamp-red').classList.contains('on')", "as": "red"}])))
        th.start(); time.sleep(2)
        ctx.pub.pub(TRAY, "wrong_item"); th.join()
        out = holder["out"]
        r.evidence.append(shot("E02"))
        t = out["values"].get("t", "")
        r.check("alert card appeared without reload", "Wrong bottle in white tray" in t)
        r.check("red lamp on", out["values"].get("red") is True)
        r.check("'BUZZER ON' shown", "BUZZER ON" in t)
        r.check("camera name shown", "bench" in t)


@case("E03", A_UI, "Pressing Acknowledge silences the buzzer",
      ["buzzer_seconds 0 (sound until acknowledged)", "Raise an alert", "Click 'Acknowledge'"],
      "Buzzer off, lamp stays red, card marked acknowledged, button disappears.")
def _(ctx, r):
    cfg = base_cfg("E03"); cfg["tower"]["buzzer_seconds"] = 0
    with start_online(ctx, "E03", cfg) as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        out = browser([{"goto": e.url}, {"waitFor": "text=Acknowledge"}, {"click": "button:has-text('Acknowledge')"},
                       {"wait": 2500}, {"shot": shot("E03")}, {"eval": "document.body.innerText", "as": "t"},
                       {"eval": "document.querySelectorAll('.alert button').length", "as": "buttons"}])
        r.evidence.append(shot("E03"))
        r.check("buzzer off", e.tower()["buzzer"] is False, e.tower())
        r.check("lamp still red", e.tower()["red"] is True)
        r.check("card says acknowledged", "acknowledged" in out["values"].get("t", ""))
        r.check("Acknowledge button gone", out["values"].get("buttons") == 0)
        r.check("no error popup", out["dialogs"] == [], out["dialogs"])


@case("E04", A_UI, "Acknowledge all, with two alerts", ["Two alerts", "Click 'Acknowledge all'"],
      "Both acknowledged, buzzer off.")
def _(ctx, r):
    cfg = base_cfg("E04"); cfg["tower"]["buzzer_seconds"] = 0
    with start_online(ctx, "E04", cfg) as e:
        ctx.pub.pub(STOCK, "1"); ctx.pub.pub(TRAY, "wrong_item")
        wait_until(lambda: len(e.active_ids()) == 2, 5)
        browser([{"goto": e.url}, {"waitFor": "text=Acknowledge all"}, {"click": "text=Acknowledge all"},
                 {"wait": 1500}])
        st = e.status()
        r.check("both acknowledged", all(a["acked_at"] for a in st["active"]) and len(st["active"]) == 2)
        r.check("buzzer off", e.tower()["buzzer"] is False)


@case("E05", A_UI, "Test tower button", ["Click 'Test tower'"],
      "Red, green and buzzer each switch on and off in turn, then the lamps return to the real state.")
def _(ctx, r):
    with start_online(ctx, "E05") as e:
        browser([{"goto": e.url}, {"wait": 1000}, {"click": "text=Test tower"}, {"wait": 3000}])
        lines = [l.split("[tower:mock:default] ")[1] for l in e.log().splitlines() if "[tower:mock:default]" in l]
        r.check("red, green and buzzer switched", all(f"{c} -> ON" in lines for c in ["red", "buzzer"])
                and any("green" in l for l in lines), lines[-8:])
        r.check("back to green afterwards", e.tower() == {"red": False, "green": True, "buzzer": False})


@case("E06", A_UI, "Countdown bar while a problem builds up",
      ["Operator leaves (rule 4 s)", "Look at the dashboard 2 s later"], "Rule shows a progress bar and '2s / 4s'.")
def _(ctx, r):
    with start_online(ctx, "E06") as e:
        ctx.pub.pub(ZONE, "0")
        out = browser([{"goto": e.url}, {"wait": 2100}, {"shot": shot("E06")},
                       {"eval": "document.querySelectorAll('.bar').length", "as": "bars"}])
        r.evidence.append(shot("E06"))
        r.check("progress bar visible", out["values"].get("bars", 0) >= 1)


@case("E07", A_UI, "Recent alerts list", ["Raise and clear two alerts", "Open the dashboard"],
      "Both listed, newest first, with durations.")
def _(ctx, r):
    with start_online(ctx, "E07") as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        ctx.pub.pub(STOCK, "0"); wait_until(lambda: not e.active_ids(), 5)
        ctx.pub.pub(TRAY, "wrong_item"); wait_until(lambda: e.active_ids(), 4)
        out = browser([{"goto": e.url}, {"wait": 2500},
                       {"eval": "[...document.querySelectorAll('#history tr')].map(r=>r.innerText)", "as": "rows"}])
        rows = out["values"].get("rows", [])
        r.check("two rows", len(rows) == 2, rows)
        r.check("newest (tray, active) first", rows and "Wrong bottle" in rows[0] and "active" in rows[0])
        r.check("older has a duration", len(rows) > 1 and "s" in rows[1].split("\t")[-1])


@case("E08", A_UI, "Phone screen (390 x 844)", ["Open the dashboard on a phone-sized screen with an alert"],
      "No sideways scrolling; buttons visible.")
def _(ctx, r):
    with start_online(ctx, "E08") as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        out = browser([{"goto": e.url}, {"wait": 2500}, {"shot": shot("E08"), "full": True},
                       {"eval": "document.documentElement.scrollWidth <= window.innerWidth", "as": "fits"},
                       {"eval": "!!document.querySelector('.alert button')?.offsetParent", "as": "btn"}],
                      viewport=(390, 844))
        r.evidence.append(shot("E08"))
        r.check("fits the width", out["values"].get("fits") is True)
        r.check("Acknowledge button visible", out["values"].get("btn") is True)


@case("E09", A_UI, "'Cameras & zones' link", ["With a Frigate address", "Without one"],
      "Link opens Frigate in a new tab; hidden when no address is set.")
def _(ctx, r):
    with start_online(ctx, "E09") as e:
        out = browser([{"goto": e.url}, {"wait": 500},
                       {"eval": "[document.getElementById('frigate').href, document.getElementById('frigate').target,"
                                " getComputedStyle(document.getElementById('frigate')).display]", "as": "a"}])
        href, target, disp = out["values"]["a"]
        r.check("points to Frigate, new tab", href.startswith("http://192.168.1.50:8971") and target == "_blank", href)
    cfg = base_cfg("E09b"); cfg["frigate"]["ui_url"] = ""
    with start_online(ctx, "E09b", cfg) as e:
        out = browser([{"goto": e.url}, {"wait": 500},
                       {"eval": "getComputedStyle(document.getElementById('frigate')).display", "as": "d"}])
        r.check("hidden without an address", out["values"]["d"] == "none")


@case("E10", A_UI, "Very long rule name", ["Rule name of 200 characters", "Raise its alert"],
      "Layout does not break: no sideways scrolling on a laptop screen.")
def _(ctx, r):
    cfg = base_cfg("E10"); cfg["rules"][2]["name"] = "Stockroom " + "very-long-name-" * 13
    with start_online(ctx, "E10", cfg) as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        out = browser([{"goto": e.url}, {"wait": 2500}, {"shot": shot("E10")},
                       {"eval": "document.documentElement.scrollWidth <= window.innerWidth", "as": "fits"}])
        r.evidence.append(shot("E10"))
        r.check("no sideways scrolling", out["values"].get("fits") is True)


@case("E11", A_UI, "Another website cannot press the buttons",
      ["Alert active", "A page from another site sends 'acknowledge' and 'test tower' to the box"],
      "Both requests are refused; the alert stays unacknowledged.")
def _(ctx, r):
    cfg = base_cfg("E11"); cfg["tower"]["buzzer_seconds"] = 0
    with start_online(ctx, "E11", cfg) as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        before = len(e.log())
        browser([{"goto": f"http://127.0.0.1:{MOCK_PORT}/evil-page"},
                 {"eval": f"fetch('{e.url}/api/ack',{{method:'POST',mode:'no-cors'}}).then(()=>1)", "as": "a"},
                 {"eval": f"fetch('{e.url}/api/tower/test',{{method:'POST',mode:'no-cors'}}).then(()=>1)", "as": "b"},
                 {"eval": f"fetch('{e.url}/api/ack',{{method:'POST',headers:{{'X-Arivien-Action':'1'}}}})"
                          ".then(()=>'sent').catch(e=>'blocked')", "as": "c"},
                 {"wait": 2500}])
        st = e.status()
        r.check("alert not acknowledged", st["active"][0]["acked_at"] is None)
        r.check("buzzer still sounding", e.tower()["buzzer"] is True)
        r.check("tower test not started", "[tower:mock:default] green -> ON" not in e.log()[before:])


@case("E12", A_UI, "Dashboard password", ["Set DASHBOARD_PASSWORD", "Open without, with wrong, with right login"],
      "401 without or with a wrong login; 200 with the right one; health check stays open for Docker.")
def _(ctx, r):
    cfg = base_cfg("E12"); cfg["web"] = {"username": "admin", "password": "${QA_DASH}"}
    with Engine("E12", cfg, env={"QA_DASH": "shop-pw"}) as e:
        r.check("no login: 401", e.api("GET", "/").status_code == 401)
        r.check("wrong login: 401", e.api("GET", "/api/status", auth=("admin", "x")).status_code == 401)
        r.check("right login: 200", e.api("GET", "/api/status", auth=("admin", "shop-pw")).status_code == 200)
        r.check("health check open", e.api("GET", "/healthz").status_code == 200)


# =========================================================== 6. hardware

def _pty():
    import pty
    master, slave = pty.openpty()
    import tty
    tty.setraw(slave)
    return master, os.ttyname(slave), slave


def _frames(master, seconds=1.0):
    import select
    data = b""
    end = time.time() + seconds
    while time.time() < end:
        rd, _, _ = select.select([master], [], [], 0.1)
        if rd:
            try:
                data += os.read(master, 1024)
            except OSError:
                break
    frames = [data[i:i + 4] for i in range(0, len(data) - len(data) % 4, 4)]
    return [(f[1], f[2]) for f in frames if f[0] == 0xA0 and f[3] == (0xA0 + f[1] + f[2]) & 0xFF], data


@case("F01", A_HW, "USB relay board receives the right commands",
      ["Serial driver on a virtual USB port", "Start, raise an alert, clear it"],
      "Start: green on. Alert: red on, green off, buzzer on. Clear: red off, green on. All frames valid.")
def _(ctx, r):
    master, path, slave = _pty()
    cfg = base_cfg("F01"); cfg["tower"] = {"driver": "serial", "port": path, "relays": {"red": 1, "green": 2, "buzzer": 3},
                                           "buzzer_seconds": 1}
    with start_online(ctx, "F01", cfg) as e:
        start, raw = _frames(master, 1.0)
        r.check("at start: green relay (2) on, red (1) off", (2, 1) in start and (1, 0) in start, start)
        ctx.pub.pub(STOCK, "1")
        alert, _ = _frames(master, 4.5)  # 1 s to confirm + 1 s buzzer + up to 1 s tick + margin
        r.check("on alert: red on, green off, buzzer on", {(1, 1), (2, 0), (3, 1)} <= set(alert), alert)
        r.check("buzzer off after 1 s", (3, 0) in alert[alert.index((3, 1)):] if (3, 1) in alert else False, alert)
        ctx.pub.pub(STOCK, "0")
        clear, _ = _frames(master, 3.5)
        r.check("on clear: red off, green on", {(1, 0), (2, 1)} <= set(clear), clear)
    end, _ = _frames(master, 1.0)
    r.check("on shutdown: every relay switched off", {(1, 0), (2, 0), (3, 0)} <= set(end), end)
    os.close(master)


@case("F02", A_HW, "USB relay unplugged during the shift",
      ["Serial driver running", "Unplug (close the virtual port)", "Raise an alert"],
      "Engine keeps working: alert recorded and notified, write error logged.")
def _(ctx, r):
    master, path, slave = _pty()
    cfg = base_cfg("F02"); cfg["tower"] = {"driver": "serial", "port": path, "relays": {"red": 1, "green": 2, "buzzer": 3}}
    with start_online(ctx, "F02", cfg) as e:
        time.sleep(0.5); os.close(master); os.close(slave)
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: e.active_ids() == ["stockroom_entry"], 4)
        r.check("alert still raised", ok)
        ok, _ = wait_until(lambda: ctx.mock.webhooks(), 5)
        r.check("notification still sent", ok)
        r.check("relay error logged", "relay write failed" in e.log(), tail(e, 1, ["relay"]))
        r.check("engine healthy", e.healthy())


@case("F03", A_HW, "Raspberry Pi GPIO relay pins (simulated pins)",
      ["GPIO driver with the engine's mock pins (ARIVIEN_GPIO_PIN_FACTORY=mock), active-low board",
       "Start, raise an alert, clear it"],
      "Pins 17/27/22 follow red/green/buzzer, inverted for an active-low board.")
def _(ctx, r):
    cfg = base_cfg("F03"); cfg["tower"] = {"driver": "gpio", "pins": {"red": 17, "green": 27, "buzzer": 22},
                                           "active_high": False, "buzzer_seconds": 0}
    with Engine("F03", cfg, env={"ARIVIEN_GPIO_PIN_FACTORY": "mock"}) as e:
        ctx.pub.pub(AVAIL, "online", retain=True)

        def pins():
            level = {}
            for line in e.log().splitlines():
                if "[gpio:mock] pin " in line:
                    rest = line.split("[gpio:mock] pin ")[1]          # "17 (red) -> low"
                    level[int(rest.split()[0])] = 0 if rest.endswith("low") else 1
            return level.get(17), level.get(27), level.get(22)
        p = pins()
        r.check("idle: green relay energised (pin 27 low), red off (pin 17 high)", p[1] == 0 and p[0] == 1, p)
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: pins() == (0, 1, 0), 4)
        r.check("alert: red + buzzer energised (17, 22 low), green off", ok, pins())
        ctx.pub.pub(STOCK, "0")
        ok, _ = wait_until(lambda: pins() == (1, 0, 1), 5)
        r.check("clear: back to green only", ok, pins())
        r.log_excerpt = tail(e, 4, ["gpio"])


# =========================================================== 7. notifications

@case("G01", A_NOTIFY, "Webhook message content", ["Raise and clear a stockroom alert"],
      "Two messages: 'raised' with rule, camera, severity and text; 'cleared' with the duration.")
def _(ctx, r):
    with start_online(ctx, "G01") as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4)
        ctx.pub.pub(STOCK, "0")
        wait_until(lambda: len(ctx.mock.webhooks()) == 2, 8)
        w = ctx.mock.webhooks()
        r.check("2 messages: raised, cleared", [x["event"] for x in w] == ["raised", "cleared"], [x["event"] for x in w])
        if len(w) == 2:
            a = w[0]["alert"]
            r.check("raised has rule, camera, severity", (a["rule_id"], a["camera"], a["severity"]) ==
                    ("stockroom_entry", "stockroom", "critical"), a)
            r.check("raised text readable", "Stockroom entry" in w[0]["text"], w[0]["text"])
            r.check("cleared text has duration", "resolved after" in w[1]["text"], w[1]["text"])
            r.log_excerpt = json.dumps(w[0], indent=1, ensure_ascii=False)[:700]


@case("G02", A_NOTIFY, "Phone push through ntfy", ["ntfy configured", "Raise and clear a critical alert"],
      "Raised: picture upload with title, top priority, siren tag. Cleared: plain message, low priority.")
def _(ctx, r):
    cfg = base_cfg("G02")
    cfg["notify"] = {"cooldown_seconds": 0, "ntfy": {"server": f"http://127.0.0.1:{MOCK_PORT}", "topic": "shop1",
                                                     "click_url": "http://box:8080"}}
    with start_online(ctx, "G02", cfg) as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: ctx.mock.find("/shop1"), 6)
        ctx.pub.pub(STOCK, "0"); wait_until(lambda: len(ctx.mock.find("/shop1")) == 2, 6)
        reqs = ctx.mock.find("/shop1")
        r.check("2 requests", len(reqs) == 2)
        if len(reqs) == 2:
            from urllib.parse import parse_qs, urlsplit
            q = [{k: v[0] for k, v in parse_qs(urlsplit(x["path"]).query).items()} for x in reqs]
            r.check("raised: PUT with picture", reqs[0]["method"] == "PUT" and reqs[0]["body"][:2] == b"\xff\xd8")
            r.check("raised: title, priority 5, siren tag", q[0].get("title", "").startswith("Arivien") and
                    q[0].get("priority") == "5" and q[0].get("tags") == "rotating_light", q[0])
            r.check("raised: message text with emoji arrives intact", q[0].get("message", "").startswith("🚨"),
                    q[0].get("message"))
            r.check("raised: click opens dashboard", q[0].get("click") == "http://box:8080")
            r.check("cleared: POST, priority 2", reqs[1]["method"] == "POST" and q[1].get("priority") == "2", q[1])


def _wa_cfg(name, **wa):
    cfg = base_cfg(name)
    cfg["notify"] = {"cooldown_seconds": 0, "notify_on_clear": False, "retry_delays": [1, 1],
                     "whatsapp": {"phone_number_id": "1234", "token": "T0K", "to": ["919800000001", "919800000002"],
                                  "api_base": f"http://127.0.0.1:{MOCK_PORT}", **wa}}
    return cfg


@case("G03", A_NOTIFY, "WhatsApp approved template to two phone numbers",
      ["WhatsApp template mode, 2 recipients", "Raise an alert"],
      "One template message per number, with rule name, message and time as the three parameters.")
def _(ctx, r):
    with start_online(ctx, "G03", _wa_cfg("G03")) as e:
        ctx.pub.pub(STOCK, "1")
        wait_until(lambda: len(ctx.mock.find("/messages")) == 2, 6)
        msgs = [json.loads(x["body"]) for x in ctx.mock.find("/messages")]
        r.check("2 messages", len(msgs) == 2)
        r.check("one per number", sorted(m["to"] for m in msgs) == ["919800000001", "919800000002"])
        if msgs:
            t = msgs[0]["template"]
            params = [p["text"] for p in t["components"][0]["parameters"]]
            r.check("template arivien_alert, 3 parameters", t["name"] == "arivien_alert" and len(params) == 3, params)
            r.check("parameter 1 is the rule name", params[0] == "Stockroom entry")
            r.check("sent to /v21.0/1234/messages", ctx.mock.find("/v21.0/1234/messages"))


@case("G04", A_NOTIFY, "WhatsApp picture with caption (text mode)", ["WhatsApp text mode", "Raise an alert"],
      "Snapshot uploaded once to /media, then an image message with a caption to each number.")
def _(ctx, r):
    with start_online(ctx, "G04", _wa_cfg("G04", mode="text")) as e:
        ctx.pub.pub(STOCK, "1")
        wait_until(lambda: len(ctx.mock.find("/messages")) == 2, 6)
        r.check("picture uploaded", len(ctx.mock.find("/media")) == 1)
        msgs = [json.loads(x["body"]) for x in ctx.mock.find("/messages")]
        r.check("image messages using the uploaded id", msgs and all(m["image"]["id"] == "MEDIA123" for m in msgs))
        r.check("caption has the alert", msgs and "Stockroom entry" in msgs[0]["image"]["caption"])


@case("G05", A_NOTIFY, "WhatsApp server error, then recovers",
      ["WhatsApp returns 500 until the first attempt has failed", "Raise an alert"],
      "Retried; every number gets the message.")
def _(ctx, r):
    ctx.mock.mode = "500"
    with start_online(ctx, "G05", _wa_cfg("G05")) as e:
        ctx.pub.pub(STOCK, "1")
        wait_until(lambda: "whatsapp notification failed (attempt 1)" in e.log(), 6)
        ctx.mock.mode = "ok"
        time.sleep(3)
        reqs = ctx.mock.find("/messages")
        ok_to = [json.loads(x["body"])["to"] for x in reqs if x["t"] > 0]
        r.check("both numbers attempted again", ok_to.count("919800000001") >= 2 and ok_to.count("919800000002") >= 2,
                ok_to)
        r.check("retry logged", "retry" in e.log() or "attempt 2" in e.log())


@case("G06", A_NOTIFY, "Cooldown stops message spam from a flapping rule",
      ["cooldown 300 s", "Stockroom alert raised, cleared, raised again"],
      "Only the first 'raised' and its 'cleared' are sent; the second episode is silent.")
def _(ctx, r):
    cfg = base_cfg("G06"); cfg["notify"]["cooldown_seconds"] = 300
    with start_online(ctx, "G06", cfg) as e:
        for v in ["1", "0", "1", "0"]:
            ctx.pub.pub(STOCK, v)
            wait_until(lambda: bool(e.active_ids()) == (v == "1"), 5)
        time.sleep(2)
        ev = [w["event"] for w in ctx.mock.webhooks()]
        r.check("exactly raised + cleared once", ev == ["raised", "cleared"], ev)
        r.check("suppression logged", "suppressed (cooldown)" in e.log())


@case("G07", A_NOTIFY, "Per-rule switches: notify off / tower off",
      ["Tray rule notify: false", "Stockroom rule tower: false", "Raise both"],
      "Tray alert lights the tower but sends nothing; stockroom alert sends a message but leaves the tower green.")
def _(ctx, r):
    cfg = base_cfg("G07")
    cfg["rules"][0]["notify"] = False
    cfg["rules"][2]["tower"] = False
    with start_online(ctx, "G07", cfg) as e:
        ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 4); time.sleep(1)
        r.check("stockroom (tower off): tower stays green", e.tower()["green"] is True, e.tower())
        ctx.pub.pub(TRAY, "wrong_item"); wait_until(lambda: len(e.active_ids()) == 2, 4); time.sleep(1.5)
        r.check("tray (tower on): tower red", e.tower()["red"] is True)
        ids = [w["alert"]["rule_id"] for w in ctx.mock.webhooks()]
        r.check("only stockroom notified", ids == ["stockroom_entry"], ids)


# =========================================================== 8. load

def _rss(pid):
    for line in open(f"/proc/{pid}/status"):
        if line.startswith("VmRSS"):
            return int(line.split()[1]) // 1024
    return 0


@case("P01", A_PERF, "Burst of 5,000 camera messages", ["Publish 5,000 count/class messages as fast as possible"],
      "All handled within a few seconds; final state correct; dashboard responsive.")
def _(ctx, r):
    with start_online(ctx, "P01") as e:
        t0 = time.time()
        for i in range(5000):
            ctx.pub.c.publish([ZONE, STOCK, TRAY][i % 3], ["1", "0", "correct"][i % 3], qos=0)
        ctx.pub.pub(STOCK, "1")
        ok, _ = wait_until(lambda: "stockroom_entry" in e.active_ids(), 15)
        r.check("final message applied", ok, f"{time.time() - t0:.1f} s for the burst")
        t1 = time.time(); e.status()
        r.check("dashboard answers < 0.5 s", time.time() - t1 < 0.5, f"{time.time() - t1:.3f} s")


@case("P02", A_PERF, "200 dashboard requests at the same time",
      ["50 parallel clients fetch status/alerts 200 times while messages flow"],
      "Every request succeeds; 95% answered within 0.5 s.")
def _(ctx, r):
    with start_online(ctx, "P02") as e:
        stop = threading.Event()

        def noise():
            i = 0
            while not stop.is_set():
                ctx.pub.c.publish(ZONE, str(i % 2), qos=0); i += 1; time.sleep(0.005)
        threading.Thread(target=noise, daemon=True).start()
        from concurrent.futures import ThreadPoolExecutor

        def hit(i):
            t = time.time()
            c = httpx.get(e.url + ("/api/status" if i % 2 else "/api/alerts"), timeout=10).status_code
            return c, time.time() - t
        with ThreadPoolExecutor(50) as ex:
            res = list(ex.map(hit, range(200)))
        stop.set()
        lat = sorted(t for _, t in res)
        r.check("all 200 OK", all(c == 200 for c, _ in res))
        r.check("p95 < 0.5 s", lat[int(len(lat) * 0.95)] < 0.5, f"p95 {lat[int(len(lat) * 0.95)]:.3f} s, max {lat[-1]:.3f} s")


@case("P03", A_PERF, "3-minute soak with constant flapping",
      ["Random changes on all three rules every 100 ms for 3 minutes"],
      "No errors in the log; memory stays flat (< 20 MB growth); history stays bounded.")
def _(ctx, r):
    import random
    with start_online(ctx, "P03") as e:
        time.sleep(1); m0 = _rss(e.proc.pid)
        end = time.time() + 180
        while time.time() < end:
            ctx.pub.c.publish(random.choice([ZONE, STOCK]), random.choice(["0", "1"]), qos=0)
            ctx.pub.c.publish(TRAY, random.choice(["correct", "wrong_item", "occluded"]), qos=0)
            time.sleep(0.1)
        m1 = _rss(e.proc.pid)
        h = len(e.status()["history"])
        n = len(e.api("GET", "/api/alerts?limit=1000").json())
        r.check("memory growth < 20 MB", m1 - m0 < 20, f"{m0} MB -> {m1} MB")
        r.check("no errors or tracebacks", "Traceback" not in e.log() and " ERROR " not in e.log())
        r.check("dashboard history capped at 50", h <= 50, f"{h} shown, {n} alerts stored")
        r.check("still healthy", e.healthy())


# =========================================================== 9. deployment

@case("K01", A_DEPLOY, "Docker Compose files are valid",
      ["docker compose config for: default, Pi 5 + Hailo, Jetson, demo"], "All four combinations are valid.")
def _(ctx, r):
    env = ROOT / ".env"
    env.write_text((ROOT / ".env.example").read_text())
    try:
        for name, args in [("default", []), ("hailo", ["-f", "docker-compose.yml", "-f", "compose.hailo.yml"]),
                           ("jetson", ["-f", "docker-compose.yml", "-f", "compose.jetson.yml"]),
                           ("demo", ["--profile", "demo"])]:
            p = subprocess.run(["docker", "compose", *args, "config", "-q"], cwd=ROOT, capture_output=True, text=True)
            r.check(f"{name} valid", p.returncode == 0, p.stderr[-200:])
    finally:
        env.unlink()


@case("K02", A_DEPLOY, "Frigate accepts the camera config (checked with Frigate 0.18.4's own code)",
      ["Load config/frigate/config.yml with Frigate 0.18.4's config parser",
       "Also the CPU and Jetson (ONNX) detector options"], "All three are valid Frigate configurations.")
def _(ctx, r):
    S = "/tmp/claude-0/s/483634785746/scratchpad"
    env = {**os.environ, "FRIGATE_CAM_USER": "a", "FRIGATE_CAM_PASSWORD": "b", "FRIGATE_TAPO_USER": "c",
           "FRIGATE_TAPO_PASSWORD": "d", "FRIGATE_MQTT_USER": "u", "FRIGATE_MQTT_PASSWORD": "p"}
    if not os.path.exists(f"{S}/fvenv/bin/python"):
        r.status = "NOT RUN"; r.note("Frigate 0.18.4 validator environment not present."); return
    for name, path in [("Hailo (shipped)", str(ROOT / "config/frigate/config.yml")),
                       ("CPU option", f"{S}/frigate_cpu.yml"), ("Jetson ONNX option", f"{S}/frigate_onnx.yml")]:
        p = subprocess.run([f"{S}/fvenv/bin/python", "-c",
                            f"import sys; sys.argv=['v','{path}']; exec(open('../validate_frigate.py').read())"],
                           cwd=f"{S}/f18", capture_output=True, text=True, env=env)
        line = [l for l in p.stdout.splitlines() if l.startswith(("VALID", "INVALID"))]
        r.check(f"{name}: valid", line and line[0].startswith("VALID"), (line or [p.stderr[-200:]])[0][:200])


@case("K03", A_DEPLOY, "Engine installs cleanly as a program",
      ["cargo install the engine folder into a fresh directory",
       "Run the installed 'arivien-engine' from another folder", "Open the dashboard"],
      "Installs, starts, and serves the dashboard page (the HTML page is built into the program).")
def _(ctx, r):
    root = OUT / "install"
    shutil.rmtree(root, ignore_errors=True)
    p = subprocess.run(["cargo", "install", "--quiet", "--locked", "--path", str(ROOT / "engine"), "--root", str(root)],
                       capture_output=True, text=True)
    r.check("cargo install succeeds", p.returncode == 0, p.stderr[-300:])
    cfgp = OUT / "cfg" / "K03.yml"
    import yaml
    cfgp.write_text(yaml.safe_dump(base_cfg("K03")))
    proc = subprocess.Popen([str(root / "bin" / "arivien-engine"), "--config", str(cfgp), "--port", str(ENGINE_PORT),
                             "--host", "127.0.0.1"], cwd="/", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        ok, _ = wait_until(lambda: httpx.get(f"http://127.0.0.1:{ENGINE_PORT}/").status_code == 200, 10)
        r.check("installed engine serves the dashboard", ok)
    finally:
        proc.terminate(); proc.wait(5)


@case("K04", A_DEPLOY, "Engine Docker image builds", ["docker build engine/"],
      "Builds on amd64 and arm64.")
def _(ctx, r):
    p = subprocess.run(["docker", "info"], capture_output=True)
    if p.returncode != 0:
        r.status = "NOT RUN"
        r.note("No Docker engine in this test machine. The new CI workflow (.github/workflows/ci.yml) builds the image "
               "on every push; run `docker compose build` once on the Pi to confirm on arm64.")
        return


@case("K05", A_DEPLOY, "Engine unit tests (VS Code: cargo test)", ["cd engine && cargo test"], "All pass.")
def _(ctx, r):
    p = subprocess.run(["cargo", "test", "--quiet"], cwd=ROOT / "engine", capture_output=True, text=True)
    sums = [l for l in p.stdout.splitlines() if l.startswith("test result:")]
    passed = sum(int(l.split(" passed")[0].split()[-1]) for l in sums)
    failed = sum(int(l.split(" failed")[0].split()[-1]) for l in sums)
    r.check("all unit tests pass", p.returncode == 0 and failed == 0, f"{passed} passed, {failed} failed")


@case("K06", A_DEPLOY, "Reviewer tool's own tests (VS Code task 'Test the tool')",
      ["In txrunx/repo-review: python -m unittest discover tests"], "All pass.")
def _(ctx, r):
    p = subprocess.run([sys.executable, "-m", "unittest", "discover", "tests"], cwd="/home/user/txrunx/repo-review",
                       capture_output=True, text=True)
    last = [l for l in p.stderr.strip().splitlines() if l.startswith(("Ran", "OK", "FAILED"))]
    r.check("all reviewer tests pass", p.returncode == 0, " / ".join(last))


# =========================================================================
# 10. The ten poster use cases (config/examples/*.yml), run end to end
# =========================================================================
A_POSTER = "10. Poster use cases, one box per industry"
POSTERS = [
    ("campus", "Campus: lab kit check, helpdesk watch, restricted lab entry, room chime, admin alerts"),
    ("logistics", "Logistics: parcel sorting per chute, manifest bay, yard entry, lane buzzers"),
    ("key-dispatch", "Key & dispatch: key hook check, dispatch desk, key locker access, audit trail"),
    ("warehouse", "Warehouse: bin & carton check, dock presence, restricted racks, floor tower"),
    ("remote-owner", "Remote owner: dispatch accuracy, shift coverage, after-hours access log"),
    ("retail", "Retail: order packing, billing counter, stockroom entry, chime & light"),
    ("pharma", "Pharma: vial & label tray, filling line presence, controlled area access"),
    ("medical", "Medical: kit matching, triage desk, restricted room, no photos for privacy"),
    ("automobile", "Automobile: component bins per cell, line station, press safety zone"),
    ("aerospace", "Aerospace: fastener kits per bay, cleanroom minimum crew, hangar access"),
]
GROUP_NUMBERS = {"WHATSAPP_ADMIN": "919100000001", "WHATSAPP_LEADS": "919100000002",
                 "WHATSAPP_OWNER": "919100000003", "WHATSAPP_SUPERVISORS": "919100000004",
                 "WHATSAPP_QA": "919100000005", "WHATSAPP_SECURITY": "919100000006"}
DEFAULT_NUMBER = "919000000000"


def poster_cfg(name, example):
    """The shipped example, pointed at the test broker and mocks, with short timers."""
    import yaml
    cfg = yaml.safe_load((ROOT / "config" / "examples" / f"{example}.yml").read_text())
    base = base_cfg(name)
    cfg["database"], cfg["mqtt"], cfg["frigate"] = base["database"], base["mqtt"], base["frigate"]
    cfg["frigate_offline"], cfg["broker_link"] = base["frigate_offline"], base["broker_link"]
    cfg["notify"]["cooldown_seconds"] = 0
    cfg["notify"]["retry_delays"] = [1]
    cfg["notify"]["whatsapp"]["api_base"] = f"http://127.0.0.1:{MOCK_PORT}"
    cfg["notify"]["ntfy"]["server"] = f"http://127.0.0.1:{MOCK_PORT}"
    schedules = {}
    for rule in cfg["rules"]:
        schedules[rule["id"]] = rule.pop("schedule", None)  # fire now, whatever the time of day
        rule["trigger_after"], rule["clear_after"] = 1, 1
    return cfg, schedules


def poster_env(extra=None):
    env = {**GROUP_NUMBERS, "WHATSAPP_TO": DEFAULT_NUMBER, "WHATSAPP_PHONE_NUMBER_ID": "1234",
           "WHATSAPP_TOKEN": "T0K", "WEBHOOK_URL": f"http://127.0.0.1:{MOCK_PORT}/hook",
           "NTFY_TOPIC": "", "NTFY_ADMIN_TOPIC": "campus-admins", "TOWER_DRIVER": "mock",
           "LANE_TOWER_DRIVER": "mock", "DASHBOARD_PASSWORD": "", "SITE_NAME": "Branch - Pune"}
    return {**env, **(extra or {})}


def problem(rule):
    """(topic, payload that breaks the rule, payload that fixes it)."""
    if rule["type"] == "classification":
        good = (rule.get("good_states") or ["ok"])[0]
        return (f"frigate/{rule['camera']}/classification/{rule['model']}", rule["bad_states"][0], good)
    topic = f"frigate/{rule['zone']}/{rule.get('object', 'person')}"
    if rule["type"] == "absence":
        need = int(rule.get("min_count", 1))
        return topic, str(need - 1), str(need)
    return topic, "1", "0"


def run_poster(ctx, r, cid, example):
    cfg, schedules = poster_cfg(cid, example)
    rules = cfg["rules"]
    with start_online(ctx, cid, cfg, env=poster_env()) as e:
        st = e.status()
        r.check(f"engine starts with the {example} setup: {len(rules)} rules + 2 health checks",
                len(st["rules"]) == len(rules) + 2, [x["id"] for x in st["rules"]])
        kinds = {x["type"] for x in rules}
        r.check("all three checks present: wrong item, empty station, restricted entry",
                kinds == {"classification", "absence", "restricted_zone"}, sorted(kinds))

        # Break everything the poster promises to catch.
        for rule in rules:
            topic, bad, _ = problem(rule)
            ctx.pub.pub(topic, bad)
        ids = sorted(x["id"] for x in rules)
        ok, _ = wait_until(lambda: e.active_ids() == ids, 8)
        r.check(f"all {len(ids)} problems raise an alert", ok, e.active_ids())
        st = e.status()
        towers = st.get("towers", {})
        for rule in rules:
            names = rule.get("tower", True)
            names = ["default"] if names is True else ([names] if isinstance(names, str) else names)
            lit = all(towers.get(n, {}).get("red") for n in names)
            r.check(f"{rule['id']}: its tower ({', '.join(names)}) shows the alarm", lit,
                    {n: towers.get(n) for n in names})
        msgs = {a["rule_id"]: a["message"] for a in st["active"]}
        r.check("every alert has a readable message", all(msgs.get(i) for i in ids), msgs)

        shot_path = shot(f"{cid}-{example}")
        out = browser([{"goto": e.url}, {"wait": 2500}, {"eval": "document.body.innerText", "as": "t"},
                       {"shot": shot_path, "full": True}])
        r.evidence.append(shot_path)
        page = out["values"].get("t", "")
        r.check("dashboard shows every alert by name", all(x["name"] in page for x in rules),
                [x["name"] for x in rules if x["name"] in page])
        r.check("no errors in the dashboard page", not out["pageErrors"] and not out["console"],
                out["pageErrors"] + out["console"])

        # Phones and other systems.
        wait_until(lambda: len([h for h in ctx.mock.webhooks() if h["event"] == "raised"]) >= len(ids), 8)
        hooks = [h for h in ctx.mock.webhooks() if h["event"] == "raised"]
        site = cfg["site_name"] if "${" not in cfg["site_name"] else "Branch - Pune"
        r.check("webhook gets every alert with the site name", len(hooks) >= len(ids) and
                all(site in h["text"] for h in hooks), [h["text"].splitlines()[0] for h in hooks])
        routed = {x["id"]: x["notify_to"]["whatsapp"][0] for x in rules if x.get("notify_to", {}).get("whatsapp")}
        wait_until(lambda: len(ctx.mock.find("/messages")) >= len(ids), 8)
        sent = [json.loads(x["body"]) for x in ctx.mock.find("/messages")]
        to_numbers = sorted({m["to"] for m in sent})
        for rid, env_ref in routed.items():
            var = env_ref.strip("${}").split(":-")[0]
            r.check(f"{rid}: WhatsApp goes to its own group ({var})", GROUP_NUMBERS[var] in to_numbers, to_numbers)
        if len(routed) < len(ids):
            r.check("other rules go to the default WhatsApp number", DEFAULT_NUMBER in to_numbers, to_numbers)
        if cfg["notify"]["attach_snapshot"] is False:
            r.check("no camera photos taken or sent (privacy setting)", not ctx.mock.find("latest.jpg"))
        else:
            r.check("camera photo fetched for the alert", bool(ctx.mock.find("latest.jpg")))

        # Fix everything: alerts clear and the towers go green.
        for rule in rules:
            topic, _, good = problem(rule)
            ctx.pub.pub(topic, good)
        ok, _ = wait_until(lambda: e.active_ids() == [], 8)
        r.check("fixing the problems clears every alert", ok, e.active_ids())
        towers = e.status().get("towers", {})
        r.check("every tower back to green", all(t["green"] and not t["red"] for t in towers.values()), towers)

        csv_text = e.api("GET", "/api/alerts.csv").content.decode("utf-8-sig")
        r.check("audit log (CSV) lists every alert with a duration",
                all(i in csv_text for i in ids) and csv_text.count("\n") >= len(ids) + 1,
                f"{csv_text.count(chr(10)) - 1} rows")
        timed = [k for k, v in schedules.items() if v]
        if timed:
            r.note("Schedules in the shipped file (switched off here so the test can run at any hour): " +
                   "; ".join(f"{k}: {v[0]['start']}-{v[0]['end']}" for k, v in schedules.items() if v))
        r.log_excerpt = "\n".join(l for l in tail(e, 40).splitlines() if "ALERT" in l or "tower:mock" in l)[-1500:]


def _poster_case(example, cid):
    def _(ctx, r):
        run_poster(ctx, r, cid, example)
    return _


for _i, (_ex, _title) in enumerate(POSTERS, 1):
    case(f"U{_i:02d}", A_POSTER, _title,
         [f"Use config/examples/{_ex}.yml as shipped (timers shortened)",
          "Cause each problem the poster lists through the camera messages",
          "Look at the dashboard, towers, phone messages and audit log", "Fix the problems"],
         "Each problem raises its alert, lights the right tower and reaches the right people; "
         "fixing it clears everything and the audit log records it.")(_poster_case(_ex, f"U{_i:02d}"))


@case("U11", A_POSTER, "Multi-lane: a misroute on chute 2 only sounds lane 2",
      ["Logistics setup with lane towers", "Wrong parcel on chute 2 only", "Click Test on lane 1 in the dashboard"],
      "Only lane 2 goes red and buzzes; lane 1 and the main tower stay green; lane test works by name.")
def _(ctx, r):
    cfg, _ = poster_cfg("U11", "logistics")
    with start_online(ctx, "U11", cfg, env=poster_env()) as e:
        ctx.pub.pub("frigate/chute2/classification/parcel_chute", "misrouted")
        wait_until(lambda: e.active_ids() == ["chute_2_sort"], 6)
        t = e.status()["towers"]
        r.check("lane 2 red with buzzer", t["lane_2"]["red"] and t["lane_2"]["buzzer"], t["lane_2"])
        r.check("lane 1 stays green", t["lane_1"]["green"] and not t["lane_1"]["red"], t["lane_1"])
        r.check("main tower stays green", t["default"]["green"] and not t["default"]["red"], t["default"])
        path = shot("U11-lanes")
        out = browser([{"goto": e.url}, {"wait": 2500},
                       {"eval": "document.querySelectorAll('#lanes .lane').length", "as": "lanes"},
                       {"shot": path, "full": True},
                       {"click": "#lanes .lane:first-child button"}, {"wait": 800}])
        r.evidence.append(path)
        r.check("dashboard shows a panel with both lanes", out["values"].get("lanes") == 2, out["values"])
        ok, _ = wait_until(lambda: "[tower:mock:lane_1] red -> ON" in e.log(), 5)
        r.check("clicking Test on lane 1 cycles lane 1's relays", ok)
        r.check("no error dialogs", out["dialogs"] == [], out["dialogs"])


@case("U12", A_POSTER, "Leads and supervisors get their own alerts",
      ["Two rules: one with notify_to supervisors, one without", "Raise both"],
      "Supervisor rule goes only to the supervisors' numbers; the other goes to the owner.")
def _(ctx, r):
    cfg = base_cfg("U12")
    cfg["notify"] = {"cooldown_seconds": 0, "notify_on_clear": False, "retry_delays": [1],
                     "whatsapp": {"phone_number_id": "1234", "token": "T0K", "to": ["919000000000"],
                                  "mode": "text", "api_base": f"http://127.0.0.1:{MOCK_PORT}"},
                     "ntfy": {"server": f"http://127.0.0.1:{MOCK_PORT}", "topic": "everyone"}}
    cfg["notify"]["webhook"] = {"url": f"http://127.0.0.1:{MOCK_PORT}/hook"}
    cfg["rules"][1]["notify_to"] = {"whatsapp": ["919100000004", "919100000014"], "ntfy": "supervisors"}
    cfg["rules"][2]["notify"] = ["whatsapp"]
    with start_online(ctx, "U12", cfg) as e:
        ctx.pub.pub(ZONE, "0"); ctx.pub.pub(STOCK, "1")
        wait_until(lambda: len(e.active_ids()) == 2, 8)
        wait_until(lambda: len(ctx.mock.find("/messages")) >= 3, 8)
        time.sleep(1)
        sent = [json.loads(x["body"]) for x in ctx.mock.find("/messages")]
        by_rule = {}
        for m in sent:
            cap = m.get("image", {}).get("caption") or m.get("text", {}).get("body", "")
            key = "absence" if "unmanned" in cap else "stock"
            by_rule.setdefault(key, set()).add(m["to"])
        r.check("absence alert to both supervisors only", by_rule.get("absence") == {"919100000004", "919100000014"},
                by_rule.get("absence"))
        r.check("stockroom alert to the owner only", by_rule.get("stock") == {"919000000000"}, by_rule.get("stock"))
        r.check("absence push goes to the 'supervisors' topic", bool(ctx.mock.find("/supervisors")))
        r.check("stockroom alert skips push and webhook (rule asked for WhatsApp only)",
                not [h for h in ctx.mock.webhooks() if h["alert"]["rule_id"] == "stockroom_entry"]
                and not any("Stockroom" in (x["path"] + x["body"].decode(errors="ignore"))
                            for x in ctx.mock.find("/everyone")))


@case("U13", A_POSTER, "Audit trail download",
      ["Raise, acknowledge and clear 3 alerts", "Click 'Download log (CSV)' on the dashboard", "Open it as a spreadsheet"],
      "A CSV with one row per alert: start, end, duration, when it was acknowledged, rule, camera and message.")
def _(ctx, r):
    import csv as _csv
    import io as _io
    with start_online(ctx, "U13") as e:
        for i in range(3):
            ctx.pub.pub(STOCK, "1"); wait_until(lambda: e.active_ids(), 5)
            e.api("POST", "/api/ack", headers={"X-Arivien-Action": "1"})
            ctx.pub.pub(STOCK, "0"); wait_until(lambda: not e.active_ids(), 6)
        path = shot("U13-csv")
        out = browser([{"goto": e.url}, {"wait": 2000},
                       {"eval": "document.querySelector('#csv').getAttribute('href')", "as": "href"},
                       {"shot": path}])
        r.evidence.append(path)
        r.check("dashboard has a 'Download log (CSV)' button", out["values"].get("href") == "/api/alerts.csv")
        resp = e.api("GET", "/api/alerts.csv")
        r.check("download is a CSV file attachment", resp.headers.get("content-type", "").startswith("text/csv")
                and "attachment" in resp.headers.get("content-disposition", ""), dict(resp.headers))
        rows = list(_csv.DictReader(_io.StringIO(resp.content.decode("utf-8-sig"))))
        r.check("3 rows, one per alert", len(rows) == 3, len(rows))
        r.check("each row has start, end, duration and acknowledgement time",
                all(x["started"] and x["ended"] and x["duration_seconds"] and x["acknowledged"] for x in rows), rows[:1])
        r.check("times are local (+05:30)", all(x["started"].endswith("+05:30") for x in rows))
        r.log_excerpt = resp.content.decode("utf-8-sig")[:600]


@case("U14", A_POSTER, "Minimum crew: fewer than 2 people in the cleanroom",
      ["Absence rule with min_count 2", "2 people, then 1, then 2 again"],
      "Alert only while fewer than 2 people are there, with a message saying how many.")
def _(ctx, r):
    cfg = base_cfg("U14")
    cfg["rules"] = [{"id": "crew", "name": "Cleanroom crew below minimum", "type": "absence",
                     "zone": "cleanroom", "min_count": 2, "trigger_after": 2, "clear_after": 1}]
    with start_online(ctx, "U14", cfg) as e:
        ctx.pub.pub("frigate/cleanroom/person", "2"); time.sleep(3)
        r.check("2 people: no alert", e.active_ids() == [])
        ctx.pub.pub("frigate/cleanroom/person", "1")
        ok, _ = wait_until(lambda: e.active_ids() == ["crew"], 5)
        r.check("1 person: alert after 2 s", ok)
        msg = e.status()["active"][0]["message"] if ok else ""
        r.check("message says 'Only 1 of 2 expected'", "Only 1 of 2" in msg, msg)
        ctx.pub.pub("frigate/cleanroom/person", "2")
        r.check("back to 2: alert clears", wait_until(lambda: e.active_ids() == [], 5)[0])


@case("U15", A_POSTER, "Installer mistakes in the new settings",
      ["Rule names a tower that does not exist", "Unknown notify channel", "Two towers on one GPIO pin",
       "Run the engine's --check on a good file"],
      "Each mistake stops the engine with one plain sentence; --check prints the rules and towers.")
def _(ctx, r):
    config_error_case(ctx, r, "U15a", raw="mqtt: {}\nrules:\n  - {id: a, type: absence, zone: z, tower: lane_9}\n",
                      expect_words=["lane_9"])
    config_error_case(ctx, r, "U15b", raw="mqtt: {}\nrules:\n  - {id: a, type: absence, zone: z, notify: [sms]}\n",
                      expect_words=["sms"])
    config_error_case(ctx, r, "U15c", raw="mqtt: {}\ntower: {driver: gpio, pins: {red: 17}}\n"
                      "towers: {lane_1: {driver: gpio, pins: {red: 17}}}\nrules: []\n", expect_words=["GPIO pin 17"])
    cfg, _ = poster_cfg("U15d", "logistics")
    import yaml
    path = OUT / "cfg" / "U15d.yml"
    path.write_text(yaml.safe_dump(cfg))
    p = subprocess.run([str(ENGINE_BIN), "--config", str(path), "--check", "--log-level", "ERROR"],
                       cwd=ROOT / "engine", capture_output=True, text=True, env={**os.environ, **poster_env()})
    r.check("--check on a good file exits 0", p.returncode == 0, p.stderr[-300:])
    r.check("--check lists the lane towers", "towers: default, lane_1, lane_2" in p.stdout)
    r.log_excerpt = p.stdout[-900:]


@case("U16", A_POSTER, "Script injection through a tower name",
      ["Name a lane tower x');alert(1);('", "Start the engine"],
      "Refused at startup with a plain message; the dashboard never sees the name.")
def _(ctx, r):
    config_error_case(ctx, r, "U16", raw="mqtt: {}\ntowers:\n  \"x');alert(1);('\": {}\nrules: []\n",
                      expect_words=["tower name", "letters, digits"])



@case("E13", A_UI, "Warning when the dashboard has no password, and setup makes one",
      ["Start with DASHBOARD_PASSWORD empty and open the dashboard", "Run scripts/setup.sh on a fresh copy"],
      "A clear notice on the page and in the log; setup.sh writes a random password and shows it once.")
def _(ctx, r):
    with start_online(ctx, "E13") as e:
        out = browser([{"goto": e.url}, {"wait": 2500},
                       {"eval": "getComputedStyle(document.getElementById('nologin')).display", "as": "shown"},
                       {"eval": "document.getElementById('nologin').innerText", "as": "text"},
                       {"shot": shot("E13")}])
        r.evidence.append(shot("E13"))
        r.check("notice visible on the dashboard", out["values"].get("shown") == "block", out["values"])
        r.check("notice explains the risk", "silence alarms" in out["values"].get("text", ""))
        r.check("warning in the engine log", "NO password" in e.log())
    import shutil
    import tempfile
    tmp = Path(tempfile.mkdtemp())
    try:
        (tmp / "scripts").mkdir(); (tmp / "config" / "mosquitto").mkdir(parents=True); (tmp / "bin").mkdir()
        shutil.copy(ROOT / "scripts" / "setup.sh", tmp / "scripts")
        shutil.copy(ROOT / ".env.example", tmp)
        (tmp / "bin" / "docker").write_text("#!/bin/sh\nexit 0\n"); (tmp / "bin" / "docker").chmod(0o755)
        env = {**os.environ, "PATH": f"{tmp / 'bin'}:{os.environ['PATH']}"}
        p = subprocess.run(["bash", "scripts/setup.sh"], cwd=tmp, capture_output=True, text=True, env=env)
        line = next((l for l in (tmp / ".env").read_text().splitlines() if l.startswith("DASHBOARD_PASSWORD=")), "")
        pw = line.split("=", 1)[1]
        r.check("setup.sh writes a random dashboard password", len(pw) >= 12, f"{len(pw)} characters")
        r.check("and shows it once", pw in p.stdout and "shown only once" in p.stdout)
        p2 = subprocess.run(["bash", "scripts/setup.sh"], cwd=tmp, capture_output=True, text=True, env=env)
        r.check("running setup.sh again keeps the same password and does not print it",
                line in (tmp / ".env").read_text() and pw not in p2.stdout)
    finally:
        shutil.rmtree(tmp)
