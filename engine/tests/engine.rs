//! Port of tests/test_engine.py: debouncer, schedules, the three checks,
//! system rules, acknowledgement and the alert store.

mod common;

use arivien::engine::{Engine, Sink};
use arivien::rules::{build_rule, parse_time, Debouncer, Window};
use arivien::store::AlertStore;
use common::*;
use serde_json::{json, Value};
use std::sync::Arc;

// ---------------------------------------------------------------- debouncer

#[test]
fn debouncer_needs_continuous_condition() {
    let mut d = Debouncer::new(10.0, 3.0);
    assert_eq!(d.update(Some(true), 0.0), None);
    assert_eq!(d.update(Some(true), 9.0), None);
    assert_eq!(d.update(Some(false), 9.5), None); // blip resets the timer
    assert_eq!(d.update(Some(true), 10.0), None);
    assert_eq!(d.update(Some(true), 19.0), None);
    assert_eq!(d.update(Some(true), 20.0), Some(true));
    assert!(d.active);
    assert_eq!(d.update(Some(false), 21.0), None);
    assert_eq!(d.update(Some(false), 24.0), Some(false));
}

#[test]
fn debouncer_none_pauses() {
    let mut d = Debouncer::new(5.0, 5.0);
    d.update(Some(true), 0.0);
    assert_eq!(d.update(None, 4.0), None);
    assert_eq!(d.update(Some(true), 6.0), None); // timer restarted at 6
    assert_eq!(d.update(Some(true), 11.0), Some(true));
}

// ---------------------------------------------------------------- absence

fn absence() -> Value {
    json!({"id": "packing", "type": "absence", "zone": "packing_station", "camera": "bench",
           "trigger_after": 120, "clear_after": 5})
}

#[test]
fn absence_raises_after_threshold_and_clears() {
    let s = make(vec![absence()], false);
    s.eng.handle_message("frigate/packing_station/person", b"1");
    run(&s.eng, &s.clock, 300.0);
    assert!(s.rec.events().is_empty());

    s.eng.handle_message("frigate/packing_station/person", b"0");
    run(&s.eng, &s.clock, 119.0);
    assert!(s.rec.events().is_empty());
    run(&s.eng, &s.clock, 2.0);
    assert_eq!(s.rec.events(), vec![ev("raised", "packing")]);
    assert_eq!(s.tower.state(), tower_state(true, false, true));

    run(&s.eng, &s.clock, 6.0);
    assert_eq!(s.tower.state()["buzzer"], false); // buzzer stops after buzzer_seconds
    assert_eq!(s.tower.state()["red"], true);

    s.eng.handle_message("frigate/packing_station/person", b"1");
    run(&s.eng, &s.clock, 6.0);
    assert_eq!(s.rec.last(), Some(ev("cleared", "packing")));
    assert_eq!(s.tower.state(), tower_state(false, true, false));
}

#[test]
fn absence_short_break_does_not_alarm() {
    let s = make(vec![absence()], false);
    for _ in 0..5 {
        s.eng.handle_message("frigate/packing_station/person", b"0");
        run(&s.eng, &s.clock, 60.0);
        s.eng.handle_message("frigate/packing_station/person", b"1");
        run(&s.eng, &s.clock, 10.0);
    }
    assert!(s.rec.events().is_empty());
}

#[test]
fn absence_unknown_until_first_count() {
    let s = make(vec![absence()], false);
    run(&s.eng, &s.clock, 1000.0);
    assert!(s.rec.events().is_empty());
}

#[test]
fn absence_respects_schedule() {
    let mut cfg = absence();
    cfg["schedule"] =
        json!([{"days": ["mon", "tue", "wed", "thu", "fri"], "start": "09:00", "end": "10:01"}]);
    let s = make(vec![cfg], false);
    s.eng.handle_message("frigate/packing_station/person", b"0");
    run(&s.eng, &s.clock, 50.0); // 10:00:50, still in shift but under threshold
    assert!(s.rec.events().is_empty());
    run(&s.eng, &s.clock, 20.0); // past 10:01 -> off shift, never alarms
    run(&s.eng, &s.clock, 600.0);
    assert!(s.rec.events().is_empty());
}

