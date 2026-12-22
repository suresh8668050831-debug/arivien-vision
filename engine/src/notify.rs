//! Digital alerting: webhook, WhatsApp (Meta Cloud API) and ntfy push.
//!
//! Sends happen on background threads so a slow network never delays the
//! tower light. A per-rule cooldown stops a flapping rule from spamming phones.
//!
//! Every message is first written to an outbox table in the alert database,
//! then sent. If the internet or the receiving service is down, it stays there
//! and is retried until it is delivered (or is too old to matter), also across
//! a power cut or reboot. A message that arrives late says so.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use base64::Engine as _;
use chrono::TimeZone;
use chrono_tz::Tz;
use log::{error, info, warn};
use reqwest::blocking::{multipart, Client, Response};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::config::{self, get, py_repr, text};
use crate::engine::{now, Alert, Sink};
use crate::rules::{NotifyTo, Rule};
use crate::store::open_db;

pub fn fmt_time(ts: f64, tz: &Tz) -> String {
    match tz.timestamp_opt(ts.floor() as i64, 0).single() {
        Some(t) => t.format("%d %b %H:%M:%S").to_string(),
        None => String::new(),
    }
}

/// Why a send failed. A 4xx answer is permanent; anything else is retried.
#[derive(Debug)]
pub enum SendError {
    Status {
        code: u16,
        reason: String,
        url: String,
    },
    Other(String),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::Status { code, reason, url } => {
                let kind = if *code >= 500 {
                    "Server error"
                } else if *code >= 400 {
                    "Client error"
                } else {
                    "Unexpected answer"
                };
                write!(f, "{} '{} {}' for url '{}'", kind, code, reason, url)
            }
            SendError::Other(m) => f.write_str(m),
        }
    }
}

impl SendError {
    /// A 4xx answer (bad token, unknown number, wrong URL) will not fix itself
    /// by waiting; retrying it would only hold up the messages behind it.
    pub fn permanent(&self) -> bool {
        match self {
            SendError::Status { code, .. } => {
                (400..500).contains(code) && ![408, 425, 429].contains(code)
            }
            SendError::Other(_) => false,
        }
    }
}

fn transport(e: reqwest::Error) -> SendError {
    // reqwest's own text hides the cause ("error sending request"); add it.
    let mut msg = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        msg = format!("{}: {}", msg, s);
        src = s.source();
    }
    SendError::Other(msg)
}

fn check(r: Response) -> Result<Response, SendError> {
    let status = r.status();
    if status.is_success() {
        return Ok(r);
    }
    Err(SendError::Status {
        code: status.as_u16(),
        reason: status.canonical_reason().unwrap_or("").to_string(),
        url: r.url().to_string(),
    })
}

pub trait Channel: Send {
    /// `to` overrides the channel's configured recipients for one alert.
    fn send(
        &mut self,
        event: &str,
        alert: &Alert,
        text: &str,
        snapshot: Option<&[u8]>,
        to: Option<&Value>,
    ) -> Result<(), SendError>;
}

fn headers_of(v: Option<&Value>) -> Vec<(String, String)> {
    match v {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
        _ => vec![],
    }
}

pub struct WebhookChannel {
    url: String,
    headers: Vec<(String, String)>,
    include_snapshot: bool,
    http: Client,
}

impl WebhookChannel {
    pub fn new(cfg: &Value, http: Client) -> Self {
        WebhookChannel {
            url: config::str_or(cfg, "url", ""),
            headers: headers_of(get(cfg, "headers")),
            include_snapshot: config::bool_or(cfg, "include_snapshot", false),
            http,
        }
    }
}

