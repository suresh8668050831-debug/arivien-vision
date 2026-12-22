//! Load arivien.yml. `${VAR}` and `${VAR:-default}` are expanded from the
//! environment so secrets (WhatsApp token, MQTT password) stay out of the file.
//!
//! The config is kept as a JSON value tree, and the helpers below read it the
//! way the original engine did: numbers may be written as numbers or text,
//! and `yes` / `no` / `on` / `off` work as true and false.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

pub type Cfg = Value;

#[derive(Debug)]
pub enum LoadError {
    NotFound(String),
    Yaml(String),
    Io(String),
    Shape(String),
}

fn env_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}").unwrap())
}

/// Replace `${VAR}` / `${VAR:-default}` in every string of the tree.
pub fn expand(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(expand_str(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(expand).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, expand(v))).collect()),
        other => other,
    }
}

pub fn expand_str(s: &str) -> String {
    env_re()
        .replace_all(s, |c: &regex::Captures| {
            std::env::var(&c[1])
                .ok()
                .unwrap_or_else(|| c.get(2).map(|m| m.as_str().to_string()).unwrap_or_default())
        })
        .into_owned()
}

/// YAML tree -> JSON tree. Map keys become text (`1:` is the key "1").
pub fn yaml_to_json(v: serde_yaml::Value) -> Value {
    use serde_yaml::Value as Y;
    match v {
        Y::Null => Value::Null,
        Y::Bool(b) => Value::Bool(b),
        Y::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            }
        }
        Y::String(s) => Value::String(s),
        Y::Sequence(items) => Value::Array(items.into_iter().map(yaml_to_json).collect()),
        Y::Mapping(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                out.insert(key_text(&k), yaml_to_json(v));
            }
            Value::Object(out)
        }
        Y::Tagged(t) => yaml_to_json(t.value),
    }
}

fn key_text(k: &serde_yaml::Value) -> String {
    use serde_yaml::Value as Y;
    match k {
        Y::String(s) => s.clone(),
        Y::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Y::Number(n) => n.to_string(),
        Y::Null => "None".into(),
        other => serde_yaml::to_string(other)
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

pub fn parse(text: &str) -> Result<Cfg, LoadError> {
    let y: serde_yaml::Value = if text.trim().is_empty() {
        serde_yaml::Value::Null
    } else {
        serde_yaml::from_str(text).map_err(|e| LoadError::Yaml(e.to_string()))?
    };
    let mut cfg = match yaml_to_json(y) {
        Value::Null => Value::Object(Map::new()),
        v @ Value::Object(_) => v,
        _ => {
            return Err(LoadError::Shape(
                "the file must be a list of settings (name: value), not a single value or list"
                    .into(),
            ))
        }
    };
    cfg = expand(cfg);
    let map = cfg.as_object_mut().unwrap();
    if !map.contains_key("mqtt") {
        map.insert("mqtt".into(), Value::Object(Map::new()));
    }
    if !map.contains_key("rules") {
        map.insert("rules".into(), Value::Array(vec![]));
    }
    Ok(cfg)
}

pub fn load(path: &str) -> Result<Cfg, LoadError> {
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(LoadError::NotFound(path.to_string()))
        }
        Err(e) => return Err(LoadError::Io(format!("{}: {}", path, e))),
    };
    parse(&text)
}

// ---------------------------------------------------------------- readers

/// `cfg.get(key)`; a key written with no value counts as missing.
pub fn get<'a>(cfg: &'a Value, key: &str) -> Option<&'a Value> {
    cfg.get(key).filter(|v| !v.is_null())
}

/// A sub-section, or an empty one.
pub fn section(cfg: &Value, key: &str) -> Value {
    match get(cfg, key) {
        Some(v @ Value::Object(_)) => v.clone(),
        _ => Value::Object(Map::new()),
    }
}

/// Python-style truthiness, with YAML 1.1 words for true and false.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "" | "no" | "off" | "false"
        ),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

pub fn bool_or(cfg: &Value, key: &str, default: bool) -> bool {
    get(cfg, key).map(truthy).unwrap_or(default)
}

