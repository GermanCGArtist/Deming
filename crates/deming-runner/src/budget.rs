//! One budget of RAM and CPUs for every Deming process on this machine.
//!
//! A job reserves everything it needs in one step (server, Engines and clients), so two jobs can never each hold
//! half and wait for the other. Reservations live in `budget.json`, guarded by an OS file lock. An entry belongs to
//! a process (id and start time); entries of processes that are gone are dropped, so a crash frees its share.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use deming_core::{DemingError, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cpu::{logical_cpus, CpuSet};
use crate::machine::{available_ram_mb, process_start};
use crate::scheduler::AbortHandle;

/// Time a new process needs until its memory shows in the machine's free RAM.
const WARM_UP_SECS: u64 = 60;

const POLL: Duration = Duration::from_millis(300);

/// What a job wants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BudgetRequest {
    /// Shown to others who wait.
    pub label: String,
    pub ram_mb: u64,
    /// Logical CPUs; more than the machine has are cut down to all of it.
    pub cpus: usize,
    /// Reserve particular CPUs that nobody else gets, for pinning.
    pub pin: bool,
}

/// The most that all jobs together may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetLimits {
    pub ram_mb: u64,
    pub cpus: usize,
    /// RAM that must stay free on the machine, whoever uses the rest. `0`: do not look.
    pub min_free_ram_mb: u64,
}

