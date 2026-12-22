//! Rule types and the debounce state machine.
//!
//! Everything here is pure: no MQTT, no I/O, no wall clock. Callers pass `now`
//! (epoch seconds) in, which keeps the logic testable with a fake clock.
//!
//! A rule turns the latest Frigate data into a *raw condition* per evaluation:
//!   Some(true)  -> the bad thing is happening right now
//!   Some(false) -> all clear right now
//!   None        -> can't tell (unknown / neutral state such as "occluded"); timers pause
//!
//! A `Debouncer` turns the noisy raw condition into a stable alert state:
//! the condition must hold for `trigger_after` seconds before the alert is
//! raised and be clear for `clear_after` seconds before it is cleared. This is
//! the main defence against false alarms from a hand over a tray, a worker
//! leaning out of frame for a moment, or a single bad detection.

use chrono::{Datelike, NaiveTime, TimeZone, Timelike};
use chrono_tz::Tz;
use serde_json::Value;

use crate::config::{self, get, py_repr, text, truthy, value_repr};

pub const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
pub const NOTIFY_CHANNELS: [&str; 3] = ["webhook", "whatsapp", "ntfy"];

// --------------------------------------------------------------------------
// Debounce state machine
// --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Debouncer {
    pub trigger_after: f64,
    pub clear_after: f64,
    pub active: bool,
    /// When the raw condition first disagreed with `active`; None if it agrees.
    pub pending_since: Option<f64>,
}

impl Debouncer {
    pub fn new(trigger_after: f64, clear_after: f64) -> Self {
        Debouncer {
            trigger_after,
            clear_after,
            active: false,
            pending_since: None,
        }
    }

    /// Feed the latest raw condition. Returns the new state on a change.
    pub fn update(&mut self, raw: Option<bool>, now: f64) -> Option<bool> {
        let raw = match raw {
            Some(r) if r != self.active => r,
            _ => {
                self.pending_since = None;
                return None;
            }
        };
        let since = *self.pending_since.get_or_insert(now);
        let needed = if raw {
            self.trigger_after
        } else {
            self.clear_after
        };
        if now - since >= needed {
            self.active = raw;
            self.pending_since = None;
            return Some(raw);
        }
        None
    }

    pub fn seconds_pending(&self, now: f64) -> Option<f64> {
        self.pending_since.map(|p| now - p)
    }
}

// --------------------------------------------------------------------------
// Schedules (e.g. only watch the packing station during shift hours)
// --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub days: Vec<String>,
    pub start: NaiveTime,
    pub end: NaiveTime,
}

impl Window {
    /// `weekday` 0 = Monday.
    pub fn contains(&self, weekday: usize, now: NaiveTime) -> bool {
        let day = DAYS[weekday];
        let has = |d: &str| self.days.iter().any(|x| x == d);
        if self.start <= self.end {
            return has(day) && self.start <= now && now < self.end;
        }
        // Overnight window, e.g. 22:00-06:00: the part after midnight belongs
        // to the previous day's shift.
        if now >= self.start {
            return has(day);
        }
        let prev = DAYS[(weekday + 6) % 7];
        has(prev) && now < self.end
    }
}

