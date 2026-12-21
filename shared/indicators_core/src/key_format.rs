use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IndicatorKeyParts {
    /// e.g. "ema"
    pub id: String,
    /// e.g. {"period": 20}. BTreeMap to ensure stable ordering.
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
    /// e.g. "1m" (optional). Omit in key when empty.
    #[serde(default)]
    pub timeframe: String,
    /// e.g. "candles.close" (required)
    pub source: String,
    /// e.g. {"brick":"100"} for strategy/extras
    #[serde(default)]
    pub extras: BTreeMap<String, String>,
}

pub const FORMAT_VERSION: u32 = 1;

/// Build the canonical indicator key string from structured parts.
pub fn build_key(p: &IndicatorKeyParts) -> String {
    let plist = p
        .params
        .iter()
        .map(|(k, v)| format!("{k}={}", canon_value(v)))
        .collect::<Vec<_>>()
        .join(",");

    let at = if p.timeframe.is_empty() {
        String::new()
    } else {
        format!("@{}", p.timeframe)
    };

    let mut tail = format!("|src={}", p.source);
    for (k, v) in &p.extras {
        tail.push_str(&format!("|{}={}", k, v));
    }

    format!("{}({}){}{}", p.id, plist, at, tail)
}

/// Parse a canonical (or near-canonical) indicator key string into parts.
pub fn parse_key(s: &str) -> anyhow::Result<IndicatorKeyParts> {
    use anyhow::{anyhow, bail};

    let (head, rest) = s.split_once('(').ok_or_else(|| anyhow!("missing '('"))?;
    let (inside, after) = rest
        .rsplit_once(')')
        .ok_or_else(|| anyhow!("missing ')'"))?;

    let id = head.trim().to_string();
    if id.is_empty() {
        bail!("empty id");
    }

    let mut params = BTreeMap::new();
    if !inside.trim().is_empty() {
        for kv in inside.split(',') {
            let kv = kv.trim();
            if kv.is_empty() {
                continue;
            }
            let (k, v) = kv
                .split_once('=')
                .ok_or_else(|| anyhow!("bad param '{}'", kv))?;
            params.insert(k.trim().into(), parse_value(v.trim()));
        }
    }

    // after: either starts with @timeframe or with |src=...
    let mut timeframe = String::new();
    let mut tail = after;

    if let Some(rest) = tail.strip_prefix('@') {
        let (tf, remainder) = rest.split_once('|').unwrap_or((rest, ""));
        timeframe = tf.trim().to_string();
        tail = remainder;
    } else {
        // if not starting with @, allow optional leading '|'
        tail = tail.strip_prefix('|').unwrap_or(tail);
    }

    let mut src = None::<String>;
    let mut extras = BTreeMap::new();

    for seg in tail.split('|').filter(|s| !s.is_empty()) {
        let (k, v) = seg
            .split_once('=')
            .ok_or_else(|| anyhow!("bad tail segment '{}'", seg))?;
        let k = k.trim();
        let v = v.trim().to_string();
        if k.eq("src") {
            src = Some(v);
        } else {
            extras.insert(k.to_string(), v);
        }
    }

    let source = src.ok_or_else(|| anyhow!("missing src=…"))?;

    Ok(IndicatorKeyParts {
        id,
        params,
        timeframe,
        source,
        extras,
    })
}

fn canon_value(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return i.to_string();
            }
            if let Some(f) = n.as_f64() {
                // Trim trailing zeros and optional dot.
                let mut s = format!("{}", f);
                if s.contains('.') {
                    while s.ends_with('0') {
                        s.pop();
                    }
                    if s.ends_with('.') {
                        s.pop();
                    }
                }
                return s;
            }
            n.to_string()
        }
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn parse_value(s: &str) -> Value {
    if let Ok(i) = s.parse::<i64>() {
        return Value::from(i);
    }
    if let Ok(f) = s.parse::<f64>() {
        return Value::from(f);
    }
    match s {
        "true" => Value::from(true),
        "false" => Value::from(false),
        _ => Value::from(s.to_string()),
    }
}
