//! Shop-floor outputs: red/green signal tower and buzzer, driven by a relay.
//!
//! Drivers:
//!   mock   - logs only (development, demos without hardware)
//!   gpio   - Raspberry Pi GPIO pins wired to a relay board (/dev/gpiochip*)
//!   serial - LCUS-type USB relay boards (CH340 serial, very common and cheap)
//!
//! Every driver exposes `set(channel, on)` for the logical channels `red`,
//! `green` and `buzzer`. A channel left out of `pins` / `relays` is simply not
//! wired, so a buzzer-only "room chime" is a tower with one channel.
//!
//! A site can have several named towers (one per lane, bay or room): each rule
//! says which tower(s) it drives. Towers on the same USB relay board share the
//! serial port.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use log::{error, info};
use regex::Regex;
use serde_json::{Map, Value};

use crate::config::{self, get, py_repr, text};
use crate::engine::{Alert, Clock, Sink};
use crate::rules::Rule;

pub const CHANNELS: [&str; 3] = ["red", "green", "buzzer"];

pub fn tower_name_ok(name: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,40}$").unwrap())
        .is_match(name)
}

/// Why a tower could not be set up.
#[derive(Debug)]
pub enum TowerError {
    /// A mistake in the config file.
    Config(String),
    /// A device that could not be opened (USB relay unplugged, no permission).
    Device(String),
    /// The hardware itself is not there (no GPIO on this machine).
    Hardware(String),
}

pub trait Driver: Send {
    fn set(&mut self, channel: &str, on: bool) -> Result<(), String>;
    fn close(&mut self);
}

// ------------------------------------------------------------------ mock

pub struct MockDriver {
    name: String,
    state: HashMap<String, bool>,
}

impl MockDriver {
    pub fn new(name: &str) -> Self {
        MockDriver {
            name: name.into(),
            state: CHANNELS.iter().map(|c| (c.to_string(), false)).collect(),
        }
    }
}

impl Driver for MockDriver {
    fn set(&mut self, channel: &str, on: bool) -> Result<(), String> {
        if self.state.get(channel) != Some(&on) {
            info!(target: "arivien::outputs", "[tower:mock:{}] {} -> {}", self.name, channel, if on { "ON" } else { "off" });
        }
        self.state.insert(channel.into(), on);
        Ok(())
    }
    fn close(&mut self) {}
}

// ------------------------------------------------------------------ gpio

fn parse_pin(v: &Value) -> Result<u32, String> {
    let t = text(v);
    let digits = t
        .trim()
        .trim_start_matches("GPIO")
        .trim_start_matches("gpio");
    digits
        .parse::<u32>()
        .map_err(|_| format!("{} is not a GPIO pin number", py_repr(&t)))
}

enum GpioBackend {
    Cdev(gpiocdev::Request),
    /// Pin levels kept in memory and logged (like gpiozero's mock pins), for
    /// tests and demos: ARIVIEN_GPIO_PIN_FACTORY=mock.
    Mock(HashMap<u32, bool>),
}

/// Pi GPIO -> relay module. `pins` maps channel -> BCM pin number.
/// Many cheap relay boards are active-low; set `active_high: false` for those.
pub struct GpioDriver {
    pins: Vec<(String, u32)>,
    active_high: bool,
    backend: GpioBackend,
}

/// The Pi's 40-pin header chip: pinctrl-rp1 on a Pi 5, bcm2711/2835 before.
fn find_header_chip() -> Result<std::path::PathBuf, String> {
    let chips = gpiocdev::chip::chips().map_err(|e| e.to_string())?;
    if chips.is_empty() {
        return Err("no GPIO chip found (/dev/gpiochip*): is this a Raspberry Pi, and is the device passed to the container?".into());
    }
    for want in ["pinctrl-rp1", "pinctrl-bcm2711", "pinctrl-bcm2835"] {
        for p in &chips {
            if let Ok(c) = gpiocdev::Chip::from_path(p) {
                if c.info().map(|i| i.label.contains(want)).unwrap_or(false) {
                    return Ok(p.clone());
                }
            }
        }
    }
    Ok(chips[0].clone())
}

