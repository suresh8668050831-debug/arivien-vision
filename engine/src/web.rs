//! Local web dashboard and JSON API (served on the box's LAN address).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use chrono::TimeZone;
use chrono_tz::Tz;
use log::warn;
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

use crate::config::{self, py_repr};
use crate::engine::Engine;
use crate::outputs::TowerGroup;
use crate::store::AlertStore;

/// Header every state-changing request must carry. Browsers will not let
/// another website add a custom header to a cross-site request without a CORS
/// preflight, which this server never approves, so a malicious page open on a
/// shop PC cannot silence alarms or click the relays.
pub const ACTION_HEADER: &str = "X-Arivien-Action";

pub const CSV_HEADER: [&str; 11] = [
    "id",
    "started",
    "ended",
    "duration_seconds",
    "acknowledged",
    "rule_id",
    "rule",
    "type",
    "severity",
    "camera",
    "message",
];

const DASHBOARD: &str = include_str!("../static/dashboard.html");

pub struct Web {
    pub engine: Arc<Engine>,
    pub tower: Arc<TowerGroup>,
    pub store: Arc<AlertStore>,
    page: String,
    user: String,
    password: String,
}

type Shared = Arc<Web>;

/// Make a value safe for a spreadsheet: text starting with = + - @ would run
/// as a formula in Excel, and a classification state or rule name in an alert
/// message must never do that.
pub fn cell(value: &Value) -> String {
    let text = match value {
        Value::Null => String::new(),
        other => config::text(other),
    };
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{}", text)
    } else {
        text
    }
}

pub fn when(ts: Option<f64>, tz: &Tz) -> String {
    match ts.and_then(|t| tz.timestamp_opt(t.floor() as i64, 0).single()) {
        Some(t) => t.format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
        None => String::new(),
    }
}

/// HTML-escape like Python's html.escape (quotes included).
pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// One CSV row the way Python's csv module writes it.
fn csv_row(out: &mut String, cells: &[String]) {
    let mut first = true;
    for c in cells {
        if !first {
            out.push(',');
        }
        first = false;
        if c.contains([',', '"', '\r', '\n']) {
            out.push('"');
            out.push_str(&c.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(c);
        }
    }
    out.push_str("\r\n");
}

fn detail(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({"detail": msg}))).into_response()
}

fn invalid(loc: &str, name: &str, msg: &str, input: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"detail": [{"type": "invalid", "loc": [loc, name], "msg": msg, "input": input}]})),
    )
        .into_response()
}

impl Web {
    pub fn new(
        engine: Arc<Engine>,
        tower: Arc<TowerGroup>,
        store: Arc<AlertStore>,
        frigate_ui_url: Option<&str>,
        site: &str,
        web_cfg: &Value,
    ) -> Self {
        // Only real web addresses may become the "Cameras & zones" link.
        let ui = frigate_ui_url
            .filter(|u| {
                let l = u.to_lowercase();
                l.starts_with("http://") || l.starts_with("https://")
            })
            .unwrap_or("");
        // Escape config values: they are inserted into HTML text and an attribute.
        let page = DASHBOARD
            .replace("{{SITE}}", &html_escape(site))
            .replace("{{FRIGATE_URL}}", &html_escape(ui));
        // Optional login. Without a password the dashboard is open to the LAN.
        let user = config::opt_str(web_cfg, "username")
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| "admin".into());
        let password = config::opt_str(web_cfg, "password").unwrap_or_default();
        if password.is_empty() {
            warn!(
                "the dashboard has NO password: anyone on this network can open it, silence alarms and download \
                 the alert log. Set DASHBOARD_PASSWORD in .env (scripts/setup.sh makes one)."
            );
        }
        Web {
            engine,
            tower,
            store,
            page,
            user,
            password,
        }
    }

    fn login(&self, headers: &HeaderMap) -> Result<(), Response> {
        if self.password.is_empty() {
            return Ok(());
        }
        let creds = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| {
                let (scheme, rest) = h.split_once(' ')?;
                if !scheme.eq_ignore_ascii_case("basic") {
                    return None;
                }
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(rest.trim())
                    .ok()?;
                let raw = String::from_utf8(raw).ok()?;
                let (u, p) = raw.split_once(':')?;
                Some((u.to_string(), p.to_string()))
            });
        let ok = match creds {
            Some((u, p)) => {
                bool::from(u.as_bytes().ct_eq(self.user.as_bytes()))
                    & bool::from(p.as_bytes().ct_eq(self.password.as_bytes()))
            }
            None => false,
        };
        if ok {
            return Ok(());
        }
        let mut r = detail(StatusCode::UNAUTHORIZED, "login required");
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Arivien\""),
        );
        Err(r)
    }

    fn action(headers: &HeaderMap) -> Result<(), Response> {
        if headers.get(ACTION_HEADER).and_then(|h| h.to_str().ok()) == Some("1") {
            return Ok(());
        }
        Err(detail(
            StatusCode::FORBIDDEN,
            &format!("missing {} header", ACTION_HEADER),
        ))
    }
}

fn float_param(q: &HashMap<String, String>, name: &str) -> Result<Option<f64>, Response> {
    match q.get(name) {
        None => Ok(None),
        Some(v) => match config::parse_float(v) {
            Some(f) if f.is_finite() => Ok(Some(f)),
            _ => Err(invalid("query", name, "Input should be a valid number", v)),
        },
    }
}

