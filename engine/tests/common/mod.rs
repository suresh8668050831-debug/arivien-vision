//! Shared test helpers: a fake clock, an alert recorder, a tiny HTTP server
//! and a way to call the web API without a network.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arivien::engine::{Alert, Clock, Engine, Sink};
use arivien::outputs::{MockDriver, TowerController};
use arivien::rules::{build_offline_rule, build_rule, Rule};
use chrono::TimeZone;
use chrono_tz::Tz;
use serde_json::{json, Value};

pub const IST: Tz = chrono_tz::Asia::Kolkata;

/// Wednesday 2026-12-16 10:00 IST
pub fn t0() -> f64 {
    IST.with_ymd_and_hms(2026, 12, 16, 10, 0, 0)
        .unwrap()
        .timestamp() as f64
}

#[derive(Clone)]
pub struct FakeClock(pub Arc<Mutex<f64>>);

impl FakeClock {
    pub fn new() -> Self {
        Self::at(t0())
    }
    pub fn at(t: f64) -> Self {
        FakeClock(Arc::new(Mutex::new(t)))
    }
    pub fn t(&self) -> f64 {
        *self.0.lock().unwrap()
    }
    pub fn add(&self, s: f64) {
        *self.0.lock().unwrap() += s;
    }
    pub fn clock(&self) -> Clock {
        let c = self.0.clone();
        Arc::new(move || *c.lock().unwrap())
    }
}

#[derive(Default)]
pub struct Recorder {
    pub events: Mutex<Vec<(String, String)>>,
}

impl Recorder {
    pub fn events(&self) -> Vec<(String, String)> {
        self.events.lock().unwrap().clone()
    }
    pub fn last(&self) -> Option<(String, String)> {
        self.events().last().cloned()
    }
}

pub fn ev(kind: &str, id: &str) -> (String, String) {
    (kind.to_string(), id.to_string())
}

impl Sink for Recorder {
    fn name(&self) -> &'static str {
        "Recorder"
    }
    fn alert_raised(&self, _a: &mut Alert, rule: &Rule) {
        self.events.lock().unwrap().push(ev("raised", &rule.id));
    }
    fn alert_cleared(&self, _a: &Alert, rule: &Rule) {
        self.events.lock().unwrap().push(ev("cleared", &rule.id));
    }
}

pub fn rule(cfg: Value) -> Rule {
    build_rule(&cfg).unwrap()
}

pub fn mock_tower(clock: &FakeClock, buzzer_seconds: f64) -> Arc<TowerController> {
    Arc::new(TowerController::new(
        Box::new(MockDriver::new("default")),
        buzzer_seconds,
        clock.clock(),
        "default",
    ))
}

pub struct Setup {
    pub eng: Engine,
    pub rec: Arc<Recorder>,
    pub tower: Arc<TowerController>,
    pub clock: FakeClock,
}

pub fn make(rules_cfg: Vec<Value>, offline: bool) -> Setup {
    let clock = FakeClock::new();
    let mut rules: Vec<Rule> = rules_cfg.into_iter().map(rule).collect();
    if offline {
        rules.push(build_offline_rule(&json!({})).unwrap());
    }
    let rec = Arc::new(Recorder::default());
    let tower = mock_tower(&clock, 5.0);
    let eng = Engine::new(
        rules,
        "frigate",
        IST,
        vec![rec.clone(), tower.clone()],
        clock.clock(),
    )
    .unwrap();
    Setup {
        eng,
        rec,
        tower,
        clock,
    }
}

pub fn engine_with(rules: Vec<Rule>, clock: &FakeClock) -> (Engine, Arc<Recorder>) {
    let rec = Arc::new(Recorder::default());
    (
        Engine::new(rules, "frigate", IST, vec![rec.clone()], clock.clock()).unwrap(),
        rec,
    )
}

/// Advance the fake clock second by second, ticking the engine.
pub fn run(eng: &Engine, clock: &FakeClock, seconds: f64) {
    let end = clock.t() + seconds;
    while clock.t() < end {
        clock.add(1.0);
        eng.tick();
    }
}

pub fn tower_state(red: bool, green: bool, buzzer: bool) -> Value {
    json!({"red": red, "green": green, "buzzer": buzzer})
}

pub fn wait_for(cond: impl Fn() -> bool, timeout: f64) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(timeout);
    while !cond() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    cond()
}

pub fn now() -> f64 {
    arivien::engine::now()
}

pub fn alert(rid: &str, name: &str, rtype: &str, t: f64) -> Alert {
    let r = rule(json!({"id": rid, "name": name, "type": "restricted_zone", "zone": "s"}));
    let mut a = Alert::new(&r, t);
    a.rule_type = rtype.into();
    a.message = "m".into();
    a
}

// ------------------------------------------------------------ HTTP server

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    /// path with query string
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap()
    }
    pub fn param(&self, name: &str) -> Option<String> {
        let q = self.target.split_once('?')?.1;
        url_params(q)
            .into_iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn unhex(b: u8) -> u8 {
    (b as char).to_digit(16).unwrap_or(0) as u8
}

pub fn url_params(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let dec = |s: &str| {
                let b = s.as_bytes();
                let mut out = vec![];
                let mut i = 0;
                while i < b.len() {
                    match b[i] {
                        b'+' => out.push(b' '),
                        b'%' if i + 2 < b.len() => {
                            out.push(unhex(b[i + 1]) * 16 + unhex(b[i + 2]));
                            i += 2;
                        }
                        c => out.push(c),
                    }
                    i += 1;
                }
                String::from_utf8_lossy(&out).into_owned()
            };
            (dec(k), dec(v))
        })
        .collect()
}

/// A local HTTP server that records every request and answers 200
/// (with `{"id": "m1"}` for WhatsApp media uploads).
pub struct HttpRecorder {
    pub url: String,
    pub seen: Arc<Mutex<Vec<Request>>>,
}

impl HttpRecorder {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<Request>>> = Arc::default();
        let s2 = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let seen = s2.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut parts = line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let target = parts.next().unwrap_or("").to_string();
                        let mut headers = vec![];
                        let mut len = 0usize;
                        loop {
                            let mut h = String::new();
                            reader.read_line(&mut h).unwrap();
                            let h = h.trim_end().to_string();
                            if h.is_empty() {
                                break;
                            }
                            if let Some((k, v)) = h.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    len = v.trim().parse().unwrap_or(0);
                                }
                                headers.push((k.trim().to_lowercase(), v.trim().to_string()));
                            }
                        }
                        let mut body = vec![0; len];
                        reader.read_exact(&mut body).unwrap();
                        let resp_body = if target.ends_with("/media") {
                            r#"{"id": "m1"}"#
                        } else {
                            "{}"
                        };
                        seen.lock().unwrap().push(Request {
                            method,
                            target,
                            headers,
                            body,
                        });
                        let mut w = &stream;
                        let _ = write!(
                            w,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            resp_body.len(),
                            resp_body
                        );
                    }
                });
            }
        });
        HttpRecorder { url, seen }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }
}

// ------------------------------------------------------------ web API

pub struct Resp {
    pub status: u16,
    pub headers: axum::http::HeaderMap,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub fn call(app: &axum::Router, method: &str, uri: &str, headers: &[(&str, &str)]) -> Resp {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut req = axum::http::Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = app
            .clone()
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Resp {
            status,
            headers,
            body,
        }
    })
}

pub fn basic(user: &str, pw: &str) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user, pw))
    )
}

pub const ACTION: (&str, &str) = ("X-Arivien-Action", "1");
