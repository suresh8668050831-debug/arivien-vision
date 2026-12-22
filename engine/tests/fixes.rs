//! Port of tests/test_fixes.py: regressions found by the code reviews.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use arivien::engine::{Alert, Engine, Sink};
use arivien::notify::{http_client, Channel, Notifier, NtfyChannel, SendError};
use arivien::outputs::{MockDriver, TowerController, TowerGroup};
use arivien::rules::{build_link_rule, build_offline_rule};
use arivien::store::AlertStore;
use arivien::web::{router, Web};
use common::*;
use serde_json::{json, Value};

fn stock() -> Value {
    json!({"id": "stock", "type": "restricted_zone", "zone": "stockroom", "trigger_after": 1})
}

#[test]
fn garbage_count_is_ignored_and_engine_keeps_working() {
    let bads: [&[u8]; 9] = [
        b"inf",
        b"-inf",
        b"nan",
        b"1e400",
        b"-1",
        b"99999999",
        b"\xff\xfe",
        b"",
        b"abc",
    ];
    for bad in bads {
        let clock = FakeClock::new();
        let (eng, rec) = engine_with(vec![rule(stock())], &clock);
        eng.handle_message("frigate/stockroom/person", bad); // must not panic
        assert!(eng.lock().rules[0].last_value.is_none(), "{:?}", bad);
        eng.handle_message("frigate/stockroom/person", b"1");
        run(&eng, &clock, 2.0);
        assert_eq!(rec.events(), vec![ev("raised", "stock")]);
    }
}

#[test]
fn oversized_payload_ignored() {
    let clock = FakeClock::new();
    let tray = rule(
        json!({"id": "t", "type": "classification", "camera": "c", "model": "m", "bad_states": ["bad"]}),
    );
    let (eng, _) = engine_with(vec![tray], &clock);
    eng.handle_message("frigate/c/classification/m", "x".repeat(100_000).as_bytes());
    assert!(eng.lock().rules[0].last_value.is_none());
}

#[test]
fn broker_link_lost_raises_alert_and_recovers() {
    let clock = FakeClock::new();
    let (eng, rec) = engine_with(
        vec![build_link_rule(&json!({"trigger_after": 30})).unwrap()],
        &clock,
    );
    eng.set_link(true);
    run(&eng, &clock, 100.0);
    eng.set_link(false);
    run(&eng, &clock, 29.0);
    assert!(rec.events().is_empty());
    run(&eng, &clock, 2.0);
    assert_eq!(rec.events(), vec![ev("raised", "broker_link")]);
    eng.set_link(true);
    run(&eng, &clock, 6.0);
    assert_eq!(rec.last(), Some(ev("cleared", "broker_link")));
}

#[test]
fn broker_never_reachable_raises_alert() {
    let clock = FakeClock::new();
    let (eng, rec) = engine_with(
        vec![build_link_rule(&json!({"trigger_after": 30})).unwrap()],
        &clock,
    );
    eng.set_link(false); // what the MQTT thread does before the first connect
    run(&eng, &clock, 31.0);
    assert_eq!(rec.events(), vec![ev("raised", "broker_link")]);
}

#[test]
fn frigate_never_started_raises_after_grace() {
    let clock = FakeClock::new();
    let r = build_offline_rule(&json!({"trigger_after": 5, "startup_grace": 60})).unwrap();
    let (eng, rec) = engine_with(vec![r], &clock);
    run(&eng, &clock, 300.0); // broker not connected yet: no blame on Frigate
    assert!(rec.events().is_empty());
    eng.set_link(true);
    run(&eng, &clock, 64.0);
    assert!(rec.events().is_empty());
    run(&eng, &clock, 2.0);
    assert_eq!(rec.events(), vec![ev("raised", "frigate_offline")]);
    assert!(eng.lock().rules[0]
        .describe()
        .contains("not reported since startup"));
    eng.handle_message("frigate/available", b"online");
    run(&eng, &clock, 6.0);
    assert_eq!(rec.last(), Some(ev("cleared", "frigate_offline")));
}

#[test]
fn frigate_online_within_grace_no_alert() {
    let clock = FakeClock::new();
    let r = build_offline_rule(&json!({"trigger_after": 5, "startup_grace": 60})).unwrap();
    let (eng, rec) = engine_with(vec![r], &clock);
    eng.set_link(true);
    run(&eng, &clock, 10.0);
    eng.handle_message("frigate/available", b"online");
    run(&eng, &clock, 600.0);
    assert!(rec.events().is_empty());
}