impl Channel for WebhookChannel {
    fn send(
        &mut self,
        event: &str,
        alert: &Alert,
        text: &str,
        snapshot: Option<&[u8]>,
        _to: Option<&Value>,
    ) -> Result<(), SendError> {
        let mut body = json!({"event": event, "text": text, "alert": alert.to_value()});
        if self.include_snapshot {
            if let Some(s) = snapshot.filter(|s| !s.is_empty()) {
                body["snapshot_jpeg_base64"] =
                    Value::from(base64::engine::general_purpose::STANDARD.encode(s));
            }
        }
        let mut req = self.http.post(&self.url).json(&body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        check(req.send().map_err(transport)?).map(|_| ())
    }
}

/// Meta WhatsApp Business Cloud API.
///
/// mode "template" (default): sends an approved template whose body takes
///   three parameters: {{1}} rule name, {{2}} message, {{3}} time. Templates
///   are required for business-initiated messages outside a 24h window.
/// mode "text": sends the snapshot with a caption (or plain text). Only
///   delivered if the recipient messaged the business number in the last 24h.
pub struct WhatsAppChannel {
    base: String,
    token: String,
    to: Vec<String>,
    mode: String,
    template: String,
    language: String,
    http: Client,
    tz: Tz,
    retry_key: Option<(String, String, u64)>,
    retry_to: Vec<String>,
}

fn list_of(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(text).collect(),
        other => vec![text(other)],
    }
}

impl WhatsAppChannel {
    pub fn new(cfg: &Value, http: Client, tz: Tz) -> Self {
        let api_base = config::str_or(cfg, "api_base", "https://graph.facebook.com")
            .trim_end_matches('/')
            .to_string();
        WhatsAppChannel {
            base: format!(
                "{}/{}/{}",
                api_base,
                config::str_or(cfg, "api_version", "v21.0"),
                config::str_or(cfg, "phone_number_id", "")
            ),
            token: config::str_or(cfg, "token", ""),
            to: get(cfg, "to").map(list_of).unwrap_or_default(),
            mode: config::str_or(cfg, "mode", "template"),
            template: config::str_or(cfg, "template", "arivien_alert"),
            language: config::str_or(cfg, "language", "en"),
            http,
            tz,
            retry_key: None,
            retry_to: vec![],
        }
    }

    fn upload(&self, jpeg: &[u8]) -> Result<String, SendError> {
        let part = multipart::Part::bytes(jpeg.to_vec())
            .file_name("snapshot.jpg")
            .mime_str("image/jpeg")
            .map_err(transport)?;
        let form = multipart::Form::new()
            .text("messaging_product", "whatsapp")
            .text("type", "image/jpeg")
            .part("file", part);
        let r = self
            .http
            .post(format!("{}/media", self.base))
            .bearer_auth(&self.token)
            .multipart(form)
            .send()
            .map_err(transport)?;
        let body: Value = check(r)?.json().map_err(transport)?;
        body.get("id")
            .map(text)
            .ok_or_else(|| SendError::Other("WhatsApp media upload returned no id".into()))
    }
}

impl Channel for WhatsAppChannel {
    fn send(
        &mut self,
        event: &str,
        alert: &Alert,
        text: &str,
        snapshot: Option<&[u8]>,
        to: Option<&Value>,
    ) -> Result<(), SendError> {
        let msg: Value = if self.mode == "template" {
            let mut params = [
                alert.rule_name.clone(),
                alert.message.clone(),
                fmt_time(alert.started_at, &self.tz),
            ];
            if event == "cleared" {
                params[1] = format!("Resolved: {}", alert.message);
            }
            json!({
                "type": "template",
                "template": {
                    "name": self.template,
                    "language": {"code": self.language},
                    "components": [
                        {"type": "body", "parameters": params.iter().map(|p| json!({"type": "text", "text": p})).collect::<Vec<_>>()}
                    ],
                },
            })
        } else if let Some(s) = snapshot.filter(|s| !s.is_empty()) {
            json!({"type": "image", "image": {"id": self.upload(s)?, "caption": text}})
        } else {
            json!({"type": "text", "text": {"body": text}})
        };

        // On a retry of the same alert, send only to numbers that failed before.
        let key = (
            event.to_string(),
            alert.rule_id.clone(),
            alert.started_at.to_bits(),
        );
        let recipients = match to {
            Some(v) if config::truthy(v) => list_of(v),
            _ => self.to.clone(),
        };
        let targets = if self.retry_key.as_ref() == Some(&key) {
            self.retry_to.clone()
        } else {
            recipients
        };
        let mut temporary = vec![];
        for number in targets {
            let mut payload = json!({"messaging_product": "whatsapp", "to": number});
            for (k, v) in msg.as_object().unwrap() {
                payload[k] = v.clone();
            }
            let r = self
                .http
                .post(format!("{}/messages", self.base))
                .bearer_auth(&self.token)
                .json(&payload)
                .send()
                .map_err(transport)?;
            let code = r.status().as_u16();
            if code >= 400 {
                let body = r.text().unwrap_or_default();
                let body: String = body.chars().take(300).collect();
                error!("WhatsApp send to {} failed: {} {}", number, code, body);
                if code >= 500 || code == 429 {
                    temporary.push(number);
                }
            }
        }
        if !temporary.is_empty() {
            let n = temporary.len();
            self.retry_key = Some(key);
            self.retry_to = temporary;
            return Err(SendError::Other(format!(
                "WhatsApp temporarily failed for {} recipient(s)",
                n
            )));
        }
        self.retry_key = None;
        self.retry_to.clear();
        Ok(())
    }
}