impl GpioDriver {
    pub fn new(spec: &Value) -> Result<Self, TowerError> {
        let active_high = config::bool_or(spec, "active_high", true);
        let pins_cfg = get(spec, "pins")
            .and_then(|p| p.as_object())
            .ok_or_else(|| {
                TowerError::Config("the gpio driver needs 'pins' (channel: BCM pin number)".into())
            })?;
        let mut pins = vec![];
        for (ch, pin) in pins_cfg {
            pins.push((ch.clone(), parse_pin(pin).map_err(TowerError::Config)?));
        }
        let mock = std::env::var("ARIVIEN_GPIO_PIN_FACTORY")
            .map(|v| v == "mock")
            .unwrap_or(false);
        let backend = if mock {
            let mut levels = HashMap::new();
            for (ch, pin) in &pins {
                // initial value: off
                let level = !active_high;
                levels.insert(*pin, level);
                info!(target: "arivien::outputs", "[gpio:mock] pin {} ({}) -> {}", pin, ch, if level { "high" } else { "low" });
            }
            GpioBackend::Mock(levels)
        } else {
            let chip = match get(spec, "chip") {
                Some(c) => std::path::PathBuf::from(text(c)),
                None => find_header_chip().map_err(TowerError::Hardware)?,
            };
            let offsets: Vec<u32> = pins.iter().map(|(_, p)| *p).collect();
            let mut b = gpiocdev::Request::builder();
            b.on_chip(&chip)
                .with_consumer("arivien")
                .with_lines(&offsets)
                .as_output(gpiocdev::line::Value::Inactive);
            if !active_high {
                b.as_active_low();
            }
            let req = b.request().map_err(|e| {
                TowerError::Hardware(format!(
                    "could not claim GPIO pins {:?} on {}: {}",
                    offsets,
                    chip.display(),
                    e
                ))
            })?;
            GpioBackend::Cdev(req)
        };
        Ok(GpioDriver {
            pins,
            active_high,
            backend,
        })
    }
}

impl Driver for GpioDriver {
    fn set(&mut self, channel: &str, on: bool) -> Result<(), String> {
        let Some(pin) = self
            .pins
            .iter()
            .find(|(c, _)| c == channel)
            .map(|(_, p)| *p)
        else {
            return Ok(());
        };
        match &mut self.backend {
            GpioBackend::Cdev(req) => {
                let v = if on {
                    gpiocdev::line::Value::Active
                } else {
                    gpiocdev::line::Value::Inactive
                };
                req.set_value(pin, v).map_err(|e| e.to_string())
            }
            GpioBackend::Mock(levels) => {
                let level = on == self.active_high;
                if levels.get(&pin) != Some(&level) {
                    info!(target: "arivien::outputs", "[gpio:mock] pin {} ({}) -> {}", pin, channel, if level { "high" } else { "low" });
                }
                levels.insert(pin, level);
                Ok(())
            }
        }
    }

    fn close(&mut self) {
        let chans: Vec<String> = self.pins.iter().map(|(c, _)| c.clone()).collect();
        for ch in chans {
            let _ = self.set(&ch, false);
        }
    }
}

// ------------------------------------------------------------------ serial

type SharedPort = Arc<Mutex<Box<dyn serialport::SerialPort>>>;

/// One open port per device path, shared by every tower wired to that board
/// (e.g. lane 1 on relays 1-2 and lane 2 on relays 3-4 of an LCUS-4).
fn ports() -> &'static Mutex<HashMap<String, (SharedPort, usize)>> {
    static PORTS: OnceLock<Mutex<HashMap<String, (SharedPort, usize)>>> = OnceLock::new();
    PORTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// How many towers share the open port at `path` (None if it is not open).
pub fn serial_users(path: &str) -> Option<usize> {
    ports()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(path)
        .map(|(_, n)| *n)
}

/// LCUS-1/2/4 USB relay boards: 4-byte frames A0 <ch> <state> <checksum>.
/// `relays` maps channel -> relay number on the board (1-based).
pub struct SerialRelayDriver {
    path: String,
    relays: Vec<(String, u8)>,
    port: SharedPort,
}

pub fn lcus_frame(relay: u8, on: bool) -> [u8; 4] {
    let state = on as u8;
    [
        0xA0,
        relay,
        state,
        0xA0u8.wrapping_add(relay).wrapping_add(state),
    ]
}

