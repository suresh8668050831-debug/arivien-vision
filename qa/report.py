"""Build the detailed test-case PDF from qa/out/results-*.json.

    python report.py --final final --first run1 --before <probe_before.json> --out test-report.pdf
"""

import argparse
import base64
import datetime as dt
import html
import json
import subprocess
from pathlib import Path

from infra import OUT, QA

E = html.escape
COLORS = {"PASS": "#1f9d55", "FAIL": "#d93025", "LIMITATION": "#c77700", "NOT RUN": "#6b7280", "FIXED": "#1f6feb"}

CSS = """
@page { size: A4; margin: 14mm 13mm 16mm; }
* { box-sizing: border-box; }
body { font: 10.5pt/1.45 -apple-system, "Segoe UI", Roboto, "Noto Sans", "Noto Sans Devanagari", "Noto Sans Telugu", sans-serif; color: #1d2329; margin: 0; }
h1 { font-size: 20pt; margin: 0 0 6px; }
h2 { font-size: 14pt; margin: 22px 0 8px; padding-bottom: 4px; border-bottom: 2px solid #1d2329; break-after: avoid; }
h3 { font-size: 11.5pt; margin: 0; }
.cover { height: 255mm; display: flex; flex-direction: column; justify-content: center; }
.brand { letter-spacing: .35em; font-weight: 700; font-size: 11pt; color: #555; }
.sub { color: #555; font-size: 12pt; }
.kpis { display: flex; gap: 10px; margin: 26px 0; }
.kpi { flex: 1; border: 1px solid #d0d7de; border-radius: 8px; padding: 12px; }
.kpi b { display: block; font-size: 22pt; }
.pill { display: inline-block; padding: 1px 8px; border-radius: 99px; color: #fff; font-size: 8.5pt; font-weight: 700; white-space: nowrap; }
table { width: 100%; border-collapse: collapse; margin: 6px 0 10px; font-size: 9.5pt; }
th, td { text-align: left; vertical-align: top; padding: 5px 6px; border-bottom: 1px solid #e3e7eb; }
th { background: #f4f6f8; font-weight: 600; }
.case { border: 1px solid #d0d7de; border-radius: 8px; padding: 10px 12px; margin: 0 0 12px; break-inside: avoid; }
.case.big { break-inside: auto; }
.head { display: flex; gap: 8px; align-items: baseline; margin-bottom: 6px; }
.id { font-weight: 700; color: #555; }
.lbl { font-weight: 600; font-size: 9pt; color: #555; text-transform: uppercase; letter-spacing: .04em; margin-top: 6px; }
ol { margin: 2px 0 4px 18px; padding: 0; }
pre { background: #f6f8fa; border: 1px solid #e3e7eb; border-radius: 6px; padding: 6px 8px; font-size: 7.8pt; white-space: pre-wrap; word-break: break-all; margin: 4px 0; }
.ok { color: #1f9d55; font-weight: 700; } .no { color: #d93025; font-weight: 700; }
img.shot { max-width: 100%; max-height: 120mm; border: 1px solid #d0d7de; border-radius: 6px; margin-top: 6px; }
.note { background: #fff8e6; border-left: 3px solid #c77700; padding: 6px 8px; margin: 6px 0; font-size: 9.5pt; }
.small { font-size: 9pt; color: #555; }
.pb { break-before: page; }
code { font-size: 9pt; background: #f4f6f8; padding: 0 3px; border-radius: 3px; }
"""


def pill(s):
    return f'<span class="pill" style="background:{COLORS.get(s, "#555")}">{E(s)}</span>'


def img(path):
    p = Path(path)
    if not p.exists():
        return ""
    return f'<img class="shot" src="data:image/png;base64,{base64.b64encode(p.read_bytes()).decode()}">'