/// Push notifications through ntfy (self-hosted or ntfy.sh).
pub struct NtfyChannel {
    server: String,
    url: String,
    token: Option<String>,
    click: Option<String>,
    http: Client,
}

impl NtfyChannel {
    pub fn new(cfg: &Value, http: Client) -> Self {
        let server = config::str_or(cfg, "server", "https://ntfy.sh")
            .trim_end_matches('/')
            .to_string();
        NtfyChannel {
            url: format!("{}/{}", server, config::str_or(cfg, "topic", "")),
            server,
            token: config::opt_str(cfg, "token").filter(|t| !t.is_empty()),
            click: config::opt_str(cfg, "click_url").filter(|t| !t.is_empty()),
            http,
        }
    }
}

impl Channel for NtfyChannel {
    fn send(
        &mut self,
        event: &str,
        alert: &Alert,
        text: &str,
        snapshot: Option<&[u8]>,
        to: Option<&Value>,
    ) -> Result<(), SendError> {
        let url = match to {
            Some(v) if config::truthy(v) => format!("{}/{}", self.server, config::text(v)),
            _ => self.url.clone(),
        };
        // Title, message and tags go in the URL query, not in HTTP headers:
        // headers must be plain ASCII, so an emoji or a Hindi/Telugu rule name
        // there makes every push fail. ntfy reads the same fields from the query.
        let priority = if event == "raised" {
            match alert.severity.as_str() {
                "critical" => "5",
                "warning" => "4",
                _ => "3",
            }
        } else {
            "2"
        };
        let mut params: Vec<(&str, String)> = vec![
            ("title", format!("Arivien: {}", alert.rule_name)),
            ("priority", priority.into()),
            (
                "tags",
                if event == "raised" {
                    "rotating_light"
                } else {
                    "white_check_mark"
                }
                .into(),
            ),
        ];
        if let Some(c) = &self.click {
            params.push(("click", c.clone()));
        }
        let req = match snapshot.filter(|s| !s.is_empty()) {
            Some(s) if event == "raised" => {
                params.push(("filename", "snapshot.jpg".into()));
                params.push(("message", text.into()));
                self.http.put(&url).query(&params).body(s.to_vec())
            }
            _ => self
                .http
                .post(&url)
                .query(&params)
                .body(text.as_bytes().to_vec()),
        };
        let req = match &self.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        };
        check(req.send().map_err(transport)?).map(|_| ())
    }
}

// ---------------------------------------------------------------- outbox

const OUTBOX_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel TEXT NOT NULL,
    event TEXT NOT NULL,
    alert TEXT NOT NULL,
    text TEXT NOT NULL,
    recipients TEXT,
    snapshot BLOB,
    created_at REAL NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS outbox_channel ON outbox(channel, id);
";
pub const MAX_SNAPSHOT_BYTES: usize = 3_000_000;
pub const MAX_WAITING_PER_CHANNEL: i64 = 2000;
/// Seconds: later than this, the message says it was delayed.
pub const LATE_AFTER: f64 = 120.0;

