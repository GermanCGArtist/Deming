//! Batches for Manhattan's slot suite (`manhattan-suite-batch`): many cases on one server, one bot per slot.
//!
//! Port of `tests/suite/server_cases.py` and of `plan()` in `tests/suite/server_run.py`. It must produce the same
//! batches: a terrain case's ground is its slot's, so in another slot it is another case.

use std::collections::BTreeMap;
use std::path::Path;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::{DemingError, Result};

/// Script functions the bridge turns into Engine steps, or that need no step.
const SUPPORTED: [&str; 23] = [
    "timeout", "disable", "enable", "let", "print", "select", "add_box", "protect", "stairs", "clear_area",
    "clear_trees", "fill_water", "mine", "pillar_to", "goto", "pickup", "wait", "eat", "defend", "dump", "take",
    "take_upto", "schem_build",
];
const NOT_CALLS: [&str; 6] = ["end", "try", "catch", "on", "if", "else"];
const SLOT: i64 = 128;
const TERRAIN_SLOT: i64 = 512;
const GLOBAL: [&str; 5] = ["difficulty ", "tick ", "weather ", "time ", "gamerule "];
const SHIFT_HEADS: [&str; 11] = [
    "fill", "setblock", "tp", "teleport", "summon", "clone", "forceload", "spawnpoint", "particle", "item", "place",
];

/// One slot of a batch: its bot and the cases that bot runs one after another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuiteSlot {
    pub bot: String,
    pub cases: Vec<Value>,
}

/// The work of one server, as the bridge reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuiteBatch {
    #[serde(default)]
    pub night: bool,
    /// World seed; `None` for the flat world.
    #[serde(default)]
    pub seed: Option<Value>,
    pub slots: Vec<SuiteSlot>,
}

impl SuiteBatch {
    /// Reads a `batch.json`.
    pub fn load(path: &Path) -> Result<Self> {
        let batch: Self = serde_json::from_str(&std::fs::read_to_string(path)?)?;
        if batch.slots.is_empty() || batch.slots.iter().any(|s| s.cases.is_empty()) {
            return Err(DemingError::InvalidSpec(format!("{}: a batch needs slots with cases", path.display())));
        }
        Ok(batch)
    }

    /// Bot names, one per slot.
    pub fn bots(&self) -> Vec<String> {
        self.slots.iter().map(|s| s.bot.clone()).collect()
    }

    /// Ids of all cases, in slot order.
    pub fn case_ids(&self) -> Vec<String> {
        self.slots
            .iter()
            .flat_map(|s| &s.cases)
            .filter_map(|c| c.get("id")?.as_str().map(str::to_string))
            .collect()
    }

    /// The seed as `level-seed` text.
    pub fn seed_text(&self) -> Option<String> {
        self.seed.as_ref().filter(|s| !s.is_null()).map(plain)
    }

    /// The `server.properties` that `server_run.py` gives such a server.
    pub fn server_properties(&self, batch_path: &Path) -> BTreeMap<String, String> {
        let terrain = self.seed_text();
        let mut p = loopback_properties();
        let level_type = if terrain.is_some() { "minecraft\\:normal" } else { "minecraft\\:flat" };
        for (k, v) in [
            ("level-type", level_type),
            ("level-seed", terrain.as_deref().unwrap_or("")),
            ("view-distance", if terrain.is_some() { "6" } else { "4" }),
            ("simulation-distance", "4"),
            ("difficulty", "easy"),
            ("spawn-monsters", "false"),
            ("generate-structures", if terrain.is_some() { "true" } else { "false" }),
        ] {
            p.insert(k.to_string(), v.to_string());
        }
        p.insert("manhattan-suite-batch".to_string(), property_path(batch_path));
        p
    }
}

