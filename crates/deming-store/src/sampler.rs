//! CPU, RAM and disk use of the watched processes and of the machine, about once a second.
//!
//! One thread per Deming process, however many runs it has; it ends with the last watched process.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::params;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::Store;

const EVERY: Duration = Duration::from_secs(1);

struct Entry {
    key: u64,
    store: Store,
    run_id: String,
    process: String,
    pid: u32,
}

struct State {
    entries: Vec<Entry>,
    running: bool,
}

static STATE: Mutex<State> = Mutex::new(State { entries: Vec::new(), running: false });
static NEXT: AtomicU64 = AtomicU64::new(0);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A process that is sampled until this is dropped.
#[derive(Debug)]
pub struct Watched(u64);

impl Drop for Watched {
    fn drop(&mut self) {
        state().entries.retain(|e| e.key != self.0);
    }
}

pub(crate) fn watch(store: Store, run_id: String, process: String, pid: u32) -> Watched {
    let key = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut s = state();
    s.entries.push(Entry { key, store, run_id, process, pid });
    if !s.running {
        s.running = std::thread::Builder::new().name("deming-sampler".to_string()).spawn(sample_loop).is_ok();
    }
    Watched(key)
}

fn sample_loop() {
    let Ok(mut sys) = System::new() else {
        state().running = false;
        return;
    };
    // CPU load is a difference between two readings
    sys.refresh_cpu_usage();
    let mut next = Instant::now() + Duration::from_millis(250);
    loop {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next = (next + EVERY).max(Instant::now());
        let watched: Vec<(Store, String, String, u32)> = {
            let mut s = state();
            if s.entries.is_empty() {
                s.running = false;
                return;
            }
            s.entries.iter().map(|e| (e.store.clone(), e.run_id.clone(), e.process.clone(), e.pid)).collect()
        };
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let pids: Vec<Pid> = watched.iter().map(|w| Pid::from_u32(w.3)).collect();
        let what = ProcessRefreshKind::nothing().with_cpu().with_memory().with_disk_usage();
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, what);

        let at = Utc::now().timestamp_millis();
        let mb = |b: u64| (b >> 20) as i64;
        let (cpu, used, total) = (f64::from(sys.global_cpu_usage()), mb(sys.used_memory()), mb(sys.total_memory()));
        let mut stores: Vec<&Store> = Vec::new();
        for (store, run_id, process, pid) in &watched {
            if !stores.iter().any(|s| s.path() == store.path()) {
                stores.push(store);
                store.push_blocking(move |c| {
                    c.prepare_cached("INSERT INTO machine_samples VALUES (?1,?2,?3,?4,?5)")?
                        .execute(params![at, std::process::id(), cpu, used, total])
                        .map(|_| ())
                });
            }
            let Some(p) = sys.process(Pid::from_u32(*pid)) else { continue };
            let disk = p.disk_usage();
            let (cpu_ms, ram) = (p.accumulated_cpu_time() as i64, mb(p.memory()));
            let (read, written) = (disk.total_read_bytes as i64, disk.total_written_bytes as i64);
            let (run_id, process, pid) = (run_id.clone(), process.clone(), *pid);
            store.push_blocking(move |c| {
                c.prepare_cached("INSERT INTO process_samples VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?
                    .execute(params![run_id, at, process, pid, cpu_ms, ram, read, written])
                    .map(|_| ())
            });
        }
    }
}