def build(final, first, probe_before, fixes, envinfo, rust_first=None):
    counts = {s: sum(1 for c in final if c["status"] == s) for s in COLORS}
    total = len(final)
    out = [f"<style>{CSS}</style>"]
    out.append(f"""<div class="cover">
      <div class="brand">ARIVIEN VISION</div>
      <h1>User-level test report</h1>
      <div class="sub">Every feature tested the way a shop owner and an installer would use it, including
      what happens when things go wrong: broker crash, Frigate crash, internet down, power cut, unplugged relay,
      hostile input.</div>
      <div class="kpis">
        <div class="kpi"><b>{total}</b>test cases</div>
        <div class="kpi" style="border-color:{COLORS['PASS']}"><b style="color:{COLORS['PASS']}">{counts['PASS']}</b>pass</div>
        <div class="kpi" style="border-color:{COLORS['FAIL']}"><b style="color:{COLORS['FAIL']}">{counts['FAIL']}</b>fail</div>
        <div class="kpi" style="border-color:{COLORS['LIMITATION']}"><b style="color:{COLORS['LIMITATION']}">{counts['LIMITATION']}</b>known limitation</div>
        <div class="kpi"><b style="color:{COLORS['NOT RUN']}">{counts['NOT RUN']}</b>not run</div>
      </div>
      <div class="kpis">
        <div class="kpi" style="border-color:{COLORS['FIXED']}"><b style="color:{COLORS['FIXED']}">{len(fixes)}</b>bugs found and fixed</div>
        <div class="kpi"><b>{sum(len(c['checks']) for c in final)}</b>individual checks</div>
        <div class="kpi"><b>{round(sum(c['seconds'] for c in final) / 60, 1)}</b>minutes of testing</div>
      </div>
      <p class="small">{E(envinfo)}</p>
    </div>""")

    # ---- how tested
    out.append('<h2 class="pb">How the testing was done</h2>')
    out.append("""<p>Nothing was simulated inside the program. Each case starts the real engine as its own process,
    exactly as on the box, and talks to it only from the outside:</p>
    <table><tr><th>Part of a real shop</th><th>What stood in for it during the tests</th></tr>
    <tr><td>Message broker (Mosquitto)</td><td>A real Mosquitto 2.0 broker with a password, started, killed and restarted by the tests</td></tr>
    <tr><td>Frigate and the cameras</td><td>A test client that publishes exactly the messages Frigate publishes (zone counts, tray states, online/offline, last will)</td></tr>
    <tr><td>The shop owner's browser</td><td>Real Chromium, clicking buttons and reading the page; screenshots below are from it</td></tr>
    <tr><td>Webhook, WhatsApp, ntfy push</td><td>A local web server that records every request and can be switched to down, slow, hanging or erroring</td></tr>
    <tr><td>USB relay board</td><td>A virtual serial port; the bytes the engine sends are decoded and checked</td></tr>
    <tr><td>Raspberry Pi GPIO pins</td><td>The engine's mock pins (ARIVIEN_GPIO_PIN_FACTORY=mock): every pin level is logged and checked</td></tr>
    <tr><td>Frigate accepting the camera config</td><td>Frigate 0.18.4's own config parser, run on the shipped file</td></tr></table>
    <p>To keep the run short, rule timers were shortened (for example absence after 4 s instead of 2 minutes);
    the logic is identical.</p>
    <h3>Run it yourself in VS Code</h3>
    <ol><li>Open the <code>arivien-vision</code> folder in VS Code and a terminal (<code>Ctrl+`</code>).</li>
    <li>Unit tests: <code>cd engine</code> then <code>cargo test</code> (or the rust-analyzer Run buttons).</li>\n    <li>Build the engine the suite starts: <code>cargo build --release</code>.</li>
    <li>This user-level suite (needs Mosquitto and Node Playwright): <code>cd qa</code> then <code>python run.py --label mine</code>.</li>
    <li>One case only, e.g. the broker crash: <code>python run.py D02</code>.</li></ol>""")

    # ---- bugs fixed
    out.append('<h2 class="pb">Bugs found and fixed</h2>')
    out.append("<p>Each bug was reproduced against the real engine first, then fixed in place (no feature removed), "
               "then the same test was run again. Regression unit tests were added for every one.</p>")
    out.append("<table><tr><th>#</th><th>What went wrong</th><th>Found by</th><th>Severity</th><th>Fix</th><th>Retest</th></tr>")
    status_by_id = {c["id"]: c["status"] for c in final}
    for i, f in enumerate(fixes, 1):
        rt = " / ".join(f"{t}: {status_by_id.get(t, '?')}" for t in f["retest"])
        out.append(f"<tr><td>{i}</td><td><b>{E(f['title'])}</b><br><span class='small'>{E(f['before'])}</span></td>"
                   f"<td>{E(f['found'])}</td><td>{E(f['level'])}</td><td>{E(f['fix'])}</td><td>{E(rt)}</td></tr>")
    out.append("</table>")

    if first:
        fails = [c for c in first if c["status"] == "FAIL"]
        out.append("<h3>Round 1 of the full suite (after the first fixes)</h3>")
        out.append(f"<p>{len(first)} cases: {sum(c['status'] == 'PASS' for c in first)} pass, {len(fails)} fail. "
                   "The failures and what they turned out to be:</p><table><tr><th>Case</th><th>Failed check</th><th>Cause</th></tr>")
        cause = {"C05": "Real bug: config names were put into the page without escaping (fixed).",
                 "G02": "Real bug: ntfy push with a picture always failed because of the emoji in an HTTP header (fixed).",
                 "F01": "Test timing: the buzzer did switch off, 0.5 s after the test stopped watching (test window widened).",
                 "G05": "Test timing: the server came back before the first attempt (test now waits for the failure)."}
        for c in fails:
            bad = "; ".join(f"{l}: {d}" for l, ok, d in c["checks"] if not ok)
            out.append(f"<tr><td>{E(c['id'])}</td><td class='small'>{E(bad[:220])}</td><td>{E(cause.get(c['id'], ''))}</td></tr>")
        out.append("</table>")

    out.append("<h3>Round 2</h3><p>All 86 cases were run again on the fixed code. Two failed because of mistakes "
               "in the tests, not in the product: E07 reused round 1's alert database (it saw 4 history rows instead of 2), "
               "and G02 still looked for the ntfy title in the HTTP headers after the fix moved it into the address. "
               "Both tests were corrected and run again; both pass.</p>")

    posters = [c for c in final if c["id"].startswith("U")]
    if posters:
        out.append('<h2 class="pb">Round 3: the ten industry posters</h2>')
        out.append("<p>The ten Arivien posters (campus, logistics, key &amp; dispatch, warehouse, remote owner, retail, "
                   "pharma, medical, automobile, aerospace) were checked one by one against the software. Every poster's "
                   "three checks (wrong item, empty desk or station, restricted entry), the tower or buzzer, and the photo "
                   "alerts on WhatsApp and phone already existed. These promises on the posters did not, so they were built:</p>")
        out.append("<table><tr><th>Poster promise</th><th>What was missing</th><th>What was built</th></tr>" + "".join(
            f"<tr><td>{E(a)}</td><td>{E(b)}</td><td>{E(c)}</td></tr>" for a, b, c in POSTER_GAPS) + "</table>")
        out.append("<p>After that, the three Medium findings from the code review were fixed (see the last three "
                   "bugs in the table above). The empty-station limitation (D13) is now a normal passing case.</p>")
        out.append(f"<p>Then the whole suite ({len(final)} cases, including {len(posters)} poster cases) was run again on the "
                   "new code. Cases U01 to U10 start the engine with each poster's ready-made setup, cause every problem "
                   "the poster lists through real camera messages, and check the dashboard, towers, phone messages and "
                   "audit log, then fix the problems and check that everything clears. The results below are this final run.</p>")

    if rust_first:
        out.append('<h2 class="pb">Round 4: the engine rewritten in Rust</h2>')
        out.append("<p>The whole engine was converted from Python to Rust: rules, timers, schedules, towers (mock, "
                   "GPIO, USB relay), WhatsApp / ntfy / webhook with the message outbox, the alert log, the dashboard "
                   "and API, the MQTT link, <code>--check</code> and the demo simulator. Log lines, error messages, "
                   "API answers and the dashboard are the same, so this test suite (still in Python, because it only "
                   "talks to the engine from outside) was run unchanged against the new program. Only the cases that "
                   "started Python directly were adapted: K03 installs with <code>cargo install</code>, K05 runs "
                   "<code>cargo test</code>, F03 uses the engine's own mock pins.</p>")
        rf = [c for c in rust_first if c["status"] == "FAIL"]
        out.append(f"<p>First run on the Rust engine: {len(rust_first)} cases, "
                   f"{sum(c['status'] == 'PASS' for c in rust_first)} pass, {len(rf)} fail.</p>")
        if rf:
            out.append("<table><tr><th>Case</th><th>Failed check</th><th>Cause</th></tr>")
            for c in rf:
                bad = "; ".join(f"{l}: {d}" for l, ok, d in c["checks"] if not ok)
                why = {"A14": "Header name sent in lower case by the new HTTP client (fixed, see the bug table)."}.get(c["id"], "")
                out.append(f"<tr><td>{E(c['id'])}</td><td class='small'>{E(bad[:220])}</td><td>{E(why)}</td></tr>")
            out.append("</table>")
        out.append("<p>Every example config also gives byte-for-byte the same <code>--check</code> output from both "
                   "engines. All 101 Python unit test cases were ported to Rust (77 test functions, because cases that pytest repeated with different inputs became one test with a loop) and all pass. The Python engine was removed "
                   "only after that; it stays in the git history. The results below are the final run on the Rust "
                   "engine.</p>")

    # ---- summary table
    out.append('<h2 class="pb">All cases at a glance (final run)</h2>')
    area = None
    out.append("<table><tr><th>ID</th><th>Test case</th><th>Result</th><th>Time</th></tr>")
    for c in final:
        if c["area"] != area:
            area = c["area"]
            out.append(f"<tr><th colspan='4'>{E(area)}</th></tr>")
        out.append(f"<tr><td>{E(c['id'])}</td><td>{E(c['title'])}</td><td>{pill(c['status'])}</td><td>{c['seconds']} s</td></tr>")
    out.append("</table>")

    # ---- details
    area = None
    for c in final:
        if c["area"] != area:
            area = c["area"]
            out.append(f'<h2 class="pb">{E(area)}</h2>')
        big = " big" if c["evidence"] else ""
        out.append(f'<div class="case{big}"><div class="head"><span class="id">{E(c["id"])}</span>'
                   f'<h3>{E(c["title"])}</h3><span style="flex:1"></span>{pill(c["status"])}</div>')
        out.append('<div class="lbl">Steps</div><ol>' + "".join(f"<li>{E(s)}</li>" for s in c["steps"]) + "</ol>")
        out.append(f'<div class="lbl">Expected</div><div>{E(c["expected"])}</div>')
        if c["checks"]:
            out.append('<div class="lbl">What actually happened</div><table><tr><th style="width:44%">Check</th><th style="width:8%"></th><th>Measured / observed</th></tr>')
            for label, ok, detail in c["checks"]:
                mark = '<span class="ok">✓</span>' if ok else '<span class="no">✗</span>'
                out.append(f"<tr><td>{E(label)}</td><td>{mark}</td><td class='small'>{E(str(detail)[:300])}</td></tr>")
            out.append("</table>")
        for n in c["notes"]:
            out.append(f'<div class="note">{E(n)}</div>')
        if c.get("log"):
            out.append(f'<div class="lbl">Log / data excerpt</div><pre>{E(c["log"][-1100:])}</pre>')
        for p in c["evidence"]:
            out.append(img(p))
        out.append("</div>")
    return "<!DOCTYPE html><html><head><meta charset='utf-8'><title>Arivien Vision test report</title></head><body>" + \
        "".join(out) + "</body></html>"