/// Properties every offline loopback test server shares.
pub fn loopback_properties() -> BTreeMap<String, String> {
    [
        ("server-ip", "127.0.0.1"),
        ("level-name", "world"),
        ("spawn-protection", "0"),
        ("max-players", "500"),
        ("enforce-secure-profile", "false"),
        ("pause-when-empty-seconds", "0"),
        ("max-tick-time", "-1"),
        ("white-list", "false"),
        ("enforce-whitelist", "false"),
        ("sync-chunk-writes", "false"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// A path as a Java properties value.
pub fn property_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.trim_start_matches(r"\\?\").replace('\\', "/").replace(':', "\\:")
}

/// Which cases of a directory to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseFilter {
    /// Only these families.
    pub families: Vec<String>,
    /// Only cases whose id contains one of these.
    pub only: Vec<String>,
    /// Only this many cases, spread over the families.
    pub total: Option<usize>,
}

/// Cases read from a directory.
#[derive(Debug, Clone, Default)]
pub struct CaseSet {
    pub runnable: Vec<Value>,
    /// Cases the bridge cannot translate, with the reason.
    pub unsupported: Vec<(String, String)>,
}

/// Reads the generated cases (`*.json`) of a directory.
pub fn load_cases(dir: &Path, filter: &CaseFilter) -> Result<CaseSet> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    let mut set = CaseSet::default();
    for path in paths {
        let case: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        let id = text(&case, "id");
        if id.is_empty() || !case.get("setup").is_some_and(Value::is_array) || !case.get("script").is_some_and(Value::is_array) {
            continue;
        }
        if !filter.families.is_empty() && !filter.families.iter().any(|f| f == text(&case, "family")) {
            continue;
        }
        if !filter.only.is_empty() && !filter.only.iter().any(|o| id.contains(o.as_str())) {
            continue;
        }
        match classify(&case) {
            Some(why) => set.unsupported.push((id.to_string(), why)),
            None => set.runnable.push(case),
        }
    }
    if let Some(total) = filter.total.filter(|t| *t > 0) {
        let step = (set.runnable.len() / total).max(1);
        set.runnable = set.runnable.into_iter().step_by(step).take(total).collect();
        set.unsupported.clear();
    }
    Ok(set)
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn lines<'a>(case: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    case.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// A JSON scalar without quotes.
fn plain(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// `None` when the Engine runs the whole case, else why not.
fn classify(case: &Value) -> Option<String> {
    let mut missing: Vec<&str> = lines(case, "script")
        .filter_map(|l| {
            let l = l.trim_start();
            let end = l.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(l.len());
            Some(&l[..end]).filter(|w| !w.is_empty() && !NOT_CALLS.contains(w) && !SUPPORTED.contains(w))
        })
        .collect();
    missing.sort_unstable();
    missing.dedup();
    if missing.is_empty() {
        return None;
    }
    let calls: Vec<String> = missing.iter().map(|m| format!("{m}()")).collect();
    Some(format!("unsupported: {}", calls.join(", ")))
}

fn is_night(case: &Value) -> bool {
    lines(case, "setup").any(|s| s.trim() == "time set midnight")
}

/// Splits cases into server batches: one server per terrain seed and time of day, flat cases over `servers`
/// servers. Within a server the cases go round-robin over the slots, longest first.
pub fn plan(cases: &[Value], servers: usize, slots: usize) -> Vec<SuiteBatch> {
    let shift = Shifter::new();
    // key text as Python prints the tuple: its order numbers the servers, and so names the bots
    let mut groups: BTreeMap<String, (Option<Value>, bool, Vec<&Value>)> = BTreeMap::new();
    for case in cases {
        let seed = case.get("world_seed").filter(|s| !s.is_null()).cloned();
        let night = is_night(case);
        let seed_key = match &seed {
            None => "None".to_string(),
            Some(Value::String(s)) => format!("'{s}'"),
            Some(v) => v.to_string(),
        };
        let key = format!("({seed_key}, {})", if night { "True" } else { "False" });
        groups.entry(key).or_insert_with(|| (seed, night, Vec::new())).2.push(case);
    }
    let flat: Vec<usize> = groups.values().filter(|g| g.0.is_none()).map(|g| g.2.len()).collect();
    let flat_servers = servers.max(flat.len());
    let flat_cases: usize = flat.iter().sum();
    let limit = |c: &Value| c.get("limit_s").and_then(Value::as_f64).unwrap_or(0.0);

    let mut out: Vec<SuiteBatch> = Vec::new();
    for (seed, night, mut group) in groups.into_values() {
        let n = if seed.is_some() { 1 } else { (flat_servers * group.len()).div_ceil(flat_cases) };
        let n = n.clamp(1, group.len());
        group.sort_by(|a, b| limit(b).total_cmp(&limit(a)));
        for server in 0..n {
            let chunk: Vec<&Value> = group.iter().skip(server).step_by(n).copied().collect();
            let k = slots.clamp(1, chunk.len());
            let index = out.len();
            out.push(SuiteBatch {
                night,
                seed: seed.clone(),
                slots: (0..k)
                    .map(|b| {
                        let bot = format!("S{index:02}B{b:02}");
                        let cases = chunk.iter().skip(b).step_by(k).map(|c| shift.case(c, b, &bot)).collect();
                        SuiteSlot { bot, cases }
                    })
                    .collect(),
            });
        }
    }
    out
}

/// Moves cases into their slots.
struct Shifter {
    selector: Regex,
    pos: Regex,
    num: Regex,
}

impl Shifter {
    #[allow(clippy::expect_used)]
    fn new() -> Self {
        let re = |p| Regex::new(p).expect("constant pattern");
        Self {
            selector: re(r"@e\[([^\]]*)\]"),
            pos: re(r"pos\(\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\)"),
            num: re(r"^~?-?\d+(\.\d+)?$"),
        }
    }

    fn case(&self, case: &Value, slot: usize, bot: &str) -> Value {
        let terrain = case.get("world_seed").is_some_and(|s| !s.is_null());
        let size = if terrain { TERRAIN_SLOT } else { SLOT };
        let (dx, dz) = ((slot % 8) as i64 * size, (slot / 8) as i64 * size);
        let area = if terrain {
            [-160 + dx, -160 + dz, 160 + dx, 160 + dz]
        } else {
            [84 + dx, 84 + dz, 196 + dx, 196 + dz]
        };
        let get = |k: &str| case.get(k).cloned().unwrap_or(Value::Null);
        let list = |k: &str| case.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let schematics: Vec<Value> = list("schematics")
            .into_iter()
            .map(|mut s| {
                if let Some(o) = s.get_mut("origin") {
                    shift_xz(o, dx, dz);
                }
                s
            })
            .collect();
        json!({
            "id": get("id"), "family": get("family"), "limit_s": get("limit_s"),
            "max_deaths": case.get("max_deaths").cloned().unwrap_or(json!(0)),
            "min_start_y": get("min_start_y"), "bot": bot, "slot": slot, "area": area, "terrain": terrain,
            "night": is_night(case),
            "setup": lines(case, "setup").filter_map(|c| self.command(c, dx, dz, bot, area)).collect::<Vec<_>>(),
            "script": lines(case, "script").map(|l| self.script(l, dx, dz)).collect::<Vec<_>>(),
            "checks": list("checks").into_iter().map(|c| check(c, dx, dz)).collect::<Vec<_>>(),
            "schematics": schematics,
        })
    }

    fn script(&self, line: &str, dx: i64, dz: i64) -> String {
        self.pos
            .replace_all(line, |m: &Captures| format!("pos({}, {}, {})", add(&m[1], dx), &m[2], add(&m[3], dz)))
            .into_owned()
    }

    /// A setup command moved into the slot; `None` for world-wide ones, which the bridge sets once.
    fn command(&self, cmd: &str, dx: i64, dz: i64, bot: &str, area: [i64; 4]) -> Option<String> {
        let c = cmd.trim().trim_start_matches('/');
        if GLOBAL.iter().any(|g| c.starts_with(g)) {
            return None;
        }
        if c.starts_with("kill @e") {
            let [x0, z0, x1, z1] = area;
            let inside = format!("x={x0},y=-64,z={z0},dx={},dy=384,dz={}", x1 - x0, z1 - z0);
            return Some(self.selector.replace(c, |m: &Captures| format!("@e[{},{inside}]", &m[1])).into_owned());
        }
        let c = c.replace("@p", bot);
        let mut t: Vec<String> = c.split(' ').map(str::to_string).collect();
        if t[0] == "suite:surface" && t.len() > 2 {
            t[1] = add(&t[1], dx);
            t[2] = add(&t[2], dz);
            return Some(t.join(" "));
        }
        if !SHIFT_HEADS.contains(&t[0].as_str()) {
            return Some(c);
        }
        if t[0] == "forceload" {
            // x z pairs
            let mut n = 0;
            for v in &mut t {
                if self.num.is_match(v) {
                    *v = add(v, if n % 2 == 0 { dx } else { dz });
                    n += 1;
                }
            }
            return Some(t.join(" "));
        }
        // every run of three numbers is x y z
        let absolute = |v: &String| self.num.is_match(v) && !v.starts_with('~');
        let mut i = 0;
        while i < t.len() {
            if i + 2 < t.len() && t[i..i + 3].iter().all(absolute) {
                t[i] = add(&t[i], dx);
                t[i + 2] = add(&t[i + 2], dz);
                i += 3;
            } else {
                i += 1;
            }
        }
        Some(t.join(" "))
    }
}

/// `v + d`, printed like Python's `%d` or `%g`.
fn add(v: &str, d: i64) -> String {
    if let Ok(n) = v.parse::<i64>() {
        return (n + d).to_string();
    }
    let Ok(f) = v.parse::<f64>() else { return v.to_string() };
    let x = f + d as f64;
    // %g: six significant digits, no trailing zeros
    let whole = x.abs().log10().floor().max(0.0) as usize + 1;
    let s = format!("{x:.*}", 6usize.saturating_sub(whole));
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

fn shift_number(v: &mut Value, d: i64) {
    if let Some(n) = v.as_i64() {
        *v = json!(n + d);
    } else if let Some(f) = v.as_f64() {
        *v = json!(f + d as f64);
    }
}

/// Moves `[x, y, z, ...]`.
fn shift_xz(pos: &mut Value, dx: i64, dz: i64) {
    if let Some(a) = pos.as_array_mut().filter(|a| a.len() > 2) {
        shift_number(&mut a[0], dx);
        shift_number(&mut a[2], dz);
    }
}

fn check(mut c: Value, dx: i64, dz: i64) -> Value {
    let relative = |m: &Map<String, Value>| m.get("rel").is_some_and(|r| r.as_bool().unwrap_or(!r.is_null()));
    if let Some(m) = c.as_object_mut().filter(|m| !relative(m)) {
        for k in ["from", "to", "pos"] {
            if let Some(p) = m.get_mut(k) {
                shift_xz(p, dx, dz);
            }
        }
        for cell in m.get_mut("cells").and_then(Value::as_array_mut).into_iter().flatten() {
            shift_xz(cell, dx, dz);
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(id: &str, limit: u32, seed: Option<i64>, setup: &[&str]) -> Value {
        json!({"id": id, "family": "f", "limit_s": limit, "world_seed": seed, "setup": setup,
               "script": ["goto(pos(100, -60, 101))"],
               "checks": [{"type": "blocks", "from": [100, -60, 100], "to": [101, -60, 101], "cells": [[1, 2, 3, "dirt"]]},
                          {"type": "dry", "rel": true, "from": [1, 2, 3]}]})
    }

    #[test]
    fn shifts_a_case_into_its_slot() {
        let s = Shifter::new();
        let c = case("f/1", 10, None, &[
            "time set midnight", "/fill 100 -60 100 101 -59 101 dirt", "tp @p 100.5 -60 100.5",
            "summon zombie ~ ~1 ~", "kill @e[type=item]", "give @p dirt 64", "forceload add 1 2 3 4",
        ]);
        let v = s.case(&c, 9, "B");
        assert_eq!(v["setup"], json!([
            "fill 228 -60 228 229 -59 229 dirt", "tp B 228.5 -60 228.5", "summon zombie ~ ~1 ~",
            "kill @e[type=item,x=212,y=-64,z=212,dx=112,dy=384,dz=112]", "give B dirt 64", "forceload add 129 130 131 132",
        ]));
        assert_eq!(v["script"][0], "goto(pos(228, -60, 229))");
        assert_eq!(v["checks"][0]["from"], json!([228, -60, 228]));
        assert_eq!(v["checks"][0]["cells"][0], json!([129, 2, 131, "dirt"]));
        assert_eq!(v["checks"][1]["from"], json!([1, 2, 3]));
        assert_eq!(v["night"], true);
    }

    #[test]
    fn plans_terrain_first_and_spreads_flat_cases() {
        let mut cases: Vec<Value> = (0..5).map(|i| case(&format!("f/{i}"), 10 + i, None, &[])).collect();
        cases.push(case("t/1", 5, Some(42), &[]));
        let batches = plan(&cases, 2, 2);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].seed_text().as_deref(), Some("42"));
        assert_eq!(batches[1].bots(), ["S01B00", "S01B01"]);
        assert_eq!(batches[1].case_ids(), ["f/4", "f/0", "f/2"]);
        assert_eq!(batches[2].case_ids(), ["f/3", "f/1"]);
    }

    #[test]
    fn numbers_print_like_python() {
        assert_eq!(add("0.5", 128), "128.5");
        assert_eq!(add("100.25", 1024), "1124.25");
        assert_eq!(add("-3", 1), "-2");
        assert_eq!(add("0.0", 512), "512");
    }

    /// Compares with a plan written by Manhattan's own `server_run.plan`:
    /// `DEMING_PLAN_CASES=<cases dir> DEMING_PLAN_JSON=<{"full": plan(cases, 8, 32)}> cargo test -p deming-core -- --ignored python`
    #[test]
    #[ignore = "needs Manhattan's generated cases"]
    fn matches_the_python_planner() {
        let cases = std::env::var("DEMING_PLAN_CASES").unwrap();
        let expected = std::fs::read_to_string(std::env::var("DEMING_PLAN_JSON").unwrap()).unwrap();
        let expected: Value = serde_json::from_str(&expected).unwrap();
        let set = load_cases(Path::new(&cases), &CaseFilter::default()).unwrap();
        let ours = serde_json::to_value(plan(&set.runnable, 8, 32)).unwrap();
        let (ours, theirs) = (ours.as_array().unwrap(), expected["full"].as_array().unwrap());
        assert_eq!(ours.len(), theirs.len(), "servers");
        let mut compared = 0;
        for (o, t) in ours.iter().zip(theirs) {
            assert_eq!((&o["night"], &o["seed"]), (&t["night"], &t["seed"]));
            let (os, ts) = (o["slots"].as_array().unwrap(), t["slots"].as_array().unwrap());
            assert_eq!(os.len(), ts.len());
            for (a, b) in os.iter().zip(ts) {
                assert_eq!(a["bot"], b["bot"]);
                let (ac, bc) = (a["cases"].as_array().unwrap(), b["cases"].as_array().unwrap());
                assert_eq!(ac.len(), bc.len());
                for (x, y) in ac.iter().zip(bc) {
                    for (k, v) in y.as_object().unwrap() {
                        assert_eq!(&x[k], v, "{} {k}", y["id"]);
                    }
                    compared += 1;
                }
            }
        }
        println!("compared {compared} cases on {} servers", ours.len());
    }
}
