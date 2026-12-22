//! Stands in for `manhattan-engine <mode> <port> <worker>...`.
//!
//! `FAKE_ENGINE_MODE`: `ok`, `crash` (always, before any work), `crash_once`, `hang`, `malformed`.
//! `FAKE_ENGINE_FACTOR`: how slow this Engine is; the fake server multiplies its times with it.
//! `FAKE_ENGINE_BURN_MS`: CPU time to use.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use deming_testkit::{env, leave_pid, say};
use serde_json::json;

fn main() {
    leave_pid("engine");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let port: u16 = args.get(1).and_then(|p| p.parse().ok()).expect("port");
    let workers = &args[2..];
    let mode: String = env("FAKE_ENGINE_MODE", "ok".to_string());

    for w in workers {
        say(&json!({"event": "ready", "worker": w, "chunk": true}).to_string());
    }
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let _ = writeln!(stream, "{}", env("FAKE_ENGINE_FACTOR", 1.0));
    let first = !std::path::Path::new("crashed").exists();
    if mode == "crash" || mode == "crash_once" && first {
        let _ = std::fs::write("crashed", "");
        eprintln!("thread 'main' panicked");
        std::process::exit(101);
    }
    if mode == "hang" {
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    let _ = writeln!(stream, "go");
    let burn = Duration::from_millis(env("FAKE_ENGINE_BURN_MS", 0));
    let start = Instant::now();
    while start.elapsed() < burn {
        std::hint::spin_loop();
    }

    for w in workers {
        for (tick, dig) in [(1200, 700), (2400, 900)] {
            say(&json!({"v": 1, "event": "ledger", "worker": w, "ts_ms": tick * 50, "tick": tick, "job": "j",
                        "section": "s", "ticks": {"dig": dig, "walk": 1200 - dig}}).to_string());
        }
        say(&json!({"v": 1, "event": "metric", "name": "path_ms", "value": 1.5, "unit": "ms", "ts_ms": 5, "tags": {"worker": w}}).to_string());
        say(&json!({"v": 1, "event": "fight", "worker": w, "ts_ms": 9, "mob": "skeleton", "outcome": "killed", "health_lost": 4.0, "ticks": 90}).to_string());
        // the forms today's Engine writes
        say(&json!({"dist": 6.1, "dy": 0.0, "event": "fight", "hurt_by": false, "mob": "zombie", "worker": w}).to_string());
    }
    if let Some(w) = workers.first() {
        say(&json!({"v": 1, "event": "death", "worker": w, "ts_ms": 11, "cause": "arrow", "killer": "skeleton"}).to_string());
        say(&json!({"event": "death", "worker": w, "by": "arrow", "pos": [1, 2, 3]}).to_string());
        if mode == "malformed" {
            say(r#"{"v":1,"event":"ledger","worker":"#);
            say(&json!({"v": 1, "event": "metric", "name": "x", "value": "fast"}).to_string());
            say(&json!({"v": 7, "event": "fight", "worker": w}).to_string());
            // 100 ticks are missing
            say(&json!({"v": 1, "event": "ledger", "worker": w, "ts_ms": 1, "tick": 3600, "ticks": {"dig": 1100}}).to_string());
        }
    }

    // a real worker stays until the server tells it that the suite is over; a real job never does
    let mut answer = String::new();
    let _ = BufReader::new(stream).read_line(&mut answer);
    if answer.trim() != "DONE" {
        std::process::exit(1);
    }
    if env("FAKE_ENGINE_STAYS", 0) == 1 {
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    for w in workers {
        say(&json!({"event": "probe_passed", "worker": w, "fleet": true, "chunks": 1}).to_string());
    }
}
