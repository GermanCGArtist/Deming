//! Measurements the Engine and the server write as JSON lines, version 1.
//!
//! Engine: one JSON object per stdout line. Server: the same objects in the log, after [`SERVER_PREFIX`].

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

/// Stands before the JSON object in a server log line.
pub const SERVER_PREFIX: &str = "DEMING_METRIC ";

/// One measurement.
#[derive(Debug, Clone, PartialEq)]
pub enum Telemetry {
    /// What a worker did with its ticks since its last ledger. State names have no meaning for Deming.
    Ledger {
        worker: String,
        ts_ms: Option<i64>,
        tick: i64,
        job: Option<String>,
        section: Option<String>,
        ticks: BTreeMap<String, i64>,
    },
    Metric { name: String, value: f64, unit: Option<String>, ts_ms: Option<i64>, tags: BTreeMap<String, String> },
    Fight {
        worker: String,
        ts_ms: Option<i64>,
        mob: Option<String>,
        outcome: Option<String>,
        health_lost: Option<f64>,
        ticks: Option<i64>,
    },
    Death { worker: String, ts_ms: Option<i64>, cause: Option<String>, killer: Option<String> },
}

/// Reads one event. `None`: it is no measurement (`ready`, `chunk_done`, ...). `Err`: it should be one, but is broken.
///
/// Today's Engine writes `fight` and `death` without `v`; both forms are accepted.
pub fn parse_event(event: &Value) -> Option<Result<Telemetry, String>> {
    let name = event.get("event").and_then(Value::as_str);
    match event.get("v") {
        None if matches!(name, Some("fight" | "death")) => {}
        None => return None,
        Some(v) if v.as_i64() == Some(1) => {}
        Some(v) => return Some(Err(format!("unknown version {v}"))),
    }
    Some(parse_v1(name.unwrap_or(""), event))
}

fn parse_v1(name: &str, e: &Value) -> Result<Telemetry, String> {
    let text = |k: &str| e.get(k).and_then(Value::as_str).map(str::to_string);
    let need = |k: &str| text(k).filter(|s| !s.is_empty()).ok_or_else(|| format!("{name}: '{k}' is missing"));
    let int = |k: &str| e.get(k).and_then(Value::as_i64);
    let ts_ms = int("ts_ms");
    Ok(match name {
        "ledger" => {
            let raw = e.get("ticks").and_then(Value::as_object).ok_or("ledger: 'ticks' is not an object")?;
            let ticks = raw
                .iter()
                .map(|(k, v)| match v.as_i64() {
                    Some(n) if n >= 0 => Ok((k.clone(), n)),
                    _ => Err(format!("ledger: ticks of '{k}' are {v}")),
                })
                .collect::<Result<_, _>>()?;
            Telemetry::Ledger {
                worker: need("worker")?,
                ts_ms,
                tick: int("tick").filter(|t| *t >= 0).ok_or("ledger: 'tick' is missing")?,
                job: text("job"),
                section: text("section"),
                ticks,
            }
        }
        "metric" => Telemetry::Metric {
            name: need("name")?,
            value: e.get("value").and_then(Value::as_f64).ok_or("metric: 'value' is not a number")?,
            unit: text("unit"),
            ts_ms,
            tags: e
                .get("tags")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_string)))
                .collect(),
        },
        "fight" => Telemetry::Fight {
            worker: need("worker")?,
            ts_ms,
            mob: text("mob"),
            outcome: text("outcome"),
            health_lost: e.get("health_lost").and_then(Value::as_f64),
            ticks: int("ticks"),
        },
        "death" => Telemetry::Death {
            worker: need("worker")?,
            ts_ms,
            cause: text("cause").or_else(|| text("by")),
            killer: text("killer"),
        },
        other => return Err(format!("unknown event '{other}'")),
    })
}

/// Checks that each worker's ledgers account for all of its ticks.
#[derive(Debug, Clone, Default)]
pub struct LedgerCheck {
    last: HashMap<String, i64>,
}

impl LedgerCheck {
    /// Ticks between this ledger and the one before that are in no state. Negative: ticks counted twice. `0` is right.
    ///
    /// A worker's first ledger starts at tick 0, and so does the first one after its counter went back (new Engine).
    pub fn gap(&mut self, worker: &str, tick: i64, ticks: &BTreeMap<String, i64>) -> i64 {
        let last = self.last.insert(worker.to_string(), tick).filter(|l| *l <= tick).unwrap_or(0);
        tick - last - ticks.values().sum::<i64>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: Value) -> Option<Result<Telemetry, String>> {
        parse_event(&v)
    }

    #[test]
    fn reads_the_documented_lines() {
        for line in [
            r#"{"v":1,"event":"ledger","worker":"T01","ts_ms":0,"tick":1200,"job":"j","section":"s","ticks":{"dig":700,"walk":300,"restock":200}}"#,
            r#"{"v":1,"event":"metric","name":"mspt","value":12.5,"unit":"ms","ts_ms":0,"tags":{}}"#,
            r#"{"v":1,"event":"fight","worker":"T01","ts_ms":0,"mob":"skeleton","outcome":"killed","health_lost":4.0,"ticks":90}"#,
            r#"{"v":1,"event":"death","worker":"T01","ts_ms":0,"cause":"arrow","killer":"skeleton"}"#,
        ] {
            assert!(parse(serde_json::from_str(line).unwrap()).unwrap().is_ok(), "{line}");
        }
    }

    #[test]
    fn reads_todays_engine() {
        let fight = parse(json!({"dist":6.1,"dy":0.0,"event":"fight","hurt_by":false,"mob":"zombie","worker":"S08B13"}));
        assert!(matches!(fight, Some(Ok(Telemetry::Fight { outcome: None, health_lost: None, .. }))));
        let death = parse(json!({"event":"death","worker":"T1","by":"arrow","pos":[1,2,3]})).unwrap().unwrap();
        assert!(matches!(death, Telemetry::Death { cause: Some(c), killer: None, .. } if c == "arrow"));
        assert!(parse(json!({"event":"ready","worker":"T1"})).is_none());
    }

    #[test]
    fn broken_events_say_why() {
        let why = |v| parse(v).unwrap().unwrap_err();
        assert!(why(json!({"v":7,"event":"fight","worker":"a"})).contains("version 7"));
        assert!(why(json!({"v":1,"event":"metric","name":"x","value":"fast"})).contains("not a number"));
        assert!(why(json!({"v":1,"event":"ledger","worker":"a","tick":5,"ticks":{"dig":-1}})).contains("dig"));
        assert!(why(json!({"v":1,"event":"party"})).contains("party"));
    }

    #[test]
    fn ledgers_must_add_up() {
        let mut c = LedgerCheck::default();
        let t = |n| BTreeMap::from([("dig".to_string(), n)]);
        assert_eq!(c.gap("a", 1200, &t(1200)), 0);
        assert_eq!(c.gap("b", 100, &t(90)), 10);
        assert_eq!(c.gap("a", 2400, &t(1100)), 100);
        assert_eq!(c.gap("a", 3600, &t(1250)), -50);
        // a new Engine counts from 0 again
        assert_eq!(c.gap("a", 600, &t(600)), 0);
    }
}