/// `time.fromisoformat`: HH, HH:MM, HH:MM:SS, HH:MM:SS.ffffff, HHMM, HHMMSS.
pub fn parse_time(s: &str) -> Result<NaiveTime, String> {
    let bad = || format!("Invalid isoformat string: {}", py_repr(s));
    let (main, frac) = match s.split_once(['.', ',']) {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    let parts: Vec<&str> = if main.contains(':') {
        main.split(':').collect()
    } else {
        if main.len() % 2 != 0 || main.is_empty() || main.len() > 6 {
            return Err(bad());
        }
        (0..main.len())
            .step_by(2)
            .map(|i| &main[i..i + 2])
            .collect()
    };
    if parts.is_empty()
        || parts.len() > 3
        || parts
            .iter()
            .any(|p| p.len() != 2 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(bad());
    }
    if frac.is_some() && parts.len() != 3 {
        return Err(bad());
    }
    let n = |i: usize| parts.get(i).map(|p| p.parse::<u32>().unwrap()).unwrap_or(0);
    let micro = match frac {
        None => 0,
        Some(f) if (f.len() == 3 || f.len() == 6) && f.bytes().all(|b| b.is_ascii_digit()) => {
            let v: u32 = f.parse().unwrap();
            if f.len() == 3 {
                v * 1000
            } else {
                v
            }
        }
        Some(_) => return Err(bad()),
    };
    NaiveTime::from_hms_micro_opt(n(0), n(1), n(2), micro).ok_or_else(|| {
        if n(0) > 23 {
            "hour must be in 0..23".to_string()
        } else {
            bad()
        }
    })
}

pub fn parse_schedule(raw: Option<&Value>) -> Result<Vec<Window>, String> {
    let items = match raw {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) => a.clone(),
        Some(other) => vec![other.clone()],
    };
    let mut windows = vec![];
    for w in items {
        if !w.is_object() {
            return Err("each schedule entry needs days, start and end".into());
        }
        let days: Vec<String> = match get(&w, "days") {
            None => DAYS.iter().map(|d| d.to_string()).collect(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|d| text(d).to_lowercase().chars().take(3).collect())
                .collect(),
            Some(one) => vec![text(one).to_lowercase().chars().take(3).collect()],
        };
        for d in &days {
            if !DAYS.contains(&d.as_str()) {
                return Err(format!("unknown day {} in schedule", py_repr(d)));
            }
        }
        let start = parse_time(&get(&w, "start").map(text).unwrap_or_else(|| "00:00".into()))?;
        let end = parse_time(
            &get(&w, "end")
                .map(text)
                .unwrap_or_else(|| "23:59:59".into()),
        )?;
        windows.push(Window { days, start, end });
    }
    Ok(windows)
}

// --------------------------------------------------------------------------
// Rules
// --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NotifyTo {
    pub whatsapp: Option<Vec<String>>,
    pub ntfy: Option<String>,
}

impl NotifyTo {
    pub fn is_empty(&self) -> bool {
        self.whatsapp.is_none() && self.ntfy.is_none()
    }