fn client(dir: &tempfile::TempDir, password: &str) -> (axum::Router, Arc<Engine>) {
    let clock = FakeClock::at(now());
    let store = Arc::new(AlertStore::open(dir.path().join("a.db").to_str().unwrap()).unwrap());
    let tower = Arc::new(
        TowerGroup::new(vec![TowerController::new(
            Box::new(MockDriver::new("default")),
            0.0,
            clock.clock(),
            "default",
        )])
        .unwrap(),
    );
    let eng = Arc::new(
        Engine::new(
            vec![rule(stock())],
            "frigate",
            IST,
            vec![store.clone(), tower.clone() as Arc<dyn Sink>],
            clock.clock(),
        )
        .unwrap(),
    );
    eng.handle_message("frigate/stockroom/person", b"1");
    clock.add(2.0);
    eng.tick();
    let web = Web::new(
        eng.clone(),
        tower,
        store,
        None,
        "QA",
        &json!({"password": password}),
    );
    (router(web), eng)
}

#[test]
fn actions_need_the_action_header() {
    let dir = tempfile::tempdir().unwrap();
    let (app, eng) = client(&dir, "");
    assert_eq!(call(&app, "POST", "/api/ack", &[]).status, 403); // what a cross-site form/fetch can send
    assert_eq!(call(&app, "POST", "/api/tower/test", &[]).status, 403);
    assert!(eng.status()["active"][0]["acked_at"].is_null());
    assert_eq!(
        call(&app, "POST", "/api/ack", &[ACTION]).json(),
        json!({"acknowledged": 1})
    );
}

#[test]
fn alert_limit_validated() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = client(&dir, "");
    for bad in ["-5", "0", "5000", "abc"] {
        assert_eq!(
            call(&app, "GET", &format!("/api/alerts?limit={}", bad), &[]).status,
            422,
            "{}",
            bad
        );
    }
    assert_eq!(call(&app, "GET", "/api/alerts?limit=10", &[]).status, 200);
    assert_eq!(
        call(&app, "POST", "/api/alerts/abc/ack", &[ACTION]).status,
        422
    );
    assert_eq!(
        call(&app, "POST", "/api/alerts/99999/ack", &[ACTION]).status,
        404
    );
    assert_eq!(call(&app, "GET", "/api/ack", &[]).status, 405);
}

#[test]
fn optional_password() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = client(&dir, "pw1");
    assert_eq!(call(&app, "GET", "/", &[]).status, 401);
    let r = call(&app, "GET", "/api/status", &[]);
    assert_eq!(r.status, 401);
    assert_eq!(r.headers["www-authenticate"], "Basic realm=\"Arivien\"");
    assert_eq!(call(&app, "GET", "/healthz", &[]).status, 200); // Docker health check stays open
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/status",
            &[("Authorization", &basic("admin", "wrong"))]
        )
        .status,
        401
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/status",
            &[("Authorization", &basic("admin", "pw1"))]
        )
        .status,
        200
    );
    // login is checked before the action header
    assert_eq!(call(&app, "POST", "/api/ack", &[]).status, 401);
}

/// A channel that fails `fail_times` times, counting calls.
pub struct Flaky {
    pub fail_times: usize,
    pub calls: Arc<Mutex<usize>>,
}

impl Channel for Flaky {
    fn send(
        &mut self,
        _e: &str,
        _a: &Alert,
        _t: &str,
        _s: Option<&[u8]>,
        _to: Option<&Value>,
    ) -> Result<(), SendError> {
        let mut c = self.calls.lock().unwrap();
        *c += 1;
        if *c <= self.fail_times {
            return Err(SendError::Other("server down".into()));
        }
        Ok(())
    }
}

fn flaky(fail_times: usize) -> (Box<dyn Channel>, Arc<Mutex<usize>>) {
    let calls = Arc::new(Mutex::new(0));
    (
        Box::new(Flaky {
            fail_times,
            calls: calls.clone(),
        }),
        calls,
    )
}

fn notifier(cfg: Value, channels: Vec<(String, Box<dyn Channel>)>) -> Notifier {
    Notifier::with_channels(&cfg, None, IST, "Arivien", None, Some(channels)).unwrap()
}

