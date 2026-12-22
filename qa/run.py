"""Run the user-level test cases and save results for the PDF report.

    python run.py [--label after] [CASE_ID ...]
"""

import argparse
import json
import subprocess
import time
import traceback

import cases  # noqa: F401  (registers the cases)
from infra import ENGINE_PORT, OUT, Broker, MockHTTP, Pub, port_open, wait_until
from registry import CASES, Result


class Ctx:
    def __init__(self):
        self.broker = Broker(); self.broker.start()
        self.mock = MockHTTP(); self.mock.up()
        self.pub = Pub()

    def reconnect_pub(self):
        try:
            self.pub.close()
        except Exception as e:  # the old connection may already be dead after a broker kill
            print(f"       (old test client did not close cleanly: {type(e).__name__}: {e})", flush=True)
        self.pub = Pub(client_id=f"qa-frigate-{time.time():.0f}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--label", default="run")
    ap.add_argument("ids", nargs="*")
    a = ap.parse_args()
    ctx = Ctx()
    results = []
    todo = [c for c in CASES if not a.ids or c["id"] in a.ids]
    for c in todo:
        # clean slate for every case
        if not ctx.broker.running:
            ctx.broker.start(); ctx.reconnect_pub()
        if ctx.mock.server is None:
            ctx.mock.up()
        ctx.mock.reset()
        ctx.pub.pub("frigate/available", b"", retain=True)
        if port_open(ENGINE_PORT):
            subprocess.run(["pkill", "-f", f"--port {ENGINE_PORT}"])
            wait_until(lambda: not port_open(ENGINE_PORT), 5)
        r = Result()
        t0 = time.time()
        try:
            c["fn"](ctx, r)
        except Exception as e:
            r.check("test ran to the end", False, f"{type(e).__name__}: {e}")
            r.log_excerpt = traceback.format_exc()[-1200:]
        status = r.final_status()
        results.append({k: c[k] for k in ("id", "area", "title", "steps", "expected")} | {
            "status": status, "seconds": round(time.time() - t0, 1), "checks": r.checks,
            "evidence": r.evidence, "notes": r.notes, "log": r.log_excerpt})
        print(f"{c['id']:4} {status:10} {time.time() - t0:5.1f}s  {c['title']}", flush=True)
        for label, ok, detail in r.checks:
            if not ok:
                print(f"       x {label}: {detail}", flush=True)
        (OUT / f"results-{a.label}.json").write_text(json.dumps(results, indent=1, ensure_ascii=False, default=str))
    ctx.broker.stop(); ctx.mock.down()
    counts = {s: sum(1 for x in results if x["status"] == s) for s in ("PASS", "FAIL", "LIMITATION", "NOT RUN")}
    print("TOTAL", len(results), counts)


if __name__ == "__main__":
    main()