    /// Recipients for one channel, as stored in the outbox.
    pub fn for_channel(&self, channel: &str) -> Option<Value> {
        match channel {
            "whatsapp" => self.whatsapp.as_ref().map(|n| Value::from(n.clone())),
            "ntfy" => self.ntfy.as_ref().map(|t| Value::from(t.clone())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Station absence: fewer than `min_count` objects in the zone for too
    /// long. With `min_count: 1` this is "nobody at the desk".
    Absence {
        zone: String,
        object: String,
        min_count: i64,
    },
    /// Unauthorized entry: someone inside a zone that should stay empty.
    RestrictedZone {
        zone: String,
        object: String,
        max_count: i64,
    },
    /// Right-vs-wrong check driven by a Frigate state classification model.
    /// States in `bad_states` raise the alert, states in `good_states` clear
    /// it, any other state (e.g. `occluded`) pauses the timers. With no
    /// `good_states`, every state that isn't bad counts as good.
    Classification {
        model: String,
        bad_states: Vec<String>,
        good_states: Vec<String>,
    },
    /// Built-in health check: Frigate (and so all monitoring) is down.
    /// Frigate keeps `frigate/available` retained, so a running Frigate always
    /// answers on subscribe. Nothing `startup_grace` seconds after the broker
    /// link came up means it never started.
    FrigateOffline {
        startup_grace: f64,
        watch_since: Option<f64>,
    },
    /// Built-in health check: the engine has lost the MQTT broker.
    Link,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub camera: Option<String>,
    pub severity: String,
    /// Drive a red light / buzzer.
    pub tower: bool,
    /// Send webhook / WhatsApp / push.
    pub notify: bool,
    pub debouncer: Debouncer,
    pub schedule: Vec<Window>,
    /// Which named towers this rule drives; "default" is the main tower.
    pub towers: Vec<String>,
    /// Which notification channels to use (None = all configured ones).
    pub notify_channels: Option<Vec<String>>,
    pub notify_to: NotifyTo,
    pub kind: Kind,
    pub last_value: Option<Value>,
    pub last_value_at: Option<f64>,
}

fn human(seconds: f64) -> String {
    let s = seconds.trunc() as i64;
    if s < 60 {
        return format!("{} s", s);
    }
    let (m, s) = (s.div_euclid(60), s.rem_euclid(60));
    if s == 0 {
        format!("{} min", m)
    } else {
        format!("{} min {} s", m, s)
    }
}

/// Parse an object count. Anything that isn't a sane count is ignored:
/// "inf", "nan", huge or negative numbers mean a broken or hostile publisher.
pub fn parse_count(payload: &str) -> Option<i64> {
    let v = config::parse_float(payload)?;
    if v.is_nan() || !(0.0..=10_000.0).contains(&v) {
        return None;
    }
    Some(v.trunc() as i64)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase(),
        None => String::new(),
    }
}

impl Rule {
    pub fn type_name(&self) -> &'static str {
        match self.kind {
            Kind::Absence { .. } => "absence",
            Kind::RestrictedZone { .. } => "restricted_zone",
            Kind::Classification { .. } => "classification",
            Kind::FrigateOffline { .. } | Kind::Link => "system",
        }
    }

    /// (zone, object) for rules driven by Frigate's per-zone counts.
    pub fn zone(&self) -> Option<(&str, &str)> {
        match &self.kind {
            Kind::Absence { zone, object, .. } | Kind::RestrictedZone { zone, object, .. } => {
                Some((zone, object))
            }
            _ => None,
        }
    }

    pub fn topics(&self, prefix: &str) -> Vec<String> {
        match &self.kind {
            Kind::Absence { zone, object, .. } | Kind::RestrictedZone { zone, object, .. } => {
                vec![format!("{}/{}/{}", prefix, zone, object)]
            }
            Kind::Classification { model, .. } => vec![format!(
                "{}/{}/classification/{}",
                prefix,
                self.camera.as_deref().unwrap_or("None"),
                model
            )],
            Kind::FrigateOffline { .. } => vec![format!("{}/available", prefix)],
            Kind::Link => vec![],
        }
    }

    pub fn on_message(&mut self, _topic: &str, payload: &str, now: f64) {
        match &self.kind {
            Kind::Absence { .. } | Kind::RestrictedZone { .. } => {
                if let Some(c) = parse_count(payload) {
                    self.set_value(Value::from(c), now);
                }
            }
            Kind::Classification { .. } => self.set_value(Value::from(payload.trim()), now),
            Kind::FrigateOffline { .. } => {
                self.set_value(Value::from(payload.trim().to_lowercase()), now)
            }
            Kind::Link => {}
        }
    }

    pub fn set_value(&mut self, v: Value, now: f64) {
        self.last_value = Some(v);
        self.last_value_at = Some(now);
    }

    pub fn set_connected(&mut self, connected: bool, now: f64) {
        self.set_value(
            Value::from(if connected {
                "connected"
            } else {
                "disconnected"
            }),
            now,
        );
    }

    fn count(&self) -> Option<i64> {
        self.last_value.as_ref().and_then(|v| v.as_i64())
    }

    fn state(&self) -> Option<String> {
        self.last_value.as_ref().map(text)
    }

    pub fn condition(&self) -> Option<bool> {
        match &self.kind {
            Kind::Absence { min_count, .. } => self.count().map(|c| c < *min_count),
            Kind::RestrictedZone { max_count, .. } => self.count().map(|c| c > *max_count),
            Kind::Classification {
                bad_states,
                good_states,
                ..
            } => {
                let state = self.state()?;
                if bad_states.contains(&state) {
                    return Some(true);
                }
                if good_states.is_empty() || good_states.contains(&state) {
                    return Some(false);
                }
                None
            }
            Kind::FrigateOffline { .. } => self.state().map(|s| s != "online"),
            Kind::Link => self.state().map(|s| s != "connected"),
        }
    }

    pub fn describe(&self) -> String {
        match &self.kind {
            Kind::Absence {
                zone,
                object,
                min_count,
            } => {
                if *min_count <= 1 {
                    return format!(
                        "No {} at '{}' for over {}",
                        object,
                        zone,
                        human(self.debouncer.trigger_after)
                    );
                }
                let things = if object == "person" {
                    "people".to_string()
                } else {
                    format!("{}s", object)
                };
                format!(
                    "Only {} of {} expected {} at '{}' for over {}",
                    self.last_value
                        .as_ref()
                        .map(text)
                        .unwrap_or_else(|| "None".into()),
                    min_count,
                    things,
                    zone,
                    human(self.debouncer.trigger_after)
                )
            }
            Kind::RestrictedZone { zone, object, .. } => {
                format!(
                    "{} detected in restricted zone '{}'",
                    capitalize(object),
                    zone
                )
            }
            Kind::Classification { model, .. } => {
                let state = self
                    .state()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "a wrong state".into());
                format!(
                    "'{}' on {} reports {}",
                    model,
                    self.camera.as_deref().unwrap_or("None"),
                    state
                )
            }
            Kind::FrigateOffline { .. } => {
                if self.last_value.is_none() {
                    "Frigate has not reported since startup: cameras are NOT being monitored".into()
                } else {
                    "Frigate is offline: cameras are NOT being monitored".into()
                }
            }
            Kind::Link => {
                "Lost connection to the camera message broker: cameras are NOT being monitored"
                    .into()
            }
        }
    }