async fn index(State(w): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = w.login(&headers) {
        return r;
    }
    Html(w.page.clone()).into_response()
}

async fn health() -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn status(State(w): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = w.login(&headers) {
        return r;
    }
    let w2 = w.clone();
    let data = tokio::task::spawn_blocking(move || {
        let mut data = w2.engine.status();
        data["login"] = Value::Bool(!w2.password.is_empty());
        data["notify_waiting"] = Value::from(w2.engine.notify_waiting());
        data["tower"] = w2.tower.state();
        data["towers"] = w2.tower.states();
        data
    })
    .await
    .unwrap_or(Value::Null);
    Json(data).into_response()
}

async fn alerts(
    State(w): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = w.login(&headers) {
        return r;
    }
    let limit = match q.get("limit") {
        None => 100,
        Some(v) => match v.trim().parse::<i64>() {
            Ok(n) if (1..=1000).contains(&n) => n,
            Ok(_) => return invalid("query", "limit", "Input should be between 1 and 1000", v),
            Err(_) => return invalid("query", "limit", "Input should be a valid integer", v),
        },
    };
    let since = match float_param(&q, "since") {
        Ok(s) => s,
        Err(r) => return r,
    };
    let rows = tokio::task::spawn_blocking(move || w.store.recent(limit, since))
        .await
        .unwrap_or_default();
    Json(rows).into_response()
}

/// Audit trail: every alert with start, end, duration and acknowledgement.
async fn alerts_csv(
    State(w): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = w.login(&headers) {
        return r;
    }
    let (since, until) = match (float_param(&q, "since"), float_param(&q, "until")) {
        (Ok(s), Ok(u)) => (s, u),
        (Err(r), _) | (_, Err(r)) => return r,
    };
    let tz = w.engine.tz;
    let rows = tokio::task::spawn_blocking(move || w.store.export(since, until, 100_000))
        .await
        .unwrap_or_default();
    let mut out = String::from("\u{feff}"); // BOM: Excel opens Indian scripts correctly
    csv_row(
        &mut out,
        &CSV_HEADER.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    );
    for a in rows {
        let f = |k: &str| a.get(k).and_then(|v| v.as_f64());
        let duration = match (f("ended_at"), f("started_at")) {
            (Some(e), Some(s)) => format!("{}", (e - s).round() as i64),
            _ => String::new(),
        };
        let mut cells = vec![
            a.get("id").map(config::text).unwrap_or_default(),
            when(f("started_at"), &tz),
            when(f("ended_at"), &tz),
            duration,
            when(f("acked_at"), &tz),
        ];
        for k in [
            "rule_id",
            "rule_name",
            "rule_type",
            "severity",
            "camera",
            "message",
        ] {
            cells.push(cell(a.get(k).unwrap_or(&Value::Null)));
        }
        csv_row(&mut out, &cells);
    }
    let stamp = chrono::Utc::now().with_timezone(&tz).format("%Y%m%d-%H%M");
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"arivien-alerts-{}.csv\"", stamp),
            ),
        ],
        out,
    )
        .into_response()
}

async fn ack(State(w): State<Shared>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = w.login(&headers).and_then(|_| Web::action(&headers)) {
        return r;
    }
    let Ok(id) = id.trim().parse::<i64>() else {
        return invalid("path", "alert_id", "Input should be a valid integer", &id);
    };
    let n = tokio::task::spawn_blocking(move || w.engine.acknowledge(Some(id)))
        .await
        .unwrap_or(0);
    if n == 0 {
        return detail(
            StatusCode::NOT_FOUND,
            "no active, unacknowledged alert with that id",
        );
    }
    Json(json!({"acknowledged": 1})).into_response()
}

async fn ack_all(State(w): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = w.login(&headers).and_then(|_| Web::action(&headers)) {
        return r;
    }
    let n = tokio::task::spawn_blocking(move || w.engine.acknowledge(None))
        .await
        .unwrap_or(0);
    Json(json!({"acknowledged": n})).into_response()
}

async fn tower_test(
    State(w): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = w.login(&headers).and_then(|_| Web::action(&headers)) {
        return r;
    }
    let name = q.get("name").cloned();
    if let Some(n) = &name {
        if w.tower.get(n).is_none() {
            return detail(
                StatusCode::NOT_FOUND,
                &format!("no tower called {}", py_repr(n)),
            );
        }
    }
    let tower = w.tower.clone();
    let which = name.clone();
    std::thread::spawn(move || tower.test(which.as_deref(), 2.0));
    Json(json!({"testing": name.unwrap_or_else(|| "all".into())})).into_response()
}

async fn not_found() -> Response {
    detail(StatusCode::NOT_FOUND, "Not Found")
}

pub fn router(web: Web) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/healthz", get(health))
        .route("/api/status", get(status))
        .route("/api/alerts", get(alerts))
        .route("/api/alerts.csv", get(alerts_csv))
        .route("/api/alerts/{alert_id}/ack", post(ack))
        .route("/api/ack", post(ack_all))
        .route("/api/tower/test", post(tower_test))
        .fallback(not_found)
        .with_state(Arc::new(web))
}