pub fn ago(seconds: f64) -> String {
    let s = seconds.trunc() as i64;
    if s < 3600 {
        return format!("{} min", s.div_euclid(60));
    }
    format!("{} h {} min", s / 3600, s % 3600 / 60)
}

#[derive(Debug, Clone)]
pub struct OutboxMessage {
    pub id: i64,
    pub channel: String,
    pub event: String,
    pub alert: String,
    pub text: String,
    pub recipients: Option<String>,
    pub snapshot: Option<Vec<u8>>,
    pub created_at: f64,
    pub attempts: i64,
    pub next_at: f64,
}

/// Messages waiting to be sent, one queue per channel, kept in SQLite.
pub struct Outbox {
    db: Mutex<Connection>,
}

impl Outbox {
    pub fn open(path: Option<&str>) -> Result<Self, String> {
        let db = open_db(path.unwrap_or(":memory:"))?;
        db.execute_batch(OUTBOX_SCHEMA).map_err(|e| e.to_string())?;
        Ok(Outbox { db: Mutex::new(db) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &self,
        channel: &str,
        event: &str,
        alert: &Alert,
        text: &str,
        to: Option<&Value>,
        snapshot: Option<&[u8]>,
        now: f64,
    ) -> rusqlite::Result<()> {
        let snapshot = snapshot.filter(|s| s.len() <= MAX_SNAPSHOT_BYTES);
        let mut db = self.lock();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO outbox (channel, event, alert, text, recipients, snapshot, created_at, next_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                channel,
                event,
                serde_json::to_string(alert).unwrap(),
                text,
                to.filter(|v| config::truthy(v)).map(|v| v.to_string()),
                snapshot,
                now,
                now
            ],
        )?;
        let waiting: i64 = tx.query_row(
            "SELECT COUNT(*) FROM outbox WHERE channel = ?",
            [channel],
            |r| r.get(0),
        )?;
        if waiting > MAX_WAITING_PER_CHANNEL {
            tx.execute(
                "DELETE FROM outbox WHERE id IN (SELECT id FROM outbox WHERE channel = ? ORDER BY id LIMIT ?)",
                rusqlite::params![channel, waiting - MAX_WAITING_PER_CHANNEL],
            )?;
            error!(
                "{}: more than {} messages waiting; dropped the oldest",
                channel, MAX_WAITING_PER_CHANNEL
            );
        }
        tx.commit()
    }

    /// Oldest waiting message: messages go out in the order they happened.
    pub fn first(&self, channel: &str) -> rusqlite::Result<Option<OutboxMessage>> {
        self.lock()
            .query_row(
                "SELECT id, channel, event, alert, text, recipients, snapshot, created_at, attempts, next_at \
                 FROM outbox WHERE channel = ? ORDER BY id LIMIT 1",
                [channel],
                |r| {
                    Ok(OutboxMessage {
                        id: r.get(0)?,
                        channel: r.get(1)?,
                        event: r.get(2)?,
                        alert: r.get(3)?,
                        text: r.get(4)?,
                        recipients: r.get(5)?,
                        snapshot: r.get(6)?,
                        created_at: r.get(7)?,
                        attempts: r.get(8)?,
                        next_at: r.get(9)?,
                    })
                },
            )
            .optional()
    }

    pub fn done(&self, id: i64) {
        if let Err(e) = self.lock().execute("DELETE FROM outbox WHERE id = ?", [id]) {
            error!("could not remove message {} from the outbox: {}", id, e);
        }
    }

    pub fn retry(&self, id: i64, attempts: i64, next_at: f64) {
        if let Err(e) = self.lock().execute(
            "UPDATE outbox SET attempts = ?, next_at = ? WHERE id = ?",
            rusqlite::params![attempts, next_at, id],
        ) {
            error!("could not reschedule message {} in the outbox: {}", id, e);
        }
    }

    pub fn waiting(&self, channel: Option<&str>) -> i64 {
        let db = self.lock();
        let r = match channel {
            None => db.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0)),
            Some(c) => db.query_row("SELECT COUNT(*) FROM outbox WHERE channel = ?", [c], |r| {
                r.get(0)
            }),
        };
        r.unwrap_or(0)
    }

    pub fn forget_channels_except(&self, names: &HashSet<String>) {
        let db = self.lock();
        let rows: Vec<(String, i64)> =
            match db.prepare("SELECT channel, COUNT(*) FROM outbox GROUP BY channel") {
                Ok(mut s) => s
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .and_then(|rows| rows.collect())
                    .unwrap_or_default(),
                Err(_) => vec![],
            };
        for (channel, n) in rows {
            if !names.contains(&channel) {
                warn!(
                    "dropping {} waiting {} message(s): that channel is no longer set up",
                    n, channel
                );
                let _ = db.execute("DELETE FROM outbox WHERE channel = ?", [&channel]);
            }
        }
    }
}

