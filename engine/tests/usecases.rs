//! Port of tests/test_usecases.py: per-lane towers, routed notifications,
//! audit log export, "fewer than N" checks and the 10 industry example configs.

mod common;

use std::io::Read;

use serialport::SerialPort;
use std::sync::Arc;

use arivien::app::{build, BuildError};
use arivien::engine::{Engine, Sink};
use arivien::notify::{
    http_client, Channel, Notifier, NtfyChannel, WebhookChannel, WhatsAppChannel,
};
use arivien::outputs::{build_towers, serial_users, TowerError, TowerGroup};
use arivien::rules::{build_rule, Rule};
use arivien::store::AlertStore;
use arivien::web::{router, Web};
use common::*;
use serde_json::{json, Value};

const EXAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../config/examples");
const POSTERS: [&str; 10] = [
    "aerospace",
    "automobile",
    "campus",
    "key-dispatch",
    "logistics",
    "medical",
    "pharma",
    "remote-owner",
    "retail",
    "warehouse",
];

fn examples() -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(EXAMPLES)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().map(|x| x == "yml").unwrap_or(false))
        .collect();
    v.sort();
    v
}

fn chute(n: u32, tower: &str) -> Rule {
    rule(
        json!({"id": format!("chute_{}", n), "type": "classification", "camera": format!("chute{}", n),
                "model": "parcel", "bad_states": ["misrouted"], "good_states": ["correct"],
                "trigger_after": 1, "clear_after": 1, "tower": tower}),
    )
}

fn lanes(clock: &FakeClock) -> Arc<TowerGroup> {
    Arc::new(
        build_towers(
            &json!({"tower": {}, "towers": {"lane_1": {}, "lane_2": {"buzzer_seconds": 0}}}),
            clock.clock(),
        )
        .ok()
        .unwrap(),
    )
}

fn tower_err(cfg: Value) -> String {
    match build_towers(&cfg, FakeClock::new().clock()) {
        Err(TowerError::Config(m)) => m,
        Err(e) => panic!("unexpected {:?}", e),
        Ok(_) => panic!("accepted {}", cfg),
    }
}

// ----------------------------------------------------------- per-lane towers

#[test]
fn misroute_on_one_chute_only_lights_that_lane() {
    let clock = FakeClock::new();
    let group = lanes(&clock);
    let eng = Engine::new(
        vec![chute(1, "lane_1"), chute(2, "lane_2")],
        "frigate",
        IST,
        vec![group.clone() as Arc<dyn Sink>],
        clock.clock(),
    )
    .unwrap();
    eng.handle_message("frigate/chute2/classification/parcel", b"misrouted");
    run(&eng, &clock, 2.0);
    let s = group.states();
    assert_eq!(s["lane_2"]["red"], true);
    assert_eq!(s["lane_2"]["buzzer"], true);
    assert_eq!(s["lane_1"]["red"], false);
    assert_eq!(s["lane_1"]["green"], true);
    assert_eq!(s["default"]["red"], false); // the main tower is not involved
    eng.handle_message("frigate/chute2/classification/parcel", b"correct");
    run(&eng, &clock, 2.0);
    assert_eq!(group.states()["lane_2"], tower_state(false, true, false));
}

#[test]
fn rule_can_drive_several_towers() {
    let clock = FakeClock::new();
    let group = lanes(&clock);
    let press = rule(
        json!({"id": "press", "type": "restricted_zone", "zone": "press", "trigger_after": 1,
                            "tower": ["default", "lane_1", "lane_2"]}),
    );
    let eng = Engine::new(
        vec![press],
        "frigate",
        IST,
        vec![group.clone() as Arc<dyn Sink>],
        clock.clock(),
    )
    .unwrap();
    eng.handle_message("frigate/press/person", b"1");
    run(&eng, &clock, 2.0);
    assert!(group
        .states()
        .as_object()
        .unwrap()
        .values()
        .all(|t| t["red"] == true));
}