pub fn to_f64(v: &Value) -> Result<f64, String> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| "number out of range".to_string()),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => parse_float(s)
            .ok_or_else(|| format!("could not convert string to float: {}", py_repr(s))),
        other => Err(format!("expected a number, got {}", short(other))),
    }
}

pub fn to_i64(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else {
                n.as_f64()
                    .map(|f| f.trunc() as i64)
                    .ok_or_else(|| "number out of range".to_string())
            }
        }
        Value::Bool(b) => Ok(*b as i64),
        Value::String(s) => s
            .trim()
            .replace('_', "")
            .parse::<i64>()
            .map_err(|_| format!("invalid literal for int() with base 10: {}", py_repr(s))),
        other => Err(format!("expected a whole number, got {}", short(other))),
    }
}

pub fn f64_or(cfg: &Value, key: &str, default: f64) -> Result<f64, String> {
    match get(cfg, key) {
        None => Ok(default),
        Some(v) => to_f64(v).map_err(|e| format!("'{}': {}", key, e)),
    }
}

pub fn i64_or(cfg: &Value, key: &str, default: i64) -> Result<i64, String> {
    match get(cfg, key) {
        None => Ok(default),
        Some(v) => to_i64(v).map_err(|e| format!("'{}': {}", key, e)),
    }
}

/// `str(value)` as Python would print it.
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::Number(n) => {
            if n.is_f64() {
                let f = n.as_f64().unwrap();
                if f.fract() == 0.0 && f.abs() < 1e16 {
                    format!("{:.1}", f)
                } else {
                    f.to_string()
                }
            } else {
                n.to_string()
            }
        }
        other => other.to_string(),
    }
}

pub fn str_or(cfg: &Value, key: &str, default: &str) -> String {
    get(cfg, key)
        .map(text)
        .unwrap_or_else(|| default.to_string())
}

pub fn opt_str(cfg: &Value, key: &str) -> Option<String> {
    get(cfg, key).map(text)
}

/// Python's float(): surrounding blanks, `inf`, `nan`, `1e3`, `1_000`.
pub fn parse_float(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let cleaned: String;
    let t = if t.contains('_') {
        cleaned = t.replace('_', "");
        cleaned.as_str()
    } else {
        t
    };
    let lower = t.to_ascii_lowercase();
    match lower.trim_start_matches(['+', '-']) {
        "inf" | "infinity" | "nan" => {}
        body if body
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == 'e' || c == '+' || c == '-') => {}
        _ => return None,
    }
    lower.parse::<f64>().ok()
}

/// Python's repr() of a string: single quotes unless the text has some.
pub fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// repr() of any config value (None, numbers, text).
pub fn value_repr(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".into(),
        Some(Value::String(s)) => py_repr(s),
        Some(other) => text(other),
    }
}

fn short(v: &Value) -> String {
    match v {
        Value::Array(_) => "a list".into(),
        Value::Object(_) => "a mapping".into(),
        other => text(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_env_with_defaults() {
        std::env::set_var("ARIVIEN_T_SET", "abc");
        std::env::remove_var("ARIVIEN_T_UNSET");
        assert_eq!(expand_str("x${ARIVIEN_T_SET}y"), "xabcy");
        assert_eq!(expand_str("${ARIVIEN_T_UNSET:-dflt}"), "dflt");
        assert_eq!(expand_str("${ARIVIEN_T_UNSET}"), "");
    }

    #[test]
    fn repr_matches_python() {
        assert_eq!(py_repr("a"), "'a'");
        assert_eq!(py_repr("x');alert(1);('"), "\"x');alert(1);('\"");
    }

    #[test]
    fn floats_like_python() {
        assert_eq!(parse_float(" 5 "), Some(5.0));
        assert!(parse_float("nan").unwrap().is_nan());
        assert_eq!(parse_float("1_000"), Some(1000.0));
        assert_eq!(parse_float("abc"), None);
        assert_eq!(parse_float("0x10"), None);
    }
}