// ---------------------------------------------------------------- notifier

/// A level-triggered wake-up flag with a timed wait (threading.Event).
pub struct Event {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl Event {
    pub fn new() -> Self {
        Event {
            flag: Mutex::new(false),
            cv: Condvar::new(),
        }
    }
    pub fn set(&self) {
        *self.flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.cv.notify_all();
    }
    pub fn clear(&self) {
        *self.flag.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }
    pub fn wait(&self, seconds: f64) -> bool {
        let g = self.flag.lock().unwrap_or_else(|e| e.into_inner());
        let (g, _) = self
            .cv
            .wait_timeout_while(g, Duration::from_secs_f64(seconds.max(0.0)), |set| !*set)
            .unwrap_or_else(|e| e.into_inner());
        *g
    }
}

impl Default for Event {
    fn default() -> Self {
        Self::new()
    }
}

type SharedChannel = Arc<Mutex<Box<dyn Channel>>>;

struct Job {
    event: &'static str,
    alert: Alert,
    channels: Option<Vec<String>>,
    to: NotifyTo,
}

pub struct NotifierInner {
    pub http: Client,
    pub tz: Tz,
    pub site: String,
    pub frigate_url: Option<String>,
    pub cooldown: f64,
    pub notify_on_clear: bool,
    pub attach_snapshot: bool,
    pub channels: Vec<(String, SharedChannel)>,
    pub retry_delays: Vec<f64>,
    pub give_up_after: f64,
    pub outbox: Outbox,
    last_sent: Mutex<HashMap<String, f64>>,
    /// (rule_id, started_at) of alerts whose "raised" message was skipped
    suppressed: Mutex<HashSet<(String, u64)>>,
    workers: Mutex<HashMap<String, Arc<Event>>>,
}

/// Alert sink that fans alerts out to the configured channels.
pub struct Notifier {
    pub inner: Arc<NotifierInner>,
    q: SyncSender<Job>,
}

pub fn http_client(timeout: f64) -> Client {
    Client::builder()
        .timeout(Duration::from_secs_f64(timeout))
        .redirect(reqwest::redirect::Policy::none())
        .http1_title_case_headers()
        .user_agent(concat!("arivien-engine/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("HTTP client")
}

/// Python-style list text: ['webhook', 'ntfy'].
fn list_repr(names: &[String]) -> String {
    format!(
        "[{}]",
        names
            .iter()
            .map(|n| py_repr(n))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

impl Notifier {
    /// A notifier with the channels from `cfg`. Extra channels (tests) can
    /// be passed in `extra`.
    pub fn new(
        cfg: &Value,
        frigate_url: Option<&str>,
        tz: Tz,
        site: &str,
        db_path: Option<&str>,
    ) -> Result<Self, String> {
        Self::with_channels(cfg, frigate_url, tz, site, db_path, None)
    }

    pub fn with_channels(
        cfg: &Value,
        frigate_url: Option<&str>,
        tz: Tz,
        site: &str,
        db_path: Option<&str>,
        channels: Option<Vec<(String, Box<dyn Channel>)>>,
    ) -> Result<Self, String> {
        let http = http_client(15.0);
        let mut chans: Vec<(String, SharedChannel)> = vec![];
        match channels {
            Some(list) => {
                for (n, c) in list {
                    chans.push((n, Arc::new(Mutex::new(c))));
                }
            }
            None => {
                let webhook = config::section(cfg, "webhook");
                if get(&webhook, "url").map(config::truthy).unwrap_or(false) {
                    chans.push((
                        "webhook".into(),
                        Arc::new(Mutex::new(Box::new(WebhookChannel::new(
                            &webhook,
                            http.clone(),
                        )))),
                    ));
                }
                let wa = config::section(cfg, "whatsapp");
                if ["phone_number_id", "token", "to"]
                    .iter()
                    .all(|k| get(&wa, k).map(config::truthy).unwrap_or(false))
                {
                    chans.push((
                        "whatsapp".into(),
                        Arc::new(Mutex::new(Box::new(WhatsAppChannel::new(
                            &wa,
                            http.clone(),
                            tz,
                        )))),
                    ));
                }
                let ntfy = config::section(cfg, "ntfy");
                if get(&ntfy, "topic").map(config::truthy).unwrap_or(false) {
                    chans.push((
                        "ntfy".into(),
                        Arc::new(Mutex::new(Box::new(NtfyChannel::new(&ntfy, http.clone())))),
                    ));
                }
            }
        }
        // Seconds to wait before each retry when a channel fails (network
        // blip, router reboot, server restarting). After the list runs out the
        // last delay repeats, until the message is `give_up_after_seconds` old.
        let mut retry_delays = match get(cfg, "retry_delays") {
            Some(Value::Array(a)) => a
                .iter()
                .map(config::to_f64)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("'retry_delays': {}", e))?,
            Some(other) => {
                vec![config::to_f64(other).map_err(|e| format!("'retry_delays': {}", e))?]
            }
            None => vec![2.0, 5.0, 15.0, 30.0, 60.0],
        };
        if retry_delays.is_empty() {
            retry_delays = vec![60.0];
        }
        let inner = Arc::new(NotifierInner {
            http,
            tz,
            site: site.into(),
            frigate_url: frigate_url
                .filter(|u| !u.is_empty())
                .map(|u| u.trim_end_matches('/').to_string()),
            cooldown: config::f64_or(cfg, "cooldown_seconds", 300.0)?,
            notify_on_clear: config::bool_or(cfg, "notify_on_clear", true),
            attach_snapshot: config::bool_or(cfg, "attach_snapshot", true),
            channels: chans,
            retry_delays,
            give_up_after: config::f64_or(cfg, "give_up_after_seconds", 24.0 * 3600.0)?,
            outbox: Outbox::open(db_path)?,
            last_sent: Mutex::new(HashMap::new()),
            suppressed: Mutex::new(HashSet::new()),
            workers: Mutex::new(HashMap::new()),
        });
        let (tx, rx) = sync_channel::<Job>(100);
        let worker = inner.clone();
        std::thread::Builder::new()
            .name("notifier".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    worker.prepare(job);
                }
            })
            .map_err(|e| e.to_string())?;
        let names: Vec<String> = inner.channels.iter().map(|(n, _)| n.clone()).collect();
        info!(
            "notification channels: {}",
            if names.is_empty() {
                "none".into()
            } else {
                list_repr(&names)
            }
        );
        // Messages left from before a reboot or power cut go out now.
        inner
            .outbox
            .forget_channels_except(&names.iter().cloned().collect());
        for (name, ch) in &inner.channels {
            let left = inner.outbox.waiting(Some(name));
            if left > 0 {
                info!(
                    "{}: {} message(s) from before the restart still to send",
                    name, left
                );
                NotifierInner::wake(&inner, name, ch);
            }
        }
        Ok(Notifier { inner, q: tx })
    }

    /// Start (or nudge) the sender for one channel, e.g. after adding to its outbox.
    pub fn wake_channel(&self, name: &str) {
        if let Some((n, ch)) = self.inner.channels.iter().find(|(n, _)| n == name) {
            NotifierInner::wake(&self.inner, n, ch);
        }
    }

    pub fn outbox(&self) -> &Outbox {
        &self.inner.outbox
    }

    pub fn channel_names(&self) -> Vec<String> {
        self.inner.channels.iter().map(|(n, _)| n.clone()).collect()
    }

    fn enqueue(&self, event: &'static str, alert: &Alert, rule: &Rule) {
        // Which channels and recipients this rule's alerts go to: e.g. line
        // alerts to the shift supervisors, after-hours entry to the owner.
        let job = Job {
            event,
            alert: alert.clone(),
            channels: rule.notify_channels.clone(),
            to: rule.notify_to.clone(),
        };
        match self.q.try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                error!(
                    "notification queue full; dropping {} for {}",
                    event, alert.rule_id
                )
            }
        }
    }
}