    pub fn in_schedule(&self, now: f64, tz: &Tz) -> bool {
        if self.schedule.is_empty() {
            return true;
        }
        let secs = now.floor() as i64;
        let nanos = ((now - now.floor()) * 1e9) as u32;
        let t = match tz.timestamp_opt(secs, nanos.min(999_999_999)).single() {
            Some(t) => t,
            None => return true,
        };
        let wd = t.weekday().num_days_from_monday() as usize;
        let time =
            NaiveTime::from_hms_nano_opt(t.hour(), t.minute(), t.second(), t.nanosecond()).unwrap();
        self.schedule.iter().any(|w| w.contains(wd, time))
    }

    pub fn raw(&self, now: f64, tz: &Tz) -> Option<bool> {
        if let Kind::FrigateOffline {
            startup_grace,
            watch_since,
        } = &self.kind
        {
            if self.last_value.is_none() {
                return match watch_since {
                    Some(since) if now - since >= *startup_grace => Some(true),
                    _ => None,
                };
            }
            return self.condition();
        }
        if !self.in_schedule(now, tz) {
            return Some(false);
        }
        self.condition()
    }
}

// --------------------------------------------------------------------------
// Construction from config
// --------------------------------------------------------------------------

pub const RULE_TYPES: [&str; 3] = ["absence", "restricted_zone", "classification"];

/// Per-type defaults for (trigger_after, clear_after) in seconds.
pub fn default_timing(rtype: &str) -> (f64, f64) {
    match rtype {
        "absence" => (120.0, 5.0),
        "restricted_zone" => (2.0, 10.0),
        _ => (3.0, 3.0),
    }
}

fn str_list(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter(|x| !x.is_null()).map(text).collect(),
        Value::Null => vec![],
        other => vec![text(other)],
    }
}