impl BudgetLimits {
    /// From the configuration; without a CPU limit there it is the whole machine.
    pub fn from_config(l: &deming_core::GlobalResourceLimits) -> Self {
        Self {
            ram_mb: l.max_total_ram_mb,
            cpus: l.max_total_cpus.unwrap_or_else(logical_cpus).max(1),
            min_free_ram_mb: l.min_free_ram_mb,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    id: Uuid,
    label: String,
    pid: u32,
    pid_start: u64,
    since: u64,
    ram_mb: u64,
    cpus: usize,
    #[serde(default)]
    pinned: Vec<usize>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Ledger {
    active: Vec<Entry>,
    /// First come, first served: a large job is not overtaken by small ones for ever.
    waiting: Vec<Entry>,
}

impl Ledger {
    fn prune(&mut self) {
        let mut seen: Vec<(u32, u64, bool)> = Vec::new();
        let mut alive = |e: &Entry| {
            if let Some(k) = seen.iter().find(|k| (k.0, k.1) == (e.pid, e.pid_start)) {
                return k.2;
            }
            // when in doubt it lives: dropping a running job would overbook the machine
            let ok = process_start(e.pid).map_or(true, |s| s == Some(e.pid_start));
            seen.push((e.pid, e.pid_start, ok));
            ok
        };
        self.active.retain(&mut alive);
        self.waiting.retain(&mut alive);
    }
}

/// The machine's shared budget.
#[derive(Debug, Clone)]
pub struct MachineBudget {
    dir: PathBuf,
    limits: BudgetLimits,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl MachineBudget {
    /// The budget all Deming processes of this user share: `DEMING_BUDGET_DIR`, else the local data directory,
    /// whatever workspace a process uses.
    pub fn shared(limits: BudgetLimits) -> Self {
        let dir = std::env::var_os("DEMING_BUDGET_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::data_local_dir().map(|d| d.join("deming")))
            .unwrap_or_else(std::env::temp_dir);
        Self::at(dir, limits)
    }

    /// A budget kept in `dir`.
    pub fn at(dir: impl Into<PathBuf>, limits: BudgetLimits) -> Self {
        Self { dir: dir.into(), limits }
    }

    pub fn limits(&self) -> BudgetLimits {
        self.limits
    }

    /// Runs `f` on the ledger while no other process can touch it.
    fn with<T>(&self, f: impl FnOnce(&mut Ledger) -> T) -> Result<T> {
        with_ledger(&self.dir, f)
    }

    /// RAM and CPUs reserved right now, by anyone.
    pub fn used(&self) -> Result<(u64, usize)> {
        self.with(|l| {
            l.prune();
            (l.active.iter().map(|e| e.ram_mb).sum(), l.active.iter().map(|e| e.cpus).sum())
        })
    }

    /// Whether the request could ever be granted.
    pub fn check(&self, req: &BudgetRequest) -> Result<()> {
        if req.ram_mb > self.limits.ram_mb {
            return Err(DemingError::Config(format!(
                "'{}' needs {} MiB of RAM (server, Engines and clients), but max_total_ram_mb is {} MiB",
                req.label, req.ram_mb, self.limits.ram_mb
            )));
        }
        Ok(())
    }

    fn try_grant(
        &self,
        ledger: &mut Ledger,
        me: &Entry,
        pin: bool,
        free_ram_mb: Option<u64>,
    ) -> std::result::Result<Entry, String> {
        ledger.prune();
        if !ledger.waiting.iter().any(|e| e.id == me.id) {
            ledger.waiting.push(me.clone());
        }
        if let Some(first) = ledger.waiting.first().filter(|e| e.id != me.id) {
            return Err(format!("'{}' (pid {}) is first in line", first.label, first.pid));
        }
        let ram: u64 = ledger.active.iter().map(|e| e.ram_mb).sum();
        let cpus: usize = ledger.active.iter().map(|e| e.cpus).sum();
        if ram + me.ram_mb > self.limits.ram_mb {
            return Err(format!("{ram} of {} MiB RAM are reserved, {} more are needed", self.limits.ram_mb, me.ram_mb));
        }
        if cpus + me.cpus > self.limits.cpus {
            return Err(format!("{cpus} of {} CPUs are reserved, {} more are needed", self.limits.cpus, me.cpus));
        }
        if let Some(free) = free_ram_mb {
            let t = now();
            let promised: u64 =
                ledger.active.iter().filter(|e| t.saturating_sub(e.since) < WARM_UP_SECS).map(|e| e.ram_mb).sum();
            let free = free.saturating_sub(promised);
            if free < me.ram_mb + self.limits.min_free_ram_mb {
                return Err(format!(
                    "{free} MiB RAM are free, {} are needed and {} must stay free",
                    me.ram_mb, self.limits.min_free_ram_mb
                ));
            }
        }
        let mut granted = me.clone();
        granted.since = now();
        if pin {
            let taken: Vec<usize> = ledger.active.iter().flat_map(|e| e.pinned.iter().copied()).collect();
            let mut free = CpuSet::new((0..logical_cpus()).filter(|c| !taken.contains(c)));
            granted.pinned = free.take(me.cpus).cpus().to_vec();
            if granted.pinned.len() < me.cpus {
                return Err(format!("only {} CPUs are not pinned by others", granted.pinned.len()));
            }
        }
        ledger.waiting.retain(|e| e.id != me.id);
        ledger.active.push(granted.clone());
        Ok(granted)
    }

    /// Waits until the whole request fits. `on_wait` hears each new reason for waiting.
    pub async fn reserve(
        &self,
        req: BudgetRequest,
        abort: &AbortHandle,
        mut on_wait: impl FnMut(&str),
    ) -> Result<Reservation> {
        self.check(&req)?;
        let pid = std::process::id();
        let me = Entry {
            id: Uuid::new_v4(),
            label: req.label.clone(),
            pid,
            pid_start: process_start(pid)?.unwrap_or(0),
            since: now(),
            ram_mb: req.ram_mb,
            cpus: req.cpus.min(self.limits.cpus).min(logical_cpus()),
            pinned: Vec::new(),
        };
        // removes the ticket or the reservation, also when this future is dropped
        let mut hold = Reservation { dir: self.dir.clone(), id: me.id, cpus: None, ram_mb: me.ram_mb };
        let mut last = String::new();
        loop {
            if abort.is_aborted() {
                return Err(DemingError::Process("aborted while waiting for RAM and CPUs".to_string()));
            }
            let free = if self.limits.min_free_ram_mb > 0 { Some(available_ram_mb()?) } else { None };
            match self.with(|l| self.try_grant(l, &me, req.pin, free))? {
                Ok(granted) => {
                    hold.cpus = req.pin.then(|| CpuSet::new(granted.pinned));
                    return Ok(hold);
                }
                Err(why) => {
                    if why != last {
                        on_wait(&why);
                        last = why;
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(POLL) => {}
                () = abort.cancelled() => {}
            }
        }
    }
}

/// A granted share; given back when dropped.
#[derive(Debug)]
pub struct Reservation {
    dir: PathBuf,
    id: Uuid,
    cpus: Option<CpuSet>,
    ram_mb: u64,
}

impl Reservation {
    /// The CPUs reserved for pinning, if that was asked for.
    pub fn cpus(&self) -> Option<&CpuSet> {
        self.cpus.as_ref()
    }

    pub fn ram_mb(&self) -> u64 {
        self.ram_mb
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let _ = with_ledger(&self.dir, |l| {
            l.active.retain(|e| e.id != self.id);
            l.waiting.retain(|e| e.id != self.id);
        });
    }
}

fn with_ledger<T>(dir: &Path, f: impl FnOnce(&mut Ledger) -> T) -> Result<T> {
    std::fs::create_dir_all(dir)?;
    // the lock is on the file itself; it ends with the handle, also when the process dies
    let mut file: File =
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("budget.json"))?;
    file.lock()?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    // a process killed while writing leaves broken JSON; its entries were running jobs of this machine
    let mut ledger: Ledger = match serde_json::from_str(&text) {
        Ok(l) => l,
        Err(_) if text.trim().is_empty() => Ledger::default(),
        Err(_) => std::fs::read_to_string(dir.join("budget.backup.json"))
            .ok()
            .and_then(|b| serde_json::from_str(&b).ok())
            .unwrap_or_default(),
    };
    let out = f(&mut ledger);
    let new = serde_json::to_string_pretty(&ledger)?;
    if new != text {
        let _ = std::fs::write(dir.join("budget.backup.json"), &new);
        file.seek(std::io::SeekFrom::Start(0))?;
        file.write_all(new.as_bytes())?;
        file.set_len(new.len() as u64)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("deming-budget-{}", Uuid::new_v4()))
    }

    fn req(ram_mb: u64, cpus: usize, pin: bool) -> BudgetRequest {
        BudgetRequest { label: "t".into(), ram_mb, cpus, pin }
    }

    const LIMITS: BudgetLimits = BudgetLimits { ram_mb: 1000, cpus: 4, min_free_ram_mb: 0 };

    #[tokio::test]
    async fn grants_within_the_limits_and_gives_back() {
        let d = dir();
        let b = MachineBudget::at(&d, LIMITS);
        let abort = AbortHandle::new();
        let a = b.reserve(req(600, 2, false), &abort, |_| {}).await.unwrap();
        assert_eq!(b.used().unwrap(), (600, 2));
        // a second process would see the same file: this budget object shares nothing with the first
        let other = MachineBudget::at(&d, LIMITS);
        let mut why = Vec::new();
        let wait = tokio::time::timeout(
            Duration::from_millis(700),
            other.reserve(req(600, 1, false), &abort, |w| why.push(w.to_string())),
        )
        .await;
        assert!(wait.is_err());
        assert_eq!(why.len(), 1, "{why:?}");
        drop(a);
        // the abandoned request left no ticket behind
        let c = other.reserve(req(1000, 9, false), &abort, |_| {}).await.unwrap();
        assert_eq!(b.used().unwrap().0, 1000);
        drop(c);
        assert_eq!(b.used().unwrap(), (0, 0));
        assert!(b.reserve(req(1001, 1, false), &abort, |_| {}).await.is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn pinned_sets_are_disjoint_and_dead_owners_are_dropped() {
        if logical_cpus() < 4 {
            return;
        }
        let d = dir();
        let b = MachineBudget::at(&d, LIMITS);
        let abort = AbortHandle::new();
        let x = b.reserve(req(1, 2, true), &abort, |_| {}).await.unwrap();
        let y = b.reserve(req(1, 2, true), &abort, |_| {}).await.unwrap();
        assert_eq!(x.cpus().unwrap().mask() & y.cpus().unwrap().mask(), 0);
        drop((x, y));
        with_ledger(&d, |l| {
            l.active.push(Entry {
                id: Uuid::new_v4(), label: "dead".into(), pid: std::process::id(), pid_start: 1, since: 0,
                ram_mb: 1000, cpus: 4, pinned: vec![0, 1, 2, 3],
            });
        })
        .unwrap();
        assert!(b.reserve(req(1000, 4, true), &abort, |_| {}).await.is_ok());
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn many_at_once_never_overbook() {
        let d = dir();
        let abort = AbortHandle::new();
        let max = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let (b, abort, max) = (MachineBudget::at(&d, LIMITS), abort.clone(), Arc::clone(&max));
            set.spawn(async move {
                let r = b.reserve(req(400, 1, false), &abort, |_| {}).await.unwrap();
                max.fetch_max(b.used().unwrap().0, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                drop(r);
            });
        }
        while let Some(r) = set.join_next().await {
            r.unwrap();
        }
        assert!(max.load(std::sync::atomic::Ordering::SeqCst) <= 800);
        let _ = std::fs::remove_dir_all(d);
    }
}
