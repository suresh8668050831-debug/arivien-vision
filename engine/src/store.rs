//! SQLite alert log, so history survives restarts and can be exported.

use std::sync::Mutex;
use std::time::Duration;

use log::error;
use rusqlite::{params_from_iter, types::Value as Sql, Connection};
use serde_json::{Map, Value};

use crate::engine::{Alert, Sink};
use crate::rules::Rule;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS alerts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    rule_id TEXT NOT NULL,
    rule_name TEXT NOT NULL,
    rule_type TEXT NOT NULL,
    severity TEXT NOT NULL,
    camera TEXT,
    message TEXT NOT NULL,
    started_at REAL NOT NULL,
    ended_at REAL,
    acked_at REAL
);
CREATE INDEX IF NOT EXISTS alerts_started ON alerts(started_at);
";

pub const COLUMNS: [&str; 10] = [
    "id",
    "rule_id",
    "rule_name",
    "rule_type",
    "severity",
    "camera",
    "message",
    "started_at",
    "ended_at",
    "acked_at",
];

/// Open an SQLite file, creating its folder first.
pub fn open_db(path: &str) -> Result<Connection, String> {
    if path != ":memory:" && !path.is_empty() {
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {}", parent.display(), e))?;
            }
        }
    }
    let db = if path.is_empty() || path == ":memory:" {
        Connection::open_in_memory()
    } else {
        Connection::open(path)
    }
    .map_err(|e| format!("{}: {}", path, e))?;
    db.busy_timeout(Duration::from_secs(10))
        .map_err(|e| format!("{}: {}", path, e))?;
    Ok(db)
}

/// Alert sink that persists every alert and its resolution.
pub struct AlertStore {
    db: Mutex<Connection>,
}

fn sql_to_json(v: Sql) -> Value {
    match v {
        Sql::Null => Value::Null,
        Sql::Integer(i) => Value::from(i),
        Sql::Real(f) => Value::from(f),
        Sql::Text(t) => Value::from(t),
        Sql::Blob(b) => Value::from(String::from_utf8_lossy(&b).into_owned()),
    }
}

impl AlertStore {
    pub fn open(path: &str) -> Result<Self, String> {
        let db = open_db(path)?;
        db.execute_batch(SCHEMA)
            .map_err(|e| format!("{}: {}", path, e))?;
        // Alerts left open by a crash or restart can't be trusted any more.
        db.execute(
            "UPDATE alerts SET ended_at = started_at WHERE ended_at IS NULL",
            [],
        )
        .map_err(|e| format!("{}: {}", path, e))?;
        Ok(AlertStore { db: Mutex::new(db) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, alert: &Alert) {
        let Some(id) = alert.id else { return };
        if let Err(e) = self.lock().execute(
            "UPDATE alerts SET ended_at = ?, acked_at = ? WHERE id = ?",
            rusqlite::params![alert.ended_at, alert.acked_at, id],
        ) {
            error!("could not update alert {} in the alert log: {}", id, e);
        }
    }

    fn query(&self, sql: &str, args: Vec<Sql>) -> Vec<Map<String, Value>> {
        let db = self.lock();
        let run = || -> rusqlite::Result<Vec<Map<String, Value>>> {
            let mut stmt = db.prepare(sql)?;
            let rows = stmt.query_map(params_from_iter(args.iter()), |row| {
                let mut m = Map::new();
                for (i, c) in COLUMNS.iter().enumerate() {
                    m.insert(c.to_string(), sql_to_json(row.get::<_, Sql>(i)?));
                }
                Ok(m)
            })?;
            rows.collect()
        };
        run().unwrap_or_else(|e| {
            error!("could not read the alert log: {}", e);
            vec![]
        })
    }

    pub fn recent(&self, limit: i64, since: Option<f64>) -> Vec<Map<String, Value>> {
        let mut sql = format!("SELECT {} FROM alerts", COLUMNS.join(", "));
        let mut args = vec![];
        if let Some(s) = since {
            sql += " WHERE started_at >= ?";
            args.push(Sql::Real(s));
        }
        sql += " ORDER BY started_at DESC LIMIT ?";
        args.push(Sql::Integer(limit));
        self.query(&sql, args)
    }

    /// Alerts in time order for the audit log (oldest first).
    pub fn export(
        &self,
        since: Option<f64>,
        until: Option<f64>,
        limit: i64,
    ) -> Vec<Map<String, Value>> {
        let mut sql = format!("SELECT {} FROM alerts WHERE 1=1", COLUMNS.join(", "));
        let mut args = vec![];
        if let Some(s) = since {
            sql += " AND started_at >= ?";
            args.push(Sql::Real(s));
        }
        if let Some(u) = until {
            sql += " AND started_at < ?";
            args.push(Sql::Real(u));
        }
        sql += " ORDER BY started_at ASC, id ASC LIMIT ?";
        args.push(Sql::Integer(limit));
        self.query(&sql, args)
    }
}

impl Sink for AlertStore {
    fn name(&self) -> &'static str {
        "AlertStore"
    }

    fn alert_raised(&self, alert: &mut Alert, _rule: &Rule) {
        let db = self.lock();
        match db.execute(
            "INSERT INTO alerts (rule_id, rule_name, rule_type, severity, camera, message, started_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                alert.rule_id,
                alert.rule_name,
                alert.rule_type,
                alert.severity,
                alert.camera,
                alert.message,
                alert.started_at
            ],
        ) {
            Ok(_) => alert.id = Some(db.last_insert_rowid()),
            Err(e) => error!("alert_raised failed in AlertStore: {}", e),
        }
    }

    fn alert_cleared(&self, alert: &Alert, _rule: &Rule) {
        self.update(alert);
    }

    fn alert_acked(&self, alert: &Alert) {
        self.update(alert);
    }
}