pub fn build_rule(cfg: &Value) -> Result<Rule, String> {
    if !cfg.is_object() {
        return Err("each rule must be a mapping of settings (id, type, ...)".into());
    }
    let rtype = get(cfg, "type").map(text);
    let rtype = match rtype {
        Some(t) if RULE_TYPES.contains(&t.as_str()) && get(cfg, "type").unwrap().is_string() => t,
        _ => {
            return Err(format!(
                "rule {}: unknown type {}",
                value_repr(cfg.get("id")),
                value_repr(cfg.get("type"))
            ))
        }
    };
    let rid = match get(cfg, "id") {
        Some(v) if truthy(v) => text(v),
        _ => return Err("every rule needs an id".into()),
    };
    let rq = py_repr(&rid);

    let (trig_default, clear_default) = default_timing(&rtype);
    let debouncer = Debouncer::new(
        config::f64_or(cfg, "trigger_after", trig_default)
            .map_err(|e| format!("rule {}: {}", rq, e))?,
        config::f64_or(cfg, "clear_after", clear_default)
            .map_err(|e| format!("rule {}: {}", rq, e))?,
    );
    let towers = parse_towers(&rid, cfg.get("tower"))?;
    let (notify, channels) = parse_notify(&rid, cfg.get("notify"))?;
    let mut rule = Rule {
        id: rid.clone(),
        name: config::str_or(cfg, "name", &rid),
        camera: config::opt_str(cfg, "camera"),
        severity: config::str_or(cfg, "severity", "warning"),
        tower: !towers.is_empty(),
        notify,
        debouncer,
        schedule: parse_schedule(cfg.get("schedule")).map_err(|e| format!("rule {}: {}", rq, e))?,
        towers,
        notify_channels: channels,
        notify_to: parse_notify_to(&rid, cfg.get("notify_to"))?,
        kind: Kind::Link,
        last_value: None,
        last_value_at: None,
    };

    if rtype == "absence" || rtype == "restricted_zone" {
        let zone = match get(cfg, "zone") {
            Some(z) if truthy(z) => text(z),
            _ => return Err(format!("rule {}: 'zone' is required", rq)),
        };
        let object = config::str_or(cfg, "object", "person");
        rule.kind = if rtype == "restricted_zone" {
            let max_count =
                config::i64_or(cfg, "max_count", 0).map_err(|e| format!("rule {}: {}", rq, e))?;
            Kind::RestrictedZone {
                zone,
                object,
                max_count,
            }
        } else {
            let min_count =
                config::i64_or(cfg, "min_count", 1).map_err(|e| format!("rule {}: {}", rq, e))?;
            if min_count < 1 {
                return Err(format!("rule {}: 'min_count' must be 1 or more", rq));
            }
            Kind::Absence {
                zone,
                object,
                min_count,
            }
        };
        return Ok(rule);
    }

    // classification
    for key in ["camera", "model", "bad_states"] {
        if !get(cfg, key).map(truthy).unwrap_or(false) {
            return Err(format!("rule {}: {} is required", rq, py_repr(key)));
        }
    }
    rule.kind = Kind::Classification {
        model: text(&cfg["model"]),
        bad_states: str_list(&cfg["bad_states"]),
        good_states: cfg.get("good_states").map(str_list).unwrap_or_default(),
    };
    Ok(rule)
}

fn yaml_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "yes" | "on" | "true" => Some(true),
            "no" | "off" | "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// `tower: true` (main tower), `false` (none), a name, or a list of names.