#[test]
fn overnight_window() {
    let w = Window {
        days: vec!["fri".into()],
        start: parse_time("22:00").unwrap(),
        end: parse_time("06:00").unwrap(),
    };
    let t = |s: &str| parse_time(s).unwrap();
    assert!(w.contains(4, t("23:00"))); // Fri 23:00
    assert!(w.contains(5, t("05:00"))); // Sat 05:00, Friday's shift
    assert!(!w.contains(5, t("23:00"))); // Sat 23:00
    assert!(!w.contains(4, t("05:00"))); // Fri 05:00, Thursday's shift
}

#[test]
fn time_formats_like_python() {
    assert!(parse_time("9:00").is_err());
    assert_eq!(parse_time("09").unwrap(), parse_time("09:00:00").unwrap());
    assert!(parse_time("25:00").is_err());
    assert!(parse_time("06:30:15.5").is_err());
    assert!(parse_time("06:30:15.500").is_ok());
}

// ---------------------------------------------------------------- restricted zone

#[test]
fn restricted_zone_debounces_single_frame_detection() {
    let s = make(
        vec![
            json!({"id": "stock", "type": "restricted_zone", "zone": "stockroom", "severity": "critical"}),
        ],
        false,
    );
    s.eng.handle_message("frigate/stockroom/person", b"0");
    s.eng.handle_message("frigate/stockroom/person", b"1");
    s.clock.add(1.0);
    s.eng.handle_message("frigate/stockroom/person", b"0");
    run(&s.eng, &s.clock, 30.0);
    assert!(s.rec.events().is_empty());

    s.eng.handle_message("frigate/stockroom/person", b"1");
    run(&s.eng, &s.clock, 3.0);
    assert_eq!(s.rec.events(), vec![ev("raised", "stock")]);
    s.eng.handle_message("frigate/stockroom/person", b"0");
    run(&s.eng, &s.clock, 11.0);
    assert_eq!(s.rec.last(), Some(ev("cleared", "stock")));
}

// ---------------------------------------------------------------- classification

pub fn tray() -> Value {
    json!({"id": "tray", "type": "classification", "camera": "bench", "model": "white_tray",
           "bad_states": ["wrong_item"], "good_states": ["correct"], "trigger_after": 3, "clear_after": 3})
}

const TRAY_TOPIC: &str = "frigate/bench/classification/white_tray";

#[test]
fn classification_wrong_item_alerts() {
    let s = make(vec![tray()], false);
    s.eng.handle_message(TRAY_TOPIC, b"correct");
    run(&s.eng, &s.clock, 10.0);
    s.eng.handle_message(TRAY_TOPIC, b"wrong_item");
    run(&s.eng, &s.clock, 4.0);
    assert_eq!(s.rec.events(), vec![ev("raised", "tray")]);
    s.eng.handle_message(TRAY_TOPIC, b"correct");
    run(&s.eng, &s.clock, 4.0);
    assert_eq!(
        s.rec.events(),
        vec![ev("raised", "tray"), ev("cleared", "tray")]
    );
}

#[test]
fn classification_occlusion_neither_raises_nor_clears() {
    let s = make(vec![tray()], false);
    s.eng.handle_message(TRAY_TOPIC, b"correct");
    // A hand over the tray: the model says "occluded" for a long time.
    s.eng.handle_message(TRAY_TOPIC, b"occluded");
    run(&s.eng, &s.clock, 60.0);
    assert!(s.rec.events().is_empty());
    // Wrong item, then occluded before it's confirmed: no alert yet...
    s.eng.handle_message(TRAY_TOPIC, b"wrong_item");
    run(&s.eng, &s.clock, 2.0);
    s.eng.handle_message(TRAY_TOPIC, b"occluded");
    run(&s.eng, &s.clock, 60.0);
    assert!(s.rec.events().is_empty());
    // ...and an active alert survives occlusion.
    s.eng.handle_message(TRAY_TOPIC, b"wrong_item");
    run(&s.eng, &s.clock, 4.0);
    s.eng.handle_message(TRAY_TOPIC, b"occluded");
    run(&s.eng, &s.clock, 60.0);
    assert_eq!(s.rec.events(), vec![ev("raised", "tray")]);
}