#[test]
fn ack_on_one_lane_does_not_silence_another() {
    let clock = FakeClock::new();
    let group = Arc::new(
        build_towers(&json!({"tower": {}, "towers": {"lane_1": {"buzzer_seconds": 0}, "lane_2": {"buzzer_seconds": 0}}}), clock.clock())
            .ok()
            .unwrap(),
    );
    let eng = Engine::new(
        vec![chute(1, "lane_1"), chute(2, "lane_2")],
        "frigate",
        IST,
        vec![group.clone() as Arc<dyn Sink>],
        clock.clock(),
    )
    .unwrap();
    eng.handle_message("frigate/chute1/classification/parcel", b"misrouted");
    eng.handle_message("frigate/chute2/classification/parcel", b"misrouted");
    run(&eng, &clock, 2.0);
    {
        let mut st = eng.lock();
        for a in st.active.iter_mut() {
            a.id = Some(if a.rule_id == "chute_1" { 1 } else { 2 });
        }
    }
    eng.acknowledge(Some(1));
    let s = group.states();
    assert_eq!(s["lane_1"]["buzzer"], false); // silenced, still red until fixed
    assert_eq!(s["lane_1"]["red"], true);
    assert_eq!(s["lane_2"]["buzzer"], true);
}

#[test]
fn tower_false_drives_no_tower() {
    let r = rule(json!({"id": "x", "type": "absence", "zone": "z", "tower": false}));
    assert!(!r.tower && r.towers.is_empty());
}

#[test]
fn unknown_tower_name_is_a_config_error() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = json!({"mqtt": {}, "database": dir.path().join("a.db").to_str().unwrap(),
                     "rules": [{"id": "x", "type": "absence", "zone": "z", "tower": "lane_9"}]});
    match build(&cfg) {
        Err(BuildError::Config(m)) => assert!(m.contains("lane_9"), "{}", m),
        _ => panic!("lane_9 accepted"),
    }
}

#[test]
fn two_towers_on_one_gpio_pin_rejected() {
    let m = tower_err(json!({"tower": {"driver": "gpio", "pins": {"red": 17}},
                             "towers": {"lane_1": {"driver": "gpio", "pins": {"red": 17}}}}));
    assert!(m.contains("GPIO pin 17"), "{}", m);
}

#[test]
fn towers_on_one_usb_board_share_the_port() {
    let (mut master, slave) = serialport::TTYPort::pair().unwrap();
    let path = slave.name().unwrap();
    drop(slave);
    let group = build_towers(
        &json!({"tower": {}, "towers": {
            "lane_1": {"driver": "serial", "port": path, "relays": {"red": 1, "buzzer": 2}},
            "lane_2": {"driver": "serial", "port": path, "relays": {"red": 3, "buzzer": 4}}}}),
        FakeClock::new().clock(),
    )
    .ok()
    .unwrap();
    assert_eq!(serial_users(&path), Some(2)); // opened once, used by both lanes
    group.close();
    assert_eq!(serial_users(&path), None); // closed when the last lane let go
    let mut written = vec![0u8; 256];
    std::thread::sleep(std::time::Duration::from_millis(100));
    let n = master.read(&mut written).unwrap_or(0);
    let written = &written[..n];
    assert!(written.windows(4).any(|w| w == [0xA0, 3, 0, 0xA3])); // lane 2's red relay was driven
}

#[test]
fn system_alerts_light_every_tower() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = json!({"mqtt": {}, "database": dir.path().join("a.db").to_str().unwrap(), "towers": {"lane_1": {}},
                     "rules": [{"id": "x", "type": "absence", "zone": "z"}]});
    let b = build(&cfg).ok().unwrap();
    let st = b.engine.lock();
    let system: Vec<_> = st
        .rules
        .iter()
        .filter(|r| r.type_name() == "system")
        .collect();
    assert!(!system.is_empty() && system.iter().all(|r| r.towers == vec!["default", "lane_1"]));
    b.tower.close();
}

// ---------------------------------------------------- routed notifications