impl NotifierInner {
    pub fn text(&self, event: &str, alert: &Alert) -> String {
        let when = fmt_time(alert.started_at, &self.tz);
        if event == "raised" {
            return format!(
                "🚨 {}: {}\n{}\nSince {}",
                self.site, alert.rule_name, alert.message, when
            );
        }
        let dur = alert.ended_at.unwrap_or_else(now) - alert.started_at;
        format!(
            "✅ {}: {} resolved after {}m {}s",
            self.site,
            alert.rule_name,
            (dur / 60.0).floor() as i64,
            dur.rem_euclid(60.0).floor() as i64
        )
    }

    fn snapshot(&self, camera: Option<&str>) -> Option<Vec<u8>> {
        let (url, camera) = match (&self.frigate_url, camera) {
            (Some(u), Some(c)) if self.attach_snapshot && !c.is_empty() => (u, c),
            _ => return None,
        };
        let r = self
            .http
            .get(format!("{}/api/{}/latest.jpg", url, camera))
            .query(&[("height", "720")])
            .send()
            .map_err(transport)
            .and_then(check)
            .and_then(|r| r.bytes().map_err(transport));
        match r {
            Ok(b) => Some(b.to_vec()),
            Err(e) => {
                warn!("could not fetch snapshot for {}: {}", camera, e);
                None
            }
        }
    }