pub fn parse_towers(rid: &str, value: Option<&Value>) -> Result<Vec<String>, String> {
    let value = match value {
        None | Some(Value::Null) => return Ok(vec!["default".into()]),
        Some(v) => v,
    };
    match yaml_bool(value) {
        Some(true) => return Ok(vec!["default".into()]),
        Some(false) => return Ok(vec![]),
        None => {}
    }
    let bad = || {
        format!(
            "rule {}: 'tower' must be true, false, a tower name or a list of names",
            py_repr(rid)
        )
    };
    let names: Vec<&Value> = match value {
        Value::String(_) => vec![value],
        Value::Array(a) => a.iter().collect(),
        _ => return Err(bad()),
    };
    let mut out: Vec<String> = vec![];
    for n in names {
        match n {
            Value::String(s) if !s.is_empty() => {
                if !out.contains(s) {
                    out.push(s.clone());
                }
            }
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

/// `notify: true` (all channels), `false` (none) or a list of channel names.
pub fn parse_notify(
    rid: &str,
    value: Option<&Value>,
) -> Result<(bool, Option<Vec<String>>), String> {
    let value = match value {
        None | Some(Value::Null) => return Ok((true, None)),
        Some(v) => v,
    };
    if let Some(b) = yaml_bool(value) {
        return Ok((b, None));
    }
    let names: Vec<String> = match value {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().map(text).collect(),
        _ => {
            return Err(format!(
                "rule {}: 'notify' must be true, false or a list of channels",
                py_repr(rid)
            ))
        }
    };
    if let Some(bad) = names
        .iter()
        .find(|n| !NOTIFY_CHANNELS.contains(&n.as_str()))
    {
        return Err(format!(
            "rule {}: unknown notify channel {} (use {})",
            py_repr(rid),
            py_repr(bad),
            NOTIFY_CHANNELS.join(", ")
        ));
    }
    Ok((!names.is_empty(), Some(names)))
}

/// Per-rule recipients: whatsapp numbers and/or an ntfy topic.
pub fn parse_notify_to(rid: &str, value: Option<&Value>) -> Result<NotifyTo, String> {
    let value = match value {
        Some(v) if truthy(v) => v,
        _ => return Ok(NotifyTo::default()),
    };
    let map = value.as_object().ok_or_else(|| {
        format!(
            "rule {}: 'notify_to' must map channel -> recipients",
            py_repr(rid)
        )
    })?;
    let mut out = NotifyTo::default();
    for (key, v) in map {
        // Blank entries (an unset ${VAR:-} in the config) fall back to the
        // channel's normal recipients instead of silencing the rule.
        match key.as_str() {
            "whatsapp" => {
                let items: Vec<&Value> = match v {
                    Value::Array(a) => a.iter().collect(),
                    other => vec![other],
                };
                let nums: Vec<String> = items
                    .into_iter()
                    .filter(|n| !n.is_null())
                    .map(|n| text(n).trim().to_string())
                    .filter(|n| !n.is_empty())
                    .collect();
                if !nums.is_empty() {
                    out.whatsapp = Some(nums);
                }
            }
            "ntfy" => {
                let topic = if v.is_null() {
                    String::new()
                } else {
                    text(v).trim().to_string()
                };
                if topic.contains('/') || topic.contains(' ') {
                    return Err(format!(
                        "rule {}: notify_to.ntfy must be a single topic name",
                        py_repr(rid)
                    ));
                }
                if !topic.is_empty() {
                    out.ntfy = Some(topic);
                }
            }
            other => {
                return Err(format!(
                    "rule {}: notify_to supports whatsapp and ntfy, not {}",
                    py_repr(rid),
                    py_repr(other)
                ))
            }
        }
    }
    Ok(out)
}

fn system_rule(id: &str, name: &str, cfg: &Value, kind: Kind) -> Result<Rule, String> {
    let tower = config::bool_or(cfg, "tower", true);
    Ok(Rule {
        id: id.into(),
        name: name.into(),
        camera: None,
        severity: "critical".into(),
        tower,
        notify: config::bool_or(cfg, "notify", true),
        debouncer: Debouncer::new(
            config::f64_or(cfg, "trigger_after", 30.0).map_err(|e| format!("{}: {}", id, e))?,
            config::f64_or(cfg, "clear_after", 5.0).map_err(|e| format!("{}: {}", id, e))?,
        ),
        schedule: vec![],
        towers: vec!["default".into()],
        notify_channels: None,
        notify_to: NotifyTo::default(),
        kind,
        last_value: None,
        last_value_at: None,
    })
}

pub fn build_link_rule(cfg: &Value) -> Result<Rule, String> {
    system_rule("broker_link", "Monitoring link lost", cfg, Kind::Link)
}

pub fn build_offline_rule(cfg: &Value) -> Result<Rule, String> {
    let grace = config::f64_or(cfg, "startup_grace", 60.0)
        .map_err(|e| format!("frigate_offline: {}", e))?;
    system_rule(
        "frigate_offline",
        "Frigate offline",
        cfg,
        Kind::FrigateOffline {
            startup_grace: grace,
            watch_since: None,
        },
    )
}