fn notifier_with(channels: Vec<(String, Box<dyn Channel>)>) -> Notifier {
    Notifier::with_channels(
        &json!({"retry_delays": [0.01], "cooldown_seconds": 0}),
        None,
        IST,
        "Arivien",
        None,
        Some(channels),
    )
    .unwrap()
}

#[test]
fn rule_recipients_override_default_whatsapp_numbers() {
    let srv = HttpRecorder::start();
    let wa = WhatsAppChannel::new(
        &json!({"phone_number_id": "1", "token": "t", "to": ["910000000001"], "mode": "text", "api_base": srv.url}),
        http_client(5.0),
        IST,
    );
    let n = notifier_with(vec![("whatsapp".into(), Box::new(wa))]);
    let lead = rule(json!({"id": "bay", "type": "absence", "zone": "bay",
                           "notify_to": {"whatsapp": ["919999999991", "919999999992"]}}));
    let plain = rule(json!({"id": "desk", "type": "absence", "zone": "desk"}));
    n.alert_raised(&mut alert("bay", "Bay", "absence", now()), &lead);
    assert!(wait_for(|| srv.requests().len() == 2, 3.0));
    n.alert_raised(&mut alert("desk", "Desk", "absence", now()), &plain);
    assert!(wait_for(|| srv.requests().len() == 3, 3.0));
    let tos: Vec<String> = srv
        .requests()
        .iter()
        .map(|r| r.json()["to"].as_str().unwrap().to_string())
        .collect();
    let mut first = tos[..2].to_vec();
    first.sort();
    assert_eq!(first, vec!["919999999991", "919999999992"]); // supervisors, not the owner
    assert_eq!(tos[2], "910000000001");
    assert_eq!(
        srv.requests()[0]
            .headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .unwrap()
            .1,
        "Bearer t"
    );
}

#[test]
fn whatsapp_text_mode_uploads_the_snapshot() {
    let srv = HttpRecorder::start();
    let mut wa = WhatsAppChannel::new(
        &json!({"phone_number_id": "1", "token": "t", "to": "910000000001", "mode": "text", "api_base": srv.url}),
        http_client(5.0),
        IST,
    );
    wa.send(
        "raised",
        &alert("bay", "Bay", "absence", now()),
        "hello",
        Some(b"\xff\xd8jpeg"),
        None,
    )
    .unwrap();
    let seen = srv.requests();
    assert_eq!(seen[0].path(), "/v21.0/1/media");
    assert_eq!(seen[1].json()["image"]["id"], "m1");
    assert_eq!(seen[1].json()["image"]["caption"], "hello");
}

#[test]
fn rule_can_pick_channels_and_ntfy_topic() {
    let srv = HttpRecorder::start();
    let ntfy = NtfyChannel::new(
        &json!({"topic": "everyone", "server": srv.url}),
        http_client(5.0),
    );
    let hook = WebhookChannel::new(&json!({"url": format!("{}/x", srv.url)}), http_client(5.0));
    let n = notifier_with(vec![
        ("ntfy".into(), Box::new(ntfy)),
        ("webhook".into(), Box::new(hook)),
    ]);
    let r = rule(
        json!({"id": "lab", "type": "restricted_zone", "zone": "lab",
                        "notify": ["ntfy"], "notify_to": {"ntfy": "lab-admins"}}),
    );
    n.alert_raised(&mut alert("lab", "Lab", "restricted_zone", now()), &r);
    assert!(wait_for(|| srv.requests().len() == 1, 3.0));
    std::thread::sleep(std::time::Duration::from_millis(200));
    let seen = srv.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path(), "/lab-admins"); // webhook skipped
}

#[test]
fn unset_recipient_variable_falls_back_to_default() {
    let r = rule(
        json!({"id": "x", "type": "absence", "zone": "z", "notify_to": {"whatsapp": [""], "ntfy": ""}}),
    );
    assert!(r.notify_to.is_empty() && r.notify);
}