    /// Prepare each alert once, then put it in every channel's outbox.
    ///
    /// Each channel has its own thread, so one slow or hung service (a
    /// WhatsApp outage, an unreachable webhook) can never delay alerts on the
    /// other channels or later alerts on fast channels.
    fn prepare(self: &Arc<Self>, job: Job) {
        let channels: Vec<&(String, SharedChannel)> = self
            .channels
            .iter()
            .filter(|(n, _)| job.channels.as_ref().map(|w| w.contains(n)).unwrap_or(true))
            .collect();
        if channels.is_empty() {
            warn!(
                "no configured channel for {} (rule asks for {})",
                job.alert.rule_id,
                job.channels
                    .as_ref()
                    .map(|c| list_repr(c))
                    .unwrap_or_else(|| "None".into())
            );
            return;
        }
        let text = self.text(job.event, &job.alert);
        let snapshot = if job.event == "raised" {
            self.snapshot(job.alert.camera.as_deref())
        } else {
            None
        };
        let now = now();
        for (name, ch) in channels {
            let to = job.to.for_channel(name);
            if let Err(e) = self.outbox.add(
                name,
                job.event,
                &job.alert,
                &text,
                to.as_ref(),
                snapshot.as_deref(),
                now,
            ) {
                error!(
                    "could not prepare notification for {}: {}",
                    job.alert.rule_id, e
                );
                continue;
            }
            Self::wake(self, name, ch);
        }
    }

    fn wake(this: &Arc<Self>, name: &str, ch: &SharedChannel) {
        let mut workers = this.workers.lock().unwrap_or_else(|e| e.into_inner());
        let ev = match workers.get(name) {
            Some(ev) => ev.clone(),
            None => {
                let ev = Arc::new(Event::new());
                workers.insert(name.into(), ev.clone());
                let (me, n, c, e) = (this.clone(), name.to_string(), ch.clone(), ev.clone());
                let _ = std::thread::Builder::new()
                    .name(format!("notify-{}", name))
                    .spawn(move || me.channel_worker(&n, &c, &e));
                ev
            }
        };
        ev.set();
    }

