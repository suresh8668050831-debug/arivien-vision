//! Port of tests/test_live_state.py: after a restart the engine learns the
//! current zone counts from Frigate's live state.

mod common;

use common::*;
use serde_json::{json, Value};

fn desk() -> Value {
    json!({"id": "desk", "type": "absence", "camera": "bench", "zone": "packing_station",
           "trigger_after": 10, "clear_after": 2})
}

fn crew() -> Value {
    json!({"id": "crew", "type": "absence", "camera": "clean", "zone": "cleanroom", "min_count": 2,
           "trigger_after": 5})
}

fn activity(cams: &[(&str, Vec<Value>)]) -> Vec<u8> {
    let mut m = serde_json::Map::new();
    for (cam, objs) in cams {
        m.insert(
            cam.to_string(),
            json!({"motion": false, "objects": objs, "config": {}}),
        );
    }
    Value::Object(m).to_string().into_bytes()
}

fn person(zones: &[&str], label: &str) -> Value {
    json!({"id": "1", "label": label, "stationary": true, "current_zones": zones})
}

const ACT: &str = "frigate/camera_activity";

#[test]
fn empty_desk_after_restart_alarms_from_live_state() {
    let s = make(vec![desk()], false);
    assert!(s.eng.subscriptions().contains(&ACT.to_string()));
    s.eng.handle_message(
        ACT,
        &activity(&[("bench", vec![person(&["elsewhere"], "person")])]),
    );
    assert_eq!(s.eng.lock().rules[0].last_value, Some(json!(0)));
    run(&s.eng, &s.clock, 11.0);
    assert_eq!(s.rec.events(), vec![ev("raised", "desk")]);
}

#[test]
fn occupied_desk_after_restart_stays_quiet() {
    let s = make(vec![desk()], false);
    s.eng.handle_message(
        ACT,
        &activity(&[("bench", vec![person(&["packing_station"], "person")])]),
    );
    run(&s.eng, &s.clock, 60.0);
    assert!(s.rec.events().is_empty());
    assert_eq!(s.eng.lock().rules[0].last_value, Some(json!(1)));
}

#[test]
fn counts_like_frigate_does() {
    let s = make(vec![crew()], false);
    s.eng.handle_message(
        ACT,
        &activity(&[(
            "clean",
            vec![
                person(&["cleanroom"], "person"),
                person(&["cleanroom"], "person-verified"), // a recognised face is still a person
                person(&["cleanroom"], "dog"),
                person(&["corridor"], "person"),
            ],
        )]),
    );
    assert_eq!(s.eng.lock().rules[0].last_value, Some(json!(2)));
}

#[test]
fn camera_not_processed_yet_stays_unknown() {
    let s = make(vec![desk()], false);
    s.eng
        .handle_message(ACT, json!({"bench": {"config": {}}}).to_string().as_bytes());
    s.eng.handle_message(ACT, &activity(&[("other", vec![])]));
    assert!(s.eng.lock().rules[0].last_value.is_none());
    run(&s.eng, &s.clock, 60.0);
    assert!(s.rec.events().is_empty());
}

#[test]
fn garbage_live_state_is_ignored() {
    let s = make(vec![desk()], false);
    let huge = "x".repeat(2_000_000);
    for bad in [
        "not json",
        "[1,2]",
        r#"{"bench": {"objects": "x"}}"#,
        r#"{"bench": {"objects": [1, null]}}"#,
        huge.as_str(),
    ] {
        s.eng.handle_message(ACT, bad.as_bytes()); // must not panic
    }
    let v = s.eng.lock().rules[0].last_value.clone();
    assert!(v.is_none() || v == Some(json!(0)));
}

#[test]
fn live_state_corrects_a_stale_count() {
    let s = make(vec![desk()], false);
    s.eng.handle_message("frigate/packing_station/person", b"1"); // last thing heard before the link dropped
    s.eng.handle_message(ACT, &activity(&[("bench", vec![])])); // but the desk is empty now
    run(&s.eng, &s.clock, 11.0);
    assert_eq!(s.rec.events(), vec![ev("raised", "desk")]);
}

#[test]
fn no_zone_rules_no_live_state_subscription() {
    let s = make(
        vec![
            json!({"id": "t", "type": "classification", "camera": "c", "model": "m", "bad_states": ["bad"]}),
        ],
        false,
    );
    assert!(!s.eng.subscriptions().contains(&ACT.to_string()));
}