#[test]
fn bad_routing_config_is_rejected() {
    for (bad, msg) in [
        (json!({"notify": ["sms"]}), "unknown notify channel"),
        (json!({"notify_to": {"email": "a@b"}}), "not 'email'"),
        (json!({"notify_to": {"ntfy": "a/b"}}), "single topic"),
        (json!({"tower": 5}), "'tower' must be"),
        (json!({"min_count": 0}), "min_count"),
    ] {
        let mut cfg = json!({"id": "x", "type": "absence", "zone": "z"});
        for (k, v) in bad.as_object().unwrap() {
            cfg[k] = v.clone();
        }
        let err = build_rule(&cfg).unwrap_err();
        assert!(err.contains(msg), "{} -> {}", cfg, err);
    }
}

#[test]
fn notify_false_still_works() {
    assert!(!rule(json!({"id": "x", "type": "absence", "zone": "z", "notify": false})).notify);
}

// ------------------------------------------------------- fewer than N

#[test]
fn min_count_alerts_when_below_minimum() {
    let clock = FakeClock::new();
    let r = rule(
        json!({"id": "clean", "type": "absence", "zone": "cleanroom", "min_count": 2,
                        "trigger_after": 10, "clear_after": 2}),
    );
    let (eng, rec) = engine_with(vec![r], &clock);
    eng.handle_message("frigate/cleanroom/person", b"2");
    run(&eng, &clock, 30.0);
    assert!(rec.events().is_empty());
    eng.handle_message("frigate/cleanroom/person", b"1");
    run(&eng, &clock, 11.0);
    assert_eq!(rec.events(), vec![ev("raised", "clean")]);
    let msg = eng.status()["active"][0]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg.contains("Only 1 of 2 expected people"), "{}", msg);
    eng.handle_message("frigate/cleanroom/person", b"3");
    run(&eng, &clock, 3.0);
    assert_eq!(rec.last(), Some(ev("cleared", "clean")));
}

// ------------------------------------------------------------ audit log

fn audit_client(dir: &tempfile::TempDir) -> (axum::Router, FakeClock) {
    let clock = FakeClock::at(now());
    let store = Arc::new(AlertStore::open(dir.path().join("a.db").to_str().unwrap()).unwrap());
    let group = Arc::new(
        build_towers(
            &json!({"tower": {}, "towers": {"lane_1": {}}}),
            clock.clock(),
        )
        .ok()
        .unwrap(),
    );
    let r = rule(
        json!({"id": "evil", "type": "classification", "camera": "c", "model": "m",
                        "name": "=HYPERLINK(\"http://x\")", "bad_states": ["=1+1"], "trigger_after": 1,
                        "clear_after": 1}),
    );
    let eng = Arc::new(
        Engine::new(
            vec![r],
            "frigate",
            IST,
            vec![store.clone(), group.clone() as Arc<dyn Sink>],
            clock.clock(),
        )
        .unwrap(),
    );
    eng.handle_message("frigate/c/classification/m", b"=1+1");
    run(&eng, &clock, 2.0);
    eng.handle_message("frigate/c/classification/m", b"ok");
    run(&eng, &clock, 2.0);
    (
        router(Web::new(eng, group, store, None, "QA", &json!({}))),
        clock,
    )
}

/// Parse CSV the way a spreadsheet would (quotes, doubled quotes, CRLF).
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.trim_start_matches('\u{feff}');
    let mut rows = vec![];
    let mut row = vec![];
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            ('"', true) => quoted = false,
            ('"', false) if cell.is_empty() => quoted = true,
            (',', false) => row.push(std::mem::take(&mut cell)),
            ('\r', false) => {}
            ('\n', false) => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            (c, _) => cell.push(c),
        }
    }
    rows
}