FIXES = [
    dict(title="One bad camera message stopped all monitoring", level="High", found="Probe P1, case C01",
         before="Sending 'inf' on a count topic crashed the MQTT thread. After that no camera data was processed "
                "while the dashboard still said 'All clear'.",
         fix="Counts are parsed safely (NaN, infinity, negative, absurd values ignored); each rule is isolated; "
             "the MQTT client never lets a callback error kill its thread.", retest=["C01"]),
    dict(title="Broker crash went unnoticed", level="High", found="Probe P2, case D02",
         before="With the broker killed the dashboard stayed green; no alert, no buzzer.",
         fix="New built-in 'Monitoring link lost' critical alert after 30 s without the broker (also when it is "
             "never reachable or the password is wrong).", retest=["D02", "C07", "D01"]),
    dict(title="Frigate never starting went unnoticed", level="Medium", found="Probe P3, case D05",
         before="If Frigate never came up, nothing ever reported it.",
         fix="'Frigate offline' also fires when Frigate has not reported within 60 s of the broker connecting.",
         retest=["D05", "D04"]),
    dict(title="Another website could silence alarms", level="Medium", found="Probe P4, case E11",
         before="A web page open on any PC in the shop could send 'acknowledge' or 'test tower' to the box.",
         fix="Buttons now need a custom header that other sites cannot send; optional dashboard password.",
         retest=["E11", "E12"]),
    dict(title="Alerts lost when the internet blinked", level="Medium", found="Probe P7, case D06",
         before="If the notification server was down at the moment of the alert, the message was simply lost.",
         fix="Retries after 2, 5, 15 and 30 s; WhatsApp retries only the numbers that failed.",
         retest=["D06", "D08", "G05"]),
    dict(title="One hung service delayed every other notification", level="Medium", found="Code reading, unit test",
         before="All channels shared one queue: a WhatsApp outage could hold back the webhook and push for ~2 min.",
         fix="Each channel has its own queue and thread.", retest=["D07", "D10"]),
    dict(title="Phone push with picture never worked", level="High", found="Case G02",
         before="The emoji in the message went into an HTTP header, which must be plain ASCII, so every push with "
                "a snapshot failed (also any Hindi/Telugu rule name).",
         fix="Title, message and tags are sent as URL parameters, which carry any language.", retest=["G02"]),
    dict(title="Frigate refused the shipped camera config", level="High", found="Frigate 0.18.4 parser, case K02",
         before="'record.retain' is an old format; Frigate 0.18 would not start at all.",
         fix="Changed to the 0.18 format (record.motion.days); Hailo, CPU and Jetson options all validated.",
         retest=["K02"]),
    dict(title="Names from the config could inject HTML", level="Low", found="Case C05",
         before="site_name and the Frigate link were inserted into the page unescaped.",
         fix="Escaped, and the link only accepts http(s) addresses.", retest=["C05"]),
    dict(title="Config mistakes printed Python crash dumps", level="Low", found="Probe P6, cases A03-A12, D15",
         before="Typos produced long tracebacks an installer cannot read.",
         fix="One line: 'Cannot start: ...' naming the file, rule or value, exit code 2.",
         retest=["A03", "A04", "A09", "A11", "A12", "D15"]),
    dict(title="API accepted nonsense values; huge messages bloated the page", level="Low", found="Probes P5, P8",
         before="limit=-5 returned the whole history; a 1 MB message made every refresh 1 MB.",
         fix="limit must be 1-1000; payloads over 256 characters are ignored.", retest=["C08", "C02"]),
    dict(title="Container image and hardware access", level="Medium", found="Reviewer tool (crack-review)",
         before="Engine image tagged 'latest', container ran as root, Pi 5 GPIO device path could stop the "
                "container from starting, no CI.",
         fix="Image pinned to a version, runs as user 1000 with group access to the relay device, single "
             "configurable GPIO device, GitHub Actions CI.", retest=["K01"]),
    dict(title="A tower name could run script on the dashboard",
         before="The new lane Test button put the tower name inside onclick code. encodeURIComponent does not "
                "escape a quote, so a name like x');alert(1);(' from the config would run in the owner's browser.",
         found="Crack-review, round 3 (reading the new lane panel)", level="Medium",
         fix="The name now goes in a data attribute and one click handler reads it; tower names are limited to "
             "letters, digits, '_' and '-' and anything else stops the engine with a plain message.",
         retest=["U11", "U16"]),
    dict(title="Lane towers on a second USB relay board could not start in Docker",
         before="The example lane towers use /dev/ttyUSB1, but the compose files only passed the main relay port "
                "into the container, so the engine stopped with 'could not open a device'.",
         found="Crack-review, round 3 (Deployment area)", level="Medium",
         fix="New compose.lanes.yml passes LANE_RELAY_PORT into the container (with the dialout group); "
             "documented in docs/use-cases.md and checked by CI.",
         retest=["U02", "U15"]),
    dict(title="An empty station was not noticed after an engine-only restart",
         before="Frigate sends zone counts only when they change and does not keep them on the broker. After the "
                "engine restarted, an already-empty desk showed 'waiting for data' and never alarmed (case D13, "
                "earlier listed as a known limitation).",
         found="Test D13 and crack-review (Medium)", level="Medium",
         fix="On every connect, and whenever Frigate comes back online, the engine publishes frigate/onConnect; "
             "Frigate answers with its live state (every tracked object and its current zones) and the engine "
             "sets each zone count from it. Checked against Frigate 0.18.4's own code.",
         retest=["D13"]),
    dict(title="Phone messages were lost after about a minute of outage, or on a reboot",
         before="Retries stopped after 5 attempts and the queue was only in memory.",
         found="Crack-review (Medium)", level="Medium",
         fix="Every message is written to an outbox table in the alert database first, and retried for up to 24 h, "
             "also after a power cut. Late messages say so; the dashboard shows how many are waiting; a message "
             "the service refuses (4xx) is not retried so it cannot block the others.",
         retest=["D09", "D17", "D18", "D08", "G05"]),
    dict(title="The dashboard had no password unless one was set by hand",
         before="Anyone on the shop Wi-Fi could open it, silence alarms and download the alert log.",
         found="Crack-review (Medium)", level="Medium",
         fix="scripts/setup.sh now creates a random dashboard password and shows it once. Without a password the "
             "engine logs a warning and the dashboard shows a notice.",
         retest=["E12", "E13"]),
    dict(title="Rust engine: header names sent in lower case", level="Low", found="Case A14 (Rust round 1)",
         before="The new HTTP client sent 'authorization' instead of 'Authorization'. HTTP treats both the same, "
                "but strict receivers and the test's recorder did not.",
         fix="The client now writes header names in the usual capitalised form, as the Python engine did.",
         retest=["A14"]),
]


