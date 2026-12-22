//! Port of tests/test_outbox.py: notifications are kept until delivered;
//! internet outages and reboots lose nothing.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use arivien::engine::{Alert, Engine, Sink};
use arivien::notify::{Channel, Notifier, SendError};
use arivien::outputs::build_towers;
use arivien::rules::Rule;
use arivien::store::AlertStore;
use arivien::web::{router, Web};
use common::*;
use serde_json::{json, Value};

#[derive(Default)]
struct PhoneState {
    online: bool,
    calls: usize,
    got: Vec<(String, String, String, Option<Vec<u8>>)>,
}

/// A channel that is 'offline' until switched on, recording what arrives.
#[derive(Clone)]
struct Phone(Arc<Mutex<PhoneState>>);

impl Phone {
    fn new(online: bool) -> Self {
        Phone(Arc::new(Mutex::new(PhoneState {
            online,
            ..Default::default()
        })))
    }
    fn calls(&self) -> usize {
        self.0.lock().unwrap().calls
    }
    fn got(&self) -> Vec<(String, String, String, Option<Vec<u8>>)> {
        self.0.lock().unwrap().got.clone()
    }
    fn set_online(&self, on: bool) {
        self.0.lock().unwrap().online = on;
    }
    fn boxed(&self) -> Box<dyn Channel> {
        Box::new(self.clone())
    }
}

impl Channel for Phone {
    fn send(
        &mut self,
        event: &str,
        alert: &Alert,
        text: &str,
        snapshot: Option<&[u8]>,
        _to: Option<&Value>,
    ) -> Result<(), SendError> {
        let mut s = self.0.lock().unwrap();
        s.calls += 1;
        if !s.online {
            return Err(SendError::Other("no internet".into()));
        }
        s.got.push((
            event.into(),
            alert.rule_id.clone(),
            text.into(),
            snapshot.map(|b| b.to_vec()),
        ));
        Ok(())
    }
}

fn the_rule() -> Rule {
    rule(json!({"id": "stock", "type": "restricted_zone", "zone": "s"}))
}

fn rule_id(id: &str) -> Rule {
    rule(json!({"id": id, "type": "restricted_zone", "zone": "s"}))
}

fn stock_alert(rid: &str) -> Alert {
    let mut a = alert(rid, "Stockroom", "restricted_zone", now());
    a.message = "Person in stockroom".into();
    a
}

fn db(dir: &tempfile::TempDir) -> String {
    dir.path().join("a.db").to_str().unwrap().to_string()
}

fn notifier(dir: &tempfile::TempDir, phone: &Phone) -> Notifier {
    Notifier::with_channels(
        &json!({"retry_delays": [0.02], "cooldown_seconds": 0}),
        None,
        IST,
        "Shop",
        Some(&db(dir)),
        Some(vec![("phone".into(), phone.boxed())]),
    )
    .unwrap()
}

#[test]
fn long_outage_message_still_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Phone::new(false);
    let n = notifier(&dir, &phone);
    n.alert_raised(&mut stock_alert("stock"), &the_rule());
    assert!(wait_for(|| phone.calls() > 10, 4.0)); // the old code gave up after 5
    assert_eq!(n.waiting(), Some(1));
    phone.set_online(true);
    assert!(wait_for(|| !phone.got().is_empty(), 4.0));
    assert!(wait_for(|| n.waiting() == Some(0), 2.0));
}

#[test]
fn message_survives_a_reboot() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Phone::new(false);
    let n = Notifier::with_channels(
        &json!({"retry_delays": [0.02]}),
        None,
        IST,
        "Shop",
        Some(&db(&dir)),
        Some(vec![("webhook".into(), phone.boxed())]),
    )
    .unwrap();
    n.alert_raised(&mut stock_alert("stock"), &the_rule());
    assert!(wait_for(|| phone.calls() >= 1, 4.0));
    // Power cut. The box restarts with the same config and the internet back.
    let phone2 = Phone::new(true);
    let _n2 = Notifier::with_channels(
        &json!({"retry_delays": [0.02], "webhook": {"url": "http://hook"}}),
        None,
        IST,
        "Shop",
        Some(&db(&dir)),
        Some(vec![("webhook".into(), phone2.boxed())]),
    )
    .unwrap();
    assert!(wait_for(|| !phone2.got().is_empty(), 4.0));
    assert_eq!(phone2.got()[0].1, "stock");
}

#[test]
fn late_message_says_it_is_late() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Phone::new(true);
    let n = notifier(&dir, &phone);
    n.outbox()
        .add(
            "phone",
            "raised",
            &stock_alert("stock"),
            "🚨 Shop: Stockroom",
            None,
            None,
            now() - 600.0,
        )
        .unwrap();
    n.wake_channel("phone");
    assert!(wait_for(|| !phone.got().is_empty(), 4.0));
    assert!(phone.got()[0].2.starts_with("⏱ Sent 10 min late"));
}

#[test]
fn messages_keep_their_order_after_an_outage() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Phone::new(false);
    let n = notifier(&dir, &phone);
    for i in 0..3 {
        let id = format!("r{}", i);
        n.alert_raised(&mut stock_alert(&id), &rule_id(&id));
    }
    assert!(wait_for(|| n.waiting() == Some(3), 4.0));
    phone.set_online(true);
    assert!(wait_for(|| phone.got().len() == 3, 4.0));
    assert_eq!(
        phone.got().iter().map(|g| g.1.clone()).collect::<Vec<_>>(),
        vec!["r0", "r1", "r2"]
    );
}

