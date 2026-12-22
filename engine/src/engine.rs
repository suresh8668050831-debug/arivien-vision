//! The alert engine: routes Frigate MQTT messages to rules and acts on changes.
//!
//! Thread-safe: the MQTT thread calls `handle_message`, a ticker thread calls
//! `tick` once a second, and the web server calls `acknowledge` / `status`.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono_tz::Tz;
use log::{info, warn};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::rules::{Kind, Rule};

/// Frigate's payloads are counts, class names or "online"/"offline". Anything
/// longer is garbage; keeping it would bloat every dashboard refresh.
pub const MAX_PAYLOAD_CHARS: usize = 256;
/// Frigate's live snapshot of every tracked object lists every camera, so it
/// is allowed to be much bigger.
pub const MAX_ACTIVITY_CHARS: usize = 1_000_000;

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Alert {
    pub rule_id: String,
    pub rule_name: String,
    pub rule_type: String,
    pub severity: String,
    pub camera: Option<String>,
    pub message: String,
    pub started_at: f64,
    #[serde(default)]
    pub ended_at: Option<f64>,
    #[serde(default)]
    pub acked_at: Option<f64>,
    #[serde(default)]
    pub id: Option<i64>,
    /// Identity of this alert inside the running engine (not stored).
    #[serde(skip)]
    pub seq: u64,
}