impl SerialRelayDriver {
    pub fn new(spec: &Value) -> Result<Self, TowerError> {
        let path = config::str_or(spec, "port", "/dev/ttyUSB0");
        let relays_cfg = get(spec, "relays")
            .and_then(|p| p.as_object())
            .ok_or_else(|| {
                TowerError::Config(
                    "the serial driver needs 'relays' (channel: relay number)".into(),
                )
            })?;
        let mut relays = vec![];
        for (ch, n) in relays_cfg {
            let n = config::to_i64(n)
                .map_err(|e| TowerError::Config(format!("relay for {}: {}", ch, e)))?;
            let n = u8::try_from(n)
                .map_err(|_| TowerError::Config(format!("relay number {} is out of range", n)))?;
            relays.push((ch.clone(), n));
        }
        let baud = config::i64_or(spec, "baud", 9600).map_err(TowerError::Config)? as u32;
        let mut map = ports().lock().unwrap_or_else(|e| e.into_inner());
        let port = match map.get_mut(&path) {
            Some((p, users)) => {
                *users += 1;
                p.clone()
            }
            None => {
                let p = serialport::new(&path, baud)
                    .timeout(Duration::from_secs(1))
                    .open()
                    .map_err(|e| {
                        TowerError::Device(format!("could not open port {}: {}", path, e))
                    })?;
                let p: SharedPort = Arc::new(Mutex::new(p));
                map.insert(path.clone(), (p.clone(), 1));
                p
            }
        };
        Ok(SerialRelayDriver { path, relays, port })
    }
}

impl Driver for SerialRelayDriver {
    fn set(&mut self, channel: &str, on: bool) -> Result<(), String> {
        let Some(num) = self
            .relays
            .iter()
            .find(|(c, _)| c == channel)
            .map(|(_, n)| *n)
        else {
            return Ok(());
        };
        let mut port = self.port.lock().unwrap_or_else(|e| e.into_inner());
        port.write_all(&lcus_frame(num, on))
            .and_then(|_| port.flush())
            .map_err(|e| e.to_string())
    }

    fn close(&mut self) {
        let chans: Vec<String> = self.relays.iter().map(|(c, _)| c.clone()).collect();
        for ch in chans {
            let _ = self.set(&ch, false);
        }
        let mut map = ports().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, users)) = map.get_mut(&self.path) {
            *users -= 1;
            if *users == 0 {
                map.remove(&self.path);
            }
        }
    }
}

pub const DRIVERS: [&str; 3] = ["gpio", "mock", "serial"];