#[test]
fn refused_message_is_not_retried_and_does_not_block() {
    struct Picky(Arc<Mutex<(usize, Vec<String>)>>);
    impl Channel for Picky {
        fn send(
            &mut self,
            _e: &str,
            alert: &Alert,
            _t: &str,
            _s: Option<&[u8]>,
            _to: Option<&Value>,
        ) -> Result<(), SendError> {
            let mut s = self.0.lock().unwrap();
            s.0 += 1;
            if alert.rule_id == "bad" {
                return Err(SendError::Status {
                    code: 401,
                    reason: "Unauthorized".into(),
                    url: "http://x".into(),
                });
            }
            s.1.push(alert.rule_id.clone());
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(Mutex::new((0, vec![])));
    let n = Notifier::with_channels(
        &json!({"retry_delays": [0.02], "cooldown_seconds": 0}),
        None,
        IST,
        "Shop",
        Some(&db(&dir)),
        Some(vec![(
            "phone".into(),
            Box::new(Picky(state.clone())) as Box<dyn Channel>,
        )]),
    )
    .unwrap();
    n.alert_raised(&mut stock_alert("bad"), &rule_id("bad"));
    n.alert_raised(&mut stock_alert("good"), &rule_id("good"));
    assert!(wait_for(
        || state.lock().unwrap().1 == vec!["good".to_string()],
        4.0
    ));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(state.lock().unwrap().0, 2);
    assert_eq!(n.waiting(), Some(0));
}

#[test]
fn server_error_is_retried() {
    struct Busy(Arc<Mutex<(usize, Vec<String>)>>);
    impl Channel for Busy {
        fn send(
            &mut self,
            _e: &str,
            alert: &Alert,
            _t: &str,
            _s: Option<&[u8]>,
            _to: Option<&Value>,
        ) -> Result<(), SendError> {
            let mut s = self.0.lock().unwrap();
            s.0 += 1;
            if s.0 < 3 {
                return Err(SendError::Status {
                    code: 503,
                    reason: "Service Unavailable".into(),
                    url: "http://x".into(),
                });
            }
            s.1.push(alert.rule_id.clone());
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(Mutex::new((0, vec![])));
    let n = Notifier::with_channels(
        &json!({"retry_delays": [0.02], "cooldown_seconds": 0}),
        None,
        IST,
        "Shop",
        Some(&db(&dir)),
        Some(vec![(
            "phone".into(),
            Box::new(Busy(state.clone())) as Box<dyn Channel>,
        )]),
    )
    .unwrap();
    n.alert_raised(&mut stock_alert("stock"), &the_rule());
    assert!(wait_for(
        || state.lock().unwrap().1 == vec!["stock".to_string()],
        4.0
    ));
    assert_eq!(state.lock().unwrap().0, 3);
}

#[test]
fn snapshot_kept_for_later() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Phone::new(false);
    let n = notifier(&dir, &phone);
    n.outbox()
        .add(
            "phone",
            "raised",
            &stock_alert("stock"),
            "t",
            None,
            Some(b"\xff\xd8jpeg"),
            now(),
        )
        .unwrap();
    n.wake_channel("phone");
    assert!(wait_for(|| phone.calls() >= 1, 4.0));
    phone.set_online(true);
    assert!(wait_for(|| !phone.got().is_empty(), 4.0));
    assert_eq!(phone.got()[0].3.as_deref(), Some(&b"\xff\xd8jpeg"[..]));
}

#[test]
fn channel_removed_from_config_drops_its_waiting_messages() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Phone::new(false);
    let n = notifier(&dir, &phone);
    n.alert_raised(&mut stock_alert("stock"), &the_rule());
    assert!(wait_for(|| n.waiting() == Some(1), 4.0));
    // no channels configured any more
    let n2 = Notifier::new(&json!({}), None, IST, "Shop", Some(&db(&dir))).unwrap();
    assert_eq!(n2.waiting(), Some(0));
}

#[test]
fn dashboard_shows_waiting_messages_and_missing_password() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Phone::new(false);
    let n = Arc::new(notifier(&dir, &phone));
    let clock = FakeClock::at(now());
    let eng = Arc::new(
        Engine::new(
            vec![the_rule()],
            "frigate",
            IST,
            vec![n.clone() as Arc<dyn Sink>],
            clock.clock(),
        )
        .unwrap(),
    );
    n.alert_raised(&mut stock_alert("stock"), &the_rule());
    assert!(wait_for(|| n.waiting() == Some(1), 4.0));
    let store = |f: &str| Arc::new(AlertStore::open(dir.path().join(f).to_str().unwrap()).unwrap());
    let towers = || Arc::new(build_towers(&json!({}), clock.clock()).ok().unwrap());
    let open_app = router(Web::new(
        eng.clone(),
        towers(),
        store("b.db"),
        None,
        "QA",
        &json!({}),
    ));
    let s = call(&open_app, "GET", "/api/status", &[]).json();
    assert_eq!(s["notify_waiting"], 1);
    assert_eq!(s["login"], false);
    let page = call(&open_app, "GET", "/", &[]).text();
    assert!(page.contains("id=\"nologin\"") && page.contains("id=\"waiting\""));
    let locked = router(Web::new(
        eng,
        towers(),
        store("c.db"),
        None,
        "QA",
        &json!({"password": "pw"}),
    ));
    assert_eq!(
        call(
            &locked,
            "GET",
            "/api/status",
            &[("Authorization", &basic("admin", "pw"))]
        )
        .json()["login"],
        true
    );
}