POSTER_GAPS = [
    ("Lane buzzer, Scales multi-lane (logistics), Multi-bay monitoring (aerospace), work cells (automobile)",
     "Only one tower per box, so an error on lane 2 sounded the same buzzer as lane 1.",
     "Named towers (towers: lane_1, lane_2 ...), each rule picks its tower(s); towers can share one USB relay board; "
     "dashboard panel with every lane and a Test button each; system faults light every tower."),
    ("Notifies leads / supervisors / admin; remote owner gets the after-hours log",
     "Every alert went to every phone.",
     "Per-rule routing: notify: [whatsapp, ntfy] picks channels, notify_to gives the rule its own WhatsApp numbers or "
     "ntfy topic; a blank number falls back to the normal recipients."),
    ("Instant audit trail (key & dispatch), After-hours access log (remote owner)",
     "History was only visible as the last 100 rows on the dashboard.",
     "Download log (CSV) button: every alert with start, end, duration, acknowledgement time, rule and camera; "
     "local times; opens in Excel with Indian scripts; cells can't run as formulas."),
    ("Missing packs (retail), Missing parts (aerospace, automobile), minimum crew",
     "Absence only meant 'nobody there'.",
     "min_count on absence rules ('fewer than 2 people in the cleanroom'), plus missing_item / missing_part states "
     "in the tray models of the example setups."),
    ("One box per industry, ready to install",
     "Only one example configuration (a workshop).",
     "config/examples/ with one file per poster (10), docs/use-cases.md, and arivien-engine --check to validate a file "
     "before installing."),
    ("Room chime (campus), Floor chime & light (retail), Desk buzzer (key & dispatch)",
     "Already possible, but not shown anywhere.",
     "Examples wire a buzzer-only or red+buzzer tower; documented."),
]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--final", default="final")
    ap.add_argument("--first", default="run1")
    ap.add_argument("--out", default=str(OUT / "test-report.pdf"))
    ap.add_argument("--rust-first", default="")
    a = ap.parse_args()
    final = json.loads((OUT / f"results-{a.final}.json").read_text())
    first = json.loads((OUT / f"results-{a.first}.json").read_text()) if (OUT / f"results-{a.first}.json").exists() else []
    env = (f"Run on {dt.datetime.now().strftime('%d %b %Y')} in a Linux cloud machine: engine in Rust 1.97 (release build), test suite in Python 3.13, Mosquitto 2.0.18, "
           "Chromium (Playwright), Frigate 0.18.4 config parser. Not tested here: real cameras, a real Raspberry Pi / "
           "Jetson, a physical relay, real WhatsApp delivery, the Docker image build.")
    rf = OUT / f"results-{a.rust_first}.json"
    rust_first = json.loads(rf.read_text()) if a.rust_first and rf.exists() else None
    page = build(final, first, None, FIXES, env, rust_first)
    html_path = OUT / "test-report.html"
    html_path.write_text(page)
    subprocess.run(["node", "-e", f"""
const {{ chromium }} = require('playwright');
(async () => {{
  const b = await chromium.launch(); const p = await b.newPage();
  await p.goto('file://{html_path}'); await p.waitForTimeout(500);
  await p.pdf({{ path: '{a.out}', format: 'A4', printBackground: true,
    displayHeaderFooter: true, headerTemplate: '<span></span>',
    footerTemplate: '<div style="font-size:8px;width:100%;text-align:center;color:#888">Arivien Vision test report · page <span class=pageNumber></span> of <span class=totalPages></span></div>',
    margin: {{ top: '14mm', bottom: '16mm', left: '13mm', right: '13mm' }} }});
  await b.close();
}})();"""], check=True, cwd=QA)
    print(a.out)


if __name__ == "__main__":
    main()