impl Alert {
    pub fn new(rule: &Rule, started_at: f64) -> Self {
        Alert {
            rule_id: rule.id.clone(),
            rule_name: rule.name.clone(),
            rule_type: rule.type_name().into(),
            severity: rule.severity.clone(),
            camera: rule.camera.clone(),
            message: rule.describe(),
            started_at,
            ended_at: None,
            acked_at: None,
            id: None,
            seq: NEXT_SEQ.fetch_add(1, Ordering::Relaxed),
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap()
    }
}

/// Something that reacts to alerts: the alert log, the towers, notifications.
pub trait Sink: Send + Sync {
    fn name(&self) -> &'static str;
    fn alert_raised(&self, _alert: &mut Alert, _rule: &Rule) {}
    fn alert_cleared(&self, _alert: &Alert, _rule: &Rule) {}
    fn alert_acked(&self, _alert: &Alert) {}
    fn tick(&self) {}
    /// Messages not delivered yet, for sinks that keep an outbox.
    fn waiting(&self) -> Option<i64> {
        None
    }
}

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

pub fn wall_clock() -> Clock {
    Arc::new(now)
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct State {
    pub rules: Vec<Rule>,
    /// Active alerts in the order they were raised.
    pub active: Vec<Alert>,
    /// Recent alerts, newest last.
    pub history: Vec<Alert>,
    pub last_message_at: Option<f64>,
}

pub struct Engine {
    state: Mutex<State>,
    pub prefix: String,
    pub tz: Tz,
    pub sinks: Vec<Arc<dyn Sink>>,
    clock: Clock,
    routes: Vec<(String, usize)>,
    pub started_at: f64,
    pub history_size: usize,
}

/// MQTT topic filter matching with `+` and `#` wildcards.
pub fn topic_matches_sub(sub: &str, topic: &str) -> bool {
    let mut s = sub.split('/');
    let mut t = topic.split('/');
    loop {
        match (s.next(), t.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

impl Engine {
    pub fn new(
        rules: Vec<Rule>,
        topic_prefix: &str,
        tz: Tz,
        sinks: Vec<Arc<dyn Sink>>,
        clock: Clock,
    ) -> Result<Self, String> {
        let mut seen = std::collections::HashSet::new();
        if !rules.iter().all(|r| seen.insert(r.id.clone())) {
            return Err("rule ids must be unique".into());
        }
        let routes = rules
            .iter()
            .enumerate()
            .flat_map(|(i, r)| r.topics(topic_prefix).into_iter().map(move |t| (t, i)))
            .collect();
        let started_at = clock();
        Ok(Engine {
            state: Mutex::new(State {
                rules,
                active: vec![],
                history: vec![],
                last_message_at: None,
            }),
            prefix: topic_prefix.to_string(),
            tz,
            sinks,
            clock,
            routes,
            started_at,
            history_size: 200,
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn clock(&self) -> f64 {
        (self.clock)()
    }

    // ---- inputs --------------------------------------------------------

    pub fn has_zone_rules(&self) -> bool {
        self.lock().rules.iter().any(|r| r.zone().is_some())
    }

    pub fn subscriptions(&self) -> Vec<String> {
        let mut topics: Vec<String> = self.routes.iter().map(|(t, _)| t.clone()).collect();
        if self.has_zone_rules() {
            topics.push(self.activity_topic());
        }
        topics.sort();
        topics.dedup();
        topics
    }

    /// Frigate publishes zone counts only when they change and does not keep
    /// them on the broker, so after the engine (or its broker link) restarts
    /// it would not know that a desk is already empty. Publishing anything to
    /// `<prefix>/onConnect` makes Frigate answer on `<prefix>/camera_activity`
    /// with every object it is tracking right now and the zones it is in.
    pub fn live_state_request_topic(&self) -> String {
        format!("{}/onConnect", self.prefix)
    }

    pub fn activity_topic(&self) -> String {
        format!("{}/camera_activity", self.prefix)
    }

    /// Set every zone rule's count from Frigate's live snapshot.
    fn apply_live_state(&self, text: &str, now: f64) {
        let cameras: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => {
                warn!("ignoring unreadable camera_activity message");
                return;
            }
        };
        let Some(cameras) = cameras.as_object() else {
            return;
        };
        // Only cameras Frigate has processed a frame for carry an object list;
        // right after Frigate starts there may be none yet (it then publishes
        // every zone count itself).
        let mut by_camera: Vec<(&String, Vec<&serde_json::Map<String, Value>>)> = vec![];
        for (cam, data) in cameras {
            if let Some(objs) = data.get("objects").and_then(|o| o.as_array()) {
                by_camera.push((cam, objs.iter().filter_map(|o| o.as_object()).collect()));
            }
        }
        if by_camera.is_empty() {
            return;
        }
        let everything: Vec<&serde_json::Map<String, Value>> = by_camera
            .iter()
            .flat_map(|(_, objs)| objs.iter().copied())
            .collect();
        let mut st = self.lock();
        st.last_message_at = Some(now);
        for i in 0..st.rules.len() {
            let (zone, object, camera) = match st.rules[i].zone() {
                Some((z, o)) => (z.to_string(), o.to_string(), st.rules[i].camera.clone()),
                None => continue,
            };
            if let Some(cam) = &camera {
                if !cam.is_empty() && !by_camera.iter().any(|(c, _)| *c == cam) {
                    continue; // that camera's state is not known yet
                }
            }
            let count = everything
                .iter()
                .filter(|o| {
                    let in_zone = o
                        .get("current_zones")
                        .and_then(|z| z.as_array())
                        .map(|zs| zs.iter().any(|z| z.as_str() == Some(zone.as_str())))
                        .unwrap_or(false);
                    let label = o.get("label").map(crate::config::text).unwrap_or_default();
                    in_zone && label.replace("-verified", "") == object
                })
                .count() as i64;
            let rule = &mut st.rules[i];
            if rule.last_value.as_ref().and_then(|v| v.as_i64()) != Some(count) {
                info!(
                    "{}: {} {} in '{}' (from Frigate's live state)",
                    rule.id, count, object, zone
                );
            }
            rule.set_value(Value::from(count), now);
            self.evaluate(&mut st, i, now);
        }
    }

    pub fn handle_message(&self, topic: &str, payload: &[u8]) {
        self.handle_message_at(topic, payload, self.clock())
    }

    pub fn handle_message_at(&self, topic: &str, payload: &[u8], now: f64) {
        let text = String::from_utf8_lossy(payload);
        let chars = text.chars().count();
        if topic == self.activity_topic() {
            if chars > MAX_ACTIVITY_CHARS {
                warn!("ignoring oversized camera_activity ({} chars)", chars);
                return;
            }
            self.apply_live_state(&text, now);
            return;
        }
        if chars > MAX_PAYLOAD_CHARS {
            warn!("ignoring oversized payload ({} chars) on {}", chars, topic);
            return;
        }
        let mut st = self.lock();
        st.last_message_at = Some(now);
        for (sub, i) in &self.routes {
            if topic_matches_sub(sub, topic) {
                st.rules[*i].on_message(topic, &text, now);
                self.evaluate(&mut st, *i, now);
            }
        }
    }

    /// Report the MQTT broker connection state (from the MQTT thread).
    pub fn set_link(&self, connected: bool) {
        self.set_link_at(connected, self.clock())
    }

    pub fn set_link_at(&self, connected: bool, now: f64) {
        let mut st = self.lock();
        for i in 0..st.rules.len() {
            if matches!(st.rules[i].kind, Kind::Link) {
                st.rules[i].set_connected(connected, now);
                self.evaluate(&mut st, i, now);
            }
            if connected {
                if let Kind::FrigateOffline { watch_since, .. } = &mut st.rules[i].kind {
                    if watch_since.is_none() {
                        *watch_since = Some(now);
                    }
                }
            }
        }
    }

    pub fn tick(&self) {
        self.tick_at(self.clock())
    }

    pub fn tick_at(&self, now: f64) {
        {
            let mut st = self.lock();
            for i in 0..st.rules.len() {
                self.evaluate(&mut st, i, now);
            }
        }
        for sink in &self.sinks {
            // e.g. the tower switching the buzzer off
            let _ = catch_unwind(AssertUnwindSafe(|| sink.tick()));
        }
    }

    /// Acknowledge one active alert (or all). Silences the buzzer.
    pub fn acknowledge(&self, alert_id: Option<i64>) -> usize {
        let now = self.clock();
        let mut count = 0;
        let mut st = self.lock();
        for k in 0..st.active.len() {
            let a = &st.active[k];
            if a.acked_at.is_none() && (alert_id.is_none() || a.id == alert_id) {
                st.active[k].acked_at = Some(now);
                count += 1;
                let alert = st.active[k].clone();
                sync_history(&mut st.history, &alert);
                for sink in &self.sinks {
                    if catch_unwind(AssertUnwindSafe(|| sink.alert_acked(&alert))).is_err() {
                        log::error!("alert_acked failed in {}", sink.name());
                    }
                }
            }
        }
        count
    }

    // ---- core ----------------------------------------------------------

    fn evaluate(&self, st: &mut State, i: usize, now: f64) {
        let raw = st.rules[i].raw(now, &self.tz);
        let change = st.rules[i].debouncer.update(raw, now);
        match change {
            Some(true) => {
                let rule = &st.rules[i];
                // Backdate to when the condition actually started.
                let mut alert = Alert::new(rule, now - rule.debouncer.trigger_after);
                warn!("ALERT raised: {} - {}", rule.name, alert.message);
                for sink in &self.sinks {
                    if catch_unwind(AssertUnwindSafe(|| sink.alert_raised(&mut alert, rule)))
                        .is_err()
                    {
                        log::error!("alert_raised failed in {}", sink.name());
                    }
                }
                let rid = rule.id.clone();
                st.active.retain(|a| a.rule_id != rid);
                st.active.push(alert.clone());
                st.history.push(alert);
                let excess = st.history.len().saturating_sub(self.history_size);
                st.history.drain(..excess);
            }
            Some(false) => {
                let rid = st.rules[i].id.clone();
                if let Some(pos) = st.active.iter().position(|a| a.rule_id == rid) {
                    let mut alert = st.active.remove(pos);
                    alert.ended_at = Some(now);
                    sync_history(&mut st.history, &alert);
                    let rule = &st.rules[i];
                    info!("ALERT cleared: {}", rule.name);
                    for sink in &self.sinks {
                        if catch_unwind(AssertUnwindSafe(|| sink.alert_cleared(&alert, rule)))
                            .is_err()
                        {
                            log::error!("alert_cleared failed in {}", sink.name());
                        }
                    }
                }
            }
            None => {}
        }
    }

    // ---- introspection -------------------------------------------------

    pub fn status(&self) -> Value {
        let now = self.clock();
        let st = self.lock();
        let rules: Vec<Value> = st
            .rules
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "name": r.name,
                    "type": r.type_name(),
                    "camera": r.camera,
                    "severity": r.severity,
                    "in_schedule": r.in_schedule(now, &self.tz),
                    "value": r.last_value,
                    "value_age": r.last_value_at.map(|t| round1(now - t)),
                    "condition": r.raw(now, &self.tz),
                    "active": r.debouncer.active,
                    "pending_seconds": r.debouncer.seconds_pending(now).map(round1),
                    "trigger_after": r.debouncer.trigger_after,
                    "clear_after": r.debouncer.clear_after,
                })
            })
            .collect();
        json!({
            "now": now,
            "uptime": (now - self.started_at).round() as i64,
            "last_message_age": st.last_message_at.map(|t| round1(now - t)),
            "rules": rules,
            "active": st.active.iter().map(Alert::to_value).collect::<Vec<_>>(),
            "history": st.history.iter().rev().take(50).map(Alert::to_value).collect::<Vec<_>>(),
        })
    }

    /// Messages waiting in a notification outbox (0 without one).
    pub fn notify_waiting(&self) -> i64 {
        self.sinks.iter().find_map(|s| s.waiting()).unwrap_or(0)
    }
}

fn sync_history(history: &mut [Alert], alert: &Alert) {
    if let Some(h) = history.iter_mut().rev().find(|h| h.seq == alert.seq) {
        *h = alert.clone();
    }
}