#[test]
fn audit_log_csv_download() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = audit_client(&dir);
    let r = call(&app, "GET", "/api/alerts.csv", &[]);
    assert_eq!(r.status, 200);
    assert!(r.headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/csv"));
    assert!(r.headers["content-disposition"]
        .to_str()
        .unwrap()
        .contains("attachment"));
    assert!(r.body.starts_with("\u{feff}".as_bytes())); // BOM for Excel
    let rows = parse_csv(&r.text());
    assert_eq!(rows[0][..4], ["id", "started", "ended", "duration_seconds"]);
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[1][3], ""); // one finished alert with a duration
                                // Nothing in the file can run as a spreadsheet formula.
    assert!(rows[1..].iter().all(|row| row[5..]
        .iter()
        .all(|c| !c.starts_with(['=', '+', '-', '@']))));
    assert!(rows[1][6].starts_with("'=HYPERLINK"));
}

#[test]
fn audit_log_time_filter() {
    let dir = tempfile::tempdir().unwrap();
    let (app, clock) = audit_client(&dir);
    let future = clock.t() + 3600.0;
    assert_eq!(
        parse_csv(
            &call(
                &app,
                "GET",
                &format!("/api/alerts.csv?since={}", future),
                &[]
            )
            .text()
        )
        .len(),
        1
    ); // header only
    assert_eq!(
        parse_csv(
            &call(
                &app,
                "GET",
                &format!("/api/alerts.csv?until={}", future),
                &[]
            )
            .text()
        )
        .len(),
        2
    );
}

#[test]
fn audit_log_needs_login() {
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::at(now());
    let store = Arc::new(AlertStore::open(dir.path().join("a.db").to_str().unwrap()).unwrap());
    let eng = Arc::new(Engine::new(vec![], "frigate", IST, vec![], clock.clock()).unwrap());
    let towers = Arc::new(build_towers(&json!({}), clock.clock()).ok().unwrap());
    let app = router(Web::new(
        eng,
        towers,
        store,
        None,
        "QA",
        &json!({"password": "pw"}),
    ));
    assert_eq!(call(&app, "GET", "/api/alerts.csv", &[]).status, 401);
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/alerts.csv",
            &[("Authorization", &basic("admin", "pw"))]
        )
        .status,
        200
    );
}

#[test]
fn status_lists_every_tower_and_test_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = audit_client(&dir);
    let s = call(&app, "GET", "/api/status", &[]).json();
    let names: Vec<&String> = s["towers"].as_object().unwrap().keys().collect();
    assert_eq!(names, vec!["default", "lane_1"]);
    assert!(s["tower"].get("red").is_some());
    assert_eq!(
        call(&app, "POST", "/api/tower/test?name=lane_1", &[ACTION]).json(),
        json!({"testing": "lane_1"})
    );
    assert_eq!(
        call(&app, "POST", "/api/tower/test?name=nope", &[ACTION]).status,
        404
    );
    assert_eq!(
        call(&app, "POST", "/api/tower/test", &[ACTION]).json(),
        json!({"testing": "all"})
    );
}

#[test]
fn dashboard_has_lanes_panel_and_csv_link() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = audit_client(&dir);
    let page = call(&app, "GET", "/", &[]).text();
    assert!(page.contains("id=\"lanes\"") && page.contains("href=\"/api/alerts.csv\""));
}

// ------------------------------------------------- industry example configs

#[test]
fn there_is_an_example_for_every_poster() {
    let stems: Vec<String> = examples()
        .iter()
        .map(|p| p.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    assert_eq!(stems, POSTERS);
}

#[test]
fn example_configs_build() {
    std::env::remove_var("TOWER_DRIVER");
    for path in examples() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = arivien::config::load(path.to_str().unwrap()).unwrap();
        cfg["database"] = json!(dir.path().join("a.db").to_str().unwrap());
        let b = build(&cfg).unwrap_or_else(|e| panic!("{}: {:?}", path.display(), e));
        let types: std::collections::HashSet<&str> = b
            .engine
            .lock()
            .rules
            .iter()
            .map(|r| r.type_name())
            .collect();
        for t in ["classification", "absence", "restricted_zone", "system"] {
            assert!(types.contains(t), "{} lacks {}", path.display(), t); // all 3 checks + safety nets
        }
        assert!(!b.site.is_empty());
        b.tower.close();
    }
}