// ---------------------------------------------------------------- system, ack, store

#[test]
fn frigate_offline_rule() {
    let s = make(vec![], true);
    s.eng.handle_message("frigate/available", b"online");
    run(&s.eng, &s.clock, 100.0);
    s.eng.handle_message("frigate/available", b"offline");
    run(&s.eng, &s.clock, 31.0);
    assert_eq!(s.rec.events(), vec![ev("raised", "frigate_offline")]);
}

#[test]
fn ack_silences_continuous_buzzer() {
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::new();
    let rules = vec![rule(
        json!({"id": "stock", "type": "restricted_zone", "zone": "stockroom"}),
    )];
    let store = Arc::new(AlertStore::open(dir.path().join("a.db").to_str().unwrap()).unwrap());
    let tower = mock_tower(&clock, 0.0);
    let eng = Engine::new(
        rules,
        "frigate",
        IST,
        vec![store.clone(), tower.clone() as Arc<dyn Sink>],
        clock.clock(),
    )
    .unwrap();
    eng.handle_message("frigate/stockroom/person", b"2");
    run(&eng, &clock, 3.0);
    run(&eng, &clock, 600.0);
    assert_eq!(tower.state()["buzzer"], true); // 0 = until acknowledged
    let alert_id = eng.status()["active"][0]["id"].as_i64();
    assert!(alert_id.is_some());
    assert_eq!(eng.acknowledge(alert_id), 1);
    assert_eq!(tower.state(), tower_state(true, false, false));
    let rows = store.recent(100, None);
    assert!(!rows[0]["acked_at"].is_null() && rows[0]["ended_at"].is_null());
}

#[test]
fn store_closes_dangling_alerts_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    let path = path.to_str().unwrap();
    let clock = FakeClock::new();
    let rules = vec![rule(
        json!({"id": "stock", "type": "restricted_zone", "zone": "stockroom"}),
    )];
    let eng = Engine::new(
        rules,
        "frigate",
        IST,
        vec![Arc::new(AlertStore::open(path).unwrap())],
        clock.clock(),
    )
    .unwrap();
    eng.handle_message("frigate/stockroom/person", b"1");
    run(&eng, &clock, 3.0);
    assert!(!AlertStore::open(path).unwrap().recent(100, None)[0]["ended_at"].is_null());
}

#[test]
fn status_shape() {
    let s = make(vec![absence(), tray()], true);
    s.eng.handle_message("frigate/packing_station/person", b"0");
    run(&s.eng, &s.clock, 30.0);
    let st = s.eng.status();
    let find = |id: &str| {
        st["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(find("packing")["pending_seconds"], 30.0);
    assert!(find("tray")["value"].is_null());
    let mut subs = s.eng.subscriptions();
    subs.sort();
    assert_eq!(
        subs,
        vec![
            "frigate/available",
            "frigate/bench/classification/white_tray",
            "frigate/camera_activity", // Frigate's live snapshot, used after a restart
            "frigate/packing_station/person",
        ]
    );
}

#[test]
fn invalid_rules_rejected() {
    for bad in [
        json!({"id": "x", "type": "nope"}),
        json!({"id": "x", "type": "absence"}),
        json!({"id": "x", "type": "classification", "camera": "c", "model": "m"}),
        json!({"type": "absence", "zone": "z"}),
    ] {
        assert!(build_rule(&bad).is_err(), "{} should be refused", bad);
    }
}

#[test]
fn example_config_loads() {
    let cfg = arivien::config::load(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../config/arivien.yml"
    ))
    .unwrap();
    let rules: Vec<_> = cfg["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| build_rule(r).unwrap())
        .collect();
    assert!(rules.len() >= 3);
}
