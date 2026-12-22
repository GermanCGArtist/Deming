//! Stands in for a Fabric server with Manhattan's slot-suite or real-job bridge.
//!
//! `FAKE_SERVER_MODE`: `ok`, `noready`, `crash` (halfway), `hang` (halfway), `infra` (one case is not judged),
//! `malformed` (broken result and metric lines). `FAKE_CRASH_DIR` + `FAKE_CRASH_N`: only the first N servers crash.
//! `FAKE_CASE_MS`: real time per case. `FAKE_NOISE`: relative noise of the reported times.
//! `FAKE_FAIL_RATE`: share of failed cases. `FAKE_LOG_LINES`: log noise.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use deming_testkit::{env, first_n, leave_pid, say, Rng};
use serde_json::{json, Value};

fn log(text: &str) {
    say(&format!("[12:00:00] [Server thread/INFO]: {text}"));
}

fn main() {
    leave_pid("server");
    let props: BTreeMap<String, String> = std::fs::read_to_string("server.properties")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.replace("\\:", ":"))))
        .collect();
    let mut mode: String = env("FAKE_SERVER_MODE", "ok".to_string());
    if let Ok(dir) = std::env::var("FAKE_CRASH_DIR") {
        mode = if first_n(&dir, env("FAKE_CRASH_N", 1)) { "crash".into() } else { "ok".into() };
    }
    write_world();

    // the console: "stop" ends the server, a closed stdin does not
    std::thread::spawn(|| {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if line.trim() == "stop" {
                log("Stopping server");
                std::process::exit(0);
            }
        }
    });

    let port: u16 = props.get("server-port").and_then(|p| p.parse().ok()).expect("server-port");
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind");
    if mode == "noready" {
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    log("Done (0.1s)! For help, type \"help\"");
    for i in 0..env("FAKE_LOG_LINES", 0u32) {
        log(&format!("noise line {i} with some text to make it as long as an ordinary line of a server log"));
    }

    let batch: Option<Value> = props
        .get("manhattan-suite-batch")
        .map(|p| serde_json::from_str(&std::fs::read_to_string(p).expect("batch")).expect("batch json"));
    let real = props.get("manhattan-real-project").cloned();
    if batch.is_some() {
        log("[Suite] world set up, 0 slot areas force-loaded");
    }

    let mut done: HashSet<String> = HashSet::new();
    let mut rng = Rng::from_time();
    for stream in listener.incoming().map_while(Result::ok) {
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut hello = String::new();
        let mut go = String::new();
        let _ = reader.read_line(&mut hello);
        if reader.read_line(&mut go).unwrap_or(0) == 0 {
            continue; // the Engine died
        }
        let factor: f64 = hello.trim().parse().unwrap_or(1.0);
        if let Some(batch) = &batch {
            suite(batch, factor, &mode, &mut done, &mut rng);
        } else if real.is_some() {
            real_job(&props, factor, &mode, &mut rng);
        }
        let mut stream = stream;
        let _ = stream.write_all(b"DONE\n");
    }
}

fn write_world() {
    let _ = std::fs::create_dir_all("world/region");
    if !std::path::Path::new("world/level.dat").exists() {
        let _ = std::fs::write("world/level.dat", "generated");
    }
    // a server writes into its region files: this must never reach another copy
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open("world/region/r.0.0.mca") {
        let _ = writeln!(f, "written by {}", std::process::id());
    }
}

fn stop_here(mode: &str) {
    match mode {
        "crash" => {
            log("# A fatal error has been detected");
            std::process::exit(3);
        }
        "hang" => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        _ => {}
    }
}

fn suite(batch: &Value, factor: f64, mode: &str, done: &mut HashSet<String>, rng: &mut Rng) {
    let empty = Vec::new();
    let cases: Vec<(&str, f64)> = batch["slots"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .flat_map(|s| s["cases"].as_array().unwrap_or(&empty))
        .map(|c| (c["id"].as_str().unwrap_or("?"), c["limit_s"].as_f64().unwrap_or(10.0)))
        .collect();
    let (noise, fail_rate, pause) = (env("FAKE_NOISE", 0.05), env("FAKE_FAIL_RATE", 0.0), env("FAKE_CASE_MS", 1u64));
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open("suite-results.jsonl").expect("results");
    for (i, (id, limit)) in cases.iter().enumerate() {
        if i == cases.len() / 2 {
            stop_here(mode);
        }
        if !done.insert((*id).to_string()) {
            continue;
        }
        std::thread::sleep(Duration::from_millis(pause));
        let ms = (limit * 200.0 * factor * (1.0 + noise * (2.0 * rng.unit() - 1.0))) as i64;
        let (pass, ms, reason) = if mode == "infra" && i == 0 {
            (false, -1, "setup failed: bot went offline mid-case")
        } else if rng.unit() < fail_rate {
            (false, ms, "script timeout; reached target: player 9.0 blocks from target")
        } else {
            (true, ms, "-")
        };
        let checks = if pass { "ok" } else { "failed" };
        log(&format!(
            "[Suite] SUITE_RESULT id={id} pass={pass} script_pass={pass} checks={checks} elapsed_ms={ms} deaths=0 reason={reason}"
        ));
        let row = json!({"id": id, "pass": pass, "script_pass": pass, "checks": checks, "elapsed_ms": ms,
                         "deaths": 0, "reason": reason, "blocks_moved": 7});
        let _ = writeln!(file, "{row}");
        if mode == "malformed" && i == 0 {
            let _ = writeln!(file, "{{\"id\":\"broken");
            log("DEMING_METRIC {\"v\":1,\"event\":\"metric\",\"name\":");
            log("SUITE_RESULT id=");
        }
    }
    log(r#"DEMING_METRIC {"v":1,"event":"metric","name":"mspt","value":12.5,"unit":"ms","ts_ms":0,"tags":{"world":"overworld"}}"#);
    say(&format!("[12:00:00] [Server thread/INFO]: [STDOUT]: SUITE_BATCH_DONE cases={}", cases.len()));
}

fn real_job(props: &BTreeMap<String, String>, factor: f64, mode: &str, rng: &mut Rng) {
    let bots = props.get("manhattan-real-bots").map_or("1", String::as_str);
    let noise = env("FAKE_NOISE", 0.05);
    log(&format!("[STDOUT]: REAL_START job=job_001 sections=10 solid=100 bots={bots}"));
    for min in 1..=4 {
        if min == 3 {
            stop_here(mode);
        }
        std::thread::sleep(Duration::from_millis(env("FAKE_CASE_MS", 1u64)));
        log(&format!(
            "[Real] REAL_PROGRESS min={min} done={min} failed=0 total=4 solid_left={} cleared=0 deaths=0 status=ACTIVE mspt=20.0",
            100 - min * 25
        ));
    }
    let seconds = (1000.0 * factor * (1.0 + noise * (2.0 * rng.unit() - 1.0))) as i64;
    let pass = rng.unit() >= env("FAKE_FAIL_RATE", 0.0);
    for from in ["[Real]", "[STDOUT]:"] {
        log(&format!("{from} REAL_TASK task=dig kind=CLEAR_AREA start=100 left=0 foreign=0 unbuildable=0 pass={pass}"));
    }
    for from in ["[Real]", "[STDOUT]:"] {
        log(&format!(
            "{from} REAL_RESULT pass={pass} end=DONE seconds={seconds} bots={bots} done=4 failed=0 total=4 solid_start=100 solid_left=0 deaths=1  job=1"
        ));
    }
}