#[test]
fn multi_lane_examples_have_lane_towers() {
    for (name, expected) in [
        ("logistics", ["lane_1", "lane_2"]),
        ("automobile", ["cell_1", "cell_2"]),
        ("aerospace", ["bay_1", "bay_2"]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = arivien::config::load(&format!("{}/{}.yml", EXAMPLES, name)).unwrap();
        cfg["database"] = json!(dir.path().join("a.db").to_str().unwrap());
        let b = build(&cfg).ok().unwrap();
        let names = b.tower.names();
        let used: Vec<String> = b
            .engine
            .lock()
            .rules
            .iter()
            .filter(|r| r.type_name() != "system")
            .flat_map(|r| r.towers.clone())
            .collect();
        for t in expected {
            assert!(
                names.contains(&t.to_string()) && used.contains(&t.to_string()),
                "{} {}",
                name,
                t
            );
        }
        b.tower.close();
    }
}

#[test]
fn unsafe_tower_names_are_refused() {
    let long = "a".repeat(41);
    for name in ["x');alert(1);('", "lane 1", "<b>", "", long.as_str()] {
        let mut towers = serde_json::Map::new();
        towers.insert(name.to_string(), json!({}));
        let m = tower_err(json!({"towers": towers}));
        assert!(m.contains("tower name"), "{} -> {}", name, m);
    }
}

#[test]
fn lane_test_button_keeps_tower_name_out_of_script() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = audit_client(&dir);
    let page = call(&app, "GET", "/", &[]).text();
    assert!(page.contains("data-tower="));
    assert!(!page.contains("test?name=${encodeURIComponent(n)}')")); // the name is never put inside onclick code
}

#[test]
fn check_mode_does_not_touch_the_live_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("live.db");
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(
        "CREATE TABLE alerts (id INTEGER PRIMARY KEY, rule_id TEXT, rule_name TEXT, rule_type TEXT, \
         severity TEXT, camera TEXT, message TEXT, started_at REAL, ended_at REAL, acked_at REAL);\
         INSERT INTO alerts VALUES (1,'x','X','absence','warning',NULL,'m',1.0,NULL,NULL);",
    )
    .unwrap();
    drop(con);
    let cfg = dir.path().join("c.yml");
    std::fs::write(
        &cfg,
        format!(
            "mqtt: {{}}\ndatabase: {}\nrules:\n  - {{id: x, type: absence, zone: z}}\n",
            db.display()
        ),
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_arivien-engine"))
        .args(["--config", cfg.to_str().unwrap(), "--check"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Config OK"));
    let ended: Option<f64> = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row("SELECT ended_at FROM alerts WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ended, None); // the running engine's open alert is left alone
}

#[test]
fn startup_errors_are_one_plain_line_with_exit_code_2() {
    let dir = tempfile::tempdir().unwrap();
    for (raw, words) in [
        ("rules: [\n  {id: a\n", vec!["not valid YAML", "line"]),
        ("rules:\n  - {id: a, type: nope}\n", vec!["'a'", "nope"]),
        ("timezone: Mars/Base\nrules: []\n", vec!["Asia/Kolkata"]),
        (
            "tower: {driver: lazer}\nrules: []\n",
            vec!["gpio", "serial"],
        ),
        (
            "rules:\n  - {id: x, type: absence, zone: a}\n  - {id: x, type: absence, zone: b}\n",
            vec!["unique"],
        ),
    ] {
        let cfg = dir.path().join("bad.yml");
        std::fs::write(
            &cfg,
            format!("database: {}\n{}", dir.path().join("a.db").display(), raw),
        )
        .unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_arivien-engine"))
            .args(["--config", cfg.to_str().unwrap(), "--check"])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{}", log);
        assert!(log.contains("Cannot start:"), "{}", log);
        for w in words {
            assert!(log.contains(w), "{:?} not in {}", w, log);
        }
    }
}