#[test]
fn notification_retried_until_delivered() {
    let (ch, calls) = flaky(2);
    let n = notifier(
        json!({"retry_delays": [0.01, 0.01, 0.01]}),
        vec![("flaky".into(), ch)],
    );
    let r = rule(stock());
    n.alert_raised(&mut alert("stock", "S", "restricted_zone", now()), &r);
    wait_for(|| *calls.lock().unwrap() >= 3, 3.0);
    assert_eq!(*calls.lock().unwrap(), 3); // failed, failed, delivered
}

#[test]
fn notification_gives_up_only_when_too_old() {
    let (ch, calls) = flaky(usize::MAX);
    let n = notifier(
        json!({"retry_delays": [0.01, 0.01], "give_up_after_seconds": 0.3}),
        vec![("flaky".into(), ch)],
    );
    n.alert_raised(
        &mut alert("stock", "S", "restricted_zone", now()),
        &rule(stock()),
    );
    std::thread::sleep(Duration::from_millis(600));
    let stopped_at = *calls.lock().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(stopped_at > 3); // kept trying past the old 5-attempt limit...
    assert_eq!(*calls.lock().unwrap(), stopped_at); // ...and stopped once the message was too old
    assert_eq!(n.waiting(), Some(0));
}

struct Hanging {
    calls: Arc<Mutex<usize>>,
}

impl Channel for Hanging {
    fn send(
        &mut self,
        _e: &str,
        _a: &Alert,
        _t: &str,
        _s: Option<&[u8]>,
        _to: Option<&Value>,
    ) -> Result<(), SendError> {
        *self.calls.lock().unwrap() += 1;
        std::thread::sleep(Duration::from_secs(5));
        Err(SendError::Other("no answer".into()))
    }
}

#[test]
fn hung_channel_does_not_delay_other_channels() {
    let hung_calls = Arc::new(Mutex::new(0));
    let (fast, fast_calls) = flaky(0);
    let n = notifier(
        json!({"retry_delays": [0.01]}),
        vec![
            (
                "hung".into(),
                Box::new(Hanging { calls: hung_calls }) as Box<dyn Channel>,
            ),
            ("fast".into(), fast),
        ],
    );
    for i in 0..3 {
        let id = format!("r{}", i);
        let mut cfg = stock();
        cfg["id"] = json!(id);
        n.alert_raised(&mut alert(&id, "S", "restricted_zone", now()), &rule(cfg));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(*fast_calls.lock().unwrap(), 3); // all three delivered while the other service hangs
}

#[test]
fn ntfy_handles_emoji_and_indian_scripts() {
    let srv = HttpRecorder::start();
    let mut ch = NtfyChannel::new(&json!({"topic": "t", "server": srv.url}), http_client(5.0));
    let mut a = alert("stock", "स्टॉक रूम", "restricted_zone", 0.0);
    a.severity = "critical".into();
    ch.send(
        "raised",
        &a,
        "🚨 వర్క్‌షాప్: स्टॉक रूम",
        Some(b"\xff\xd8jpeg"),
        None,
    )
    .unwrap();
    ch.send("cleared", &a, "✅ resolved", None, None).unwrap();
    let seen = srv.requests();
    assert_eq!(seen[0].method, "PUT");
    assert_eq!(seen[0].param("title").unwrap(), "Arivien: स्टॉक रूम");
    assert!(seen[0].param("message").unwrap().starts_with("🚨"));
    assert_eq!(seen[0].param("priority").unwrap(), "5");
    assert_eq!(seen[1].method, "POST");
    assert_eq!(seen[1].param("priority").unwrap(), "2");
}

#[test]
fn dashboard_escapes_config_values() {
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::at(now());
    let store = Arc::new(AlertStore::open(dir.path().join("a.db").to_str().unwrap()).unwrap());
    let tower = Arc::new(
        TowerGroup::new(vec![TowerController::new(
            Box::new(MockDriver::new("default")),
            5.0,
            clock.clock(),
            "default",
        )])
        .unwrap(),
    );
    let eng = Arc::new(
        Engine::new(
            vec![rule(stock())],
            "frigate",
            IST,
            vec![store.clone()],
            clock.clock(),
        )
        .unwrap(),
    );
    let web = Web::new(
        eng,
        tower,
        store,
        Some("javascript:alert(1)"),
        "<b>Shop</b>",
        &json!({}),
    );
    let page = call(&router(web), "GET", "/", &[]).text();
    assert!(!page.contains("<b>Shop</b>") && page.contains("&lt;b&gt;Shop&lt;/b&gt;"));
    assert!(!page.contains("javascript:"));
}