    fn channel_worker(&self, name: &str, ch: &SharedChannel, ev: &Event) {
        loop {
            ev.clear();
            let msg = match self.outbox.first(name) {
                Ok(m) => m,
                Err(e) => {
                    error!("{}: could not read the outbox: {}", name, e);
                    ev.wait(5.0);
                    continue;
                }
            };
            let Some(msg) = msg else {
                ev.wait(5.0);
                continue;
            };
            let wait = msg.next_at - now();
            if wait > 0.0 {
                ev.wait(wait.min(5.0));
                continue;
            }
            self.attempt(name, ch, &msg);
        }
    }

    pub fn attempt(&self, name: &str, ch: &SharedChannel, msg: &OutboxMessage) {
        let alert: Alert = match serde_json::from_str(&msg.alert) {
            Ok(a) => a,
            Err(e) => {
                error!(
                    "{}: unreadable message {} in the outbox ({}); dropped",
                    name, msg.id, e
                );
                self.outbox.done(msg.id);
                return;
            }
        };
        let to: Option<Value> = msg
            .recipients
            .as_deref()
            .and_then(|r| serde_json::from_str(r).ok());
        let now = now();
        let age = now - msg.created_at;
        let mut text = msg.text.clone();
        if age > LATE_AFTER {
            text = format!(
                "⏱ Sent {} late: the connection was down.\n{}",
                ago(age),
                text
            );
        }
        let attempts = msg.attempts + 1;
        let result = ch.lock().unwrap_or_else(|e| e.into_inner()).send(
            &msg.event,
            &alert,
            &text,
            msg.snapshot.as_deref(),
            to.as_ref(),
        );
        if let Err(e) = result {
            if e.permanent() {
                error!(
                    "{} notification for {} refused ({}); not retrying",
                    name, alert.rule_id, e
                );
                self.outbox.done(msg.id);
            } else if age >= self.give_up_after {
                error!(
                    "{} notification for {} given up after {} attempts over {}",
                    name,
                    alert.rule_id,
                    attempts,
                    ago(age)
                );
                self.outbox.done(msg.id);
            } else {
                let delay =
                    self.retry_delays[((attempts - 1) as usize).min(self.retry_delays.len() - 1)];
                error!(
                    "{} notification failed (attempt {}): {}; retrying in {:.0} s",
                    name, attempts, e, delay
                );
                self.outbox.retry(msg.id, attempts, now + delay);
            }
            return;
        }
        self.outbox.done(msg.id);
        if attempts > 1 {
            info!(
                "{} notification delivered on retry {}{}",
                name,
                attempts - 1,
                if age > LATE_AFTER {
                    format!(" ({} late)", ago(age))
                } else {
                    String::new()
                }
            );
        }
    }
}

impl Sink for Notifier {
    fn name(&self) -> &'static str {
        "Notifier"
    }

    fn alert_raised(&self, alert: &mut Alert, rule: &Rule) {
        if !rule.notify || self.inner.channels.is_empty() {
            return;
        }
        let t = now();
        let mut last = self
            .inner
            .last_sent
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if t - last.get(&rule.id).copied().unwrap_or(0.0) < self.inner.cooldown {
            info!("notification for {} suppressed (cooldown)", rule.id);
            self.inner
                .suppressed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((alert.rule_id.clone(), alert.started_at.to_bits()));
            return;
        }
        last.insert(rule.id.clone(), t);
        drop(last);
        self.enqueue("raised", alert, rule);
    }

    fn alert_cleared(&self, alert: &Alert, rule: &Rule) {
        if !rule.notify || self.inner.channels.is_empty() || !self.inner.notify_on_clear {
            return;
        }
        let key = (alert.rule_id.clone(), alert.started_at.to_bits());
        // never told anyone it started
        if self
            .inner
            .suppressed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key)
        {
            return;
        }
        self.enqueue("cleared", alert, rule);
    }

    /// Messages not delivered yet (shown on the dashboard).
    fn waiting(&self) -> Option<i64> {
        Some(self.inner.outbox.waiting(None))
    }
}