pub fn make_driver(name: &str, spec: &Value) -> Result<Box<dyn Driver>, TowerError> {
    match config::str_or(spec, "driver", "mock").as_str() {
        "mock" => Ok(Box::new(MockDriver::new(name))),
        "gpio" => Ok(Box::new(GpioDriver::new(spec)?)),
        "serial" => Ok(Box::new(SerialRelayDriver::new(spec)?)),
        other => Err(TowerError::Config(format!(
            "unknown tower driver {} (use one of [{}])",
            py_repr(other),
            DRIVERS
                .iter()
                .map(|d| py_repr(d))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

// ------------------------------------------------------------------ tower

struct TowerState {
    driver: Box<dyn Driver>,
    /// rule_id -> (alert identity, acknowledged)
    alerts: Vec<(String, u64, bool)>,
    buzzer_until: Option<f64>,
}

/// Alert sink that keeps the tower light in sync with active alerts.
///
/// - Red while any tower-enabled alert is active, green otherwise.
/// - Buzzer sounds when an alert is raised: for `buzzer_seconds`, or until
///   acknowledged if `buzzer_seconds` is 0. Acknowledging silences it.
pub struct TowerController {
    pub name: String,
    pub buzzer_seconds: f64,
    clock: Clock,
    st: Mutex<TowerState>,
}

impl TowerController {
    pub fn new(driver: Box<dyn Driver>, buzzer_seconds: f64, clock: Clock, name: &str) -> Self {
        let t = TowerController {
            name: name.into(),
            buzzer_seconds,
            clock,
            st: Mutex::new(TowerState {
                driver,
                alerts: vec![],
                buzzer_until: None,
            }),
        };
        t.apply(&mut t.lock());
        t
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TowerState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mine(&self, rule: &Rule) -> bool {
        rule.tower && rule.towers.contains(&self.name)
    }

    fn desired(st: &TowerState) -> [(&'static str, bool); 3] {
        let alarm = !st.alerts.is_empty();
        [
            ("red", alarm),
            ("green", !alarm),
            ("buzzer", st.buzzer_until.is_some()),
        ]
    }

    fn apply(&self, st: &mut TowerState) {
        for (ch, on) in Self::desired(st) {
            if let Err(e) = st.driver.set(ch, on) {
                error!(target: "arivien::outputs", "relay write failed for {}: {}", ch, e);
            }
        }
    }

    pub fn alert_raised(&self, alert: &Alert, rule: &Rule) {
        if !self.mine(rule) {
            return;
        }
        let mut st = self.lock();
        st.alerts.retain(|(rid, _, _)| *rid != rule.id);
        st.alerts.push((rule.id.clone(), alert.seq, false));
        st.buzzer_until = Some(if self.buzzer_seconds <= 0.0 {
            f64::INFINITY
        } else {
            (self.clock)() + self.buzzer_seconds
        });
        self.apply(&mut st);
    }

    pub fn alert_cleared(&self, _alert: &Alert, rule: &Rule) {
        let mut st = self.lock();
        st.alerts.retain(|(rid, _, _)| *rid != rule.id);
        if st.alerts.is_empty() {
            st.buzzer_until = None;
        }
        self.apply(&mut st);
    }

    pub fn alert_acked(&self, alert: &Alert) {
        let mut st = self.lock();
        let Some(entry) = st.alerts.iter_mut().find(|(_, seq, _)| *seq == alert.seq) else {
            return;
        };
        entry.2 = true;
        if st.alerts.iter().all(|(_, _, acked)| *acked) {
            st.buzzer_until = None;
            self.apply(&mut st);
        }
    }

    pub fn tick(&self) {
        let mut st = self.lock();
        if let Some(until) = st.buzzer_until {
            if (self.clock)() >= until {
                st.buzzer_until = None;
                self.apply(&mut st);
            }
        }
    }

    /// Cycle every channel so an installer can check the wiring.
    pub fn test(&self, seconds: f64) {
        for ch in CHANNELS {
            if let Err(e) = self.lock().driver.set(ch, true) {
                error!(target: "arivien::outputs", "relay write failed for {}: {}", ch, e);
            }
            std::thread::sleep(Duration::from_secs_f64(seconds / CHANNELS.len() as f64));
            if let Err(e) = self.lock().driver.set(ch, false) {
                error!(target: "arivien::outputs", "relay write failed for {}: {}", ch, e);
            }
        }
        let mut st = self.lock();
        self.apply(&mut st);
    }

    pub fn state(&self) -> Value {
        let st = self.lock();
        let mut m = Map::new();
        for (ch, on) in Self::desired(&st) {
            m.insert(ch.into(), Value::Bool(on));
        }
        Value::Object(m)
    }

    pub fn close(&self) {
        self.lock().driver.close();
    }
}

impl Sink for TowerController {
    fn name(&self) -> &'static str {
        "TowerController"
    }
    fn alert_raised(&self, alert: &mut Alert, rule: &Rule) {
        TowerController::alert_raised(self, alert, rule)
    }
    fn alert_cleared(&self, alert: &Alert, rule: &Rule) {
        TowerController::alert_cleared(self, alert, rule)
    }
    fn alert_acked(&self, alert: &Alert) {
        TowerController::alert_acked(self, alert)
    }
    fn tick(&self) {
        TowerController::tick(self)
    }
}

/// All the site's towers behind one alert sink.
///
/// `default` is the main tower (the top-level `tower:` block); others come
/// from `towers:` and are picked per rule with `tower: <name>`.
pub struct TowerGroup {
    pub towers: Vec<TowerController>,
}

impl TowerGroup {
    pub fn new(towers: Vec<TowerController>) -> Result<Self, String> {
        if !towers.iter().any(|t| t.name == "default") {
            return Err("a 'default' tower is required".into());
        }
        Ok(TowerGroup { towers })
    }

    pub fn names(&self) -> Vec<String> {
        self.towers.iter().map(|t| t.name.clone()).collect()
    }

    pub fn get(&self, name: &str) -> Option<&TowerController> {
        self.towers.iter().find(|t| t.name == name)
    }

    pub fn test(&self, name: Option<&str>, seconds: f64) {
        for t in &self.towers {
            if name.is_none() || name == Some(t.name.as_str()) {
                t.test(seconds);
            }
        }
    }

    /// The main tower's lights (kept for older dashboards and scripts).
    pub fn state(&self) -> Value {
        self.get("default")
            .map(|t| t.state())
            .unwrap_or(Value::Null)
    }

    pub fn states(&self) -> Value {
        Value::Object(
            self.towers
                .iter()
                .map(|t| (t.name.clone(), t.state()))
                .collect(),
        )
    }

    pub fn close(&self) {
        for t in &self.towers {
            t.close();
        }
    }
}

impl Sink for TowerGroup {
    fn name(&self) -> &'static str {
        "TowerGroup"
    }
    fn alert_raised(&self, alert: &mut Alert, rule: &Rule) {
        for t in &self.towers {
            t.alert_raised(alert, rule);
        }
    }
    fn alert_cleared(&self, alert: &Alert, rule: &Rule) {
        for t in &self.towers {
            t.alert_cleared(alert, rule);
        }
    }
    fn alert_acked(&self, alert: &Alert) {
        for t in &self.towers {
            t.alert_acked(alert);
        }
    }
    fn tick(&self) {
        for t in &self.towers {
            t.tick();
        }
    }
}

/// Build the main `tower:` plus any named `towers:` from the config.
pub fn build_towers(cfg: &Value, clock: Clock) -> Result<TowerGroup, TowerError> {
    let mut specs: Vec<(String, Value)> = vec![("default".into(), config::section(cfg, "tower"))];
    match get(cfg, "towers") {
        None => {}
        Some(Value::Object(extra)) => {
            for (name, spec) in extra {
                if name == "default" {
                    return Err(TowerError::Config(
                        "'default' is the main tower; configure it under 'tower'".into(),
                    ));
                }
                if !tower_name_ok(name) {
                    return Err(TowerError::Config(format!(
                        "tower name {}: use letters, digits, '_' or '-' (up to 40)",
                        py_repr(name)
                    )));
                }
                let spec = match spec {
                    Value::Object(_) => spec.clone(),
                    Value::Null => Value::Object(Map::new()),
                    _ => {
                        return Err(TowerError::Config(format!(
                            "tower {}: settings must be a mapping",
                            py_repr(name)
                        )))
                    }
                };
                specs.push((name.clone(), spec));
            }
        }
        Some(_) => {
            return Err(TowerError::Config(
                "'towers' must map a tower name to its settings".into(),
            ))
        }
    }

    // Two towers on the same GPIO pin would fight over it.
    let mut used: Vec<(u32, String)> = vec![];
    for (name, spec) in &specs {
        if config::str_or(spec, "driver", "mock") == "gpio" {
            if let Some(Value::Object(pins)) = get(spec, "pins") {
                for (ch, pin) in pins {
                    let pin = parse_pin(pin).map_err(|e| {
                        TowerError::Config(format!("tower {}: {}", py_repr(name), e))
                    })?;
                    if let Some((_, other)) = used.iter().find(|(p, _)| *p == pin) {
                        return Err(TowerError::Config(format!(
                            "GPIO pin {} is used by tower {} and tower {}",
                            pin,
                            py_repr(other),
                            py_repr(name)
                        )));
                    }
                    used.push((pin, name.clone()));
                    if !CHANNELS.contains(&ch.as_str()) {
                        return Err(TowerError::Config(format!(
                            "tower {}: unknown channel {} (use {})",
                            py_repr(name),
                            py_repr(ch),
                            CHANNELS.join(", ")
                        )));
                    }
                }
            }
        }
    }

    let mut towers: Vec<TowerController> = vec![];
    for (name, spec) in &specs {
        let made = make_driver(name, spec).and_then(|d| {
            let buzz = config::f64_or(spec, "buzzer_seconds", 5.0).map_err(TowerError::Config)?;
            Ok((d, buzz))
        });
        match made {
            Ok((driver, buzz)) => {
                towers.push(TowerController::new(driver, buzz, clock.clone(), name))
            }
            Err(e) => {
                for t in &towers {
                    t.close();
                }
                return Err(e);
            }
        }
    }
    TowerGroup::new(towers).map_err(TowerError::Config)
}
