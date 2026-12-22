//! What this machine has left, and what else runs on it.

use std::path::Path;

use deming_core::{DemingError, Result};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

fn system() -> Result<System> {
    System::new().map_err(|e| DemingError::Other(format!("cannot read the state of this machine: {e:?}")))
}

/// Physical memory that is free right now, in MiB.
pub fn available_ram_mb() -> Result<u64> {
    let mut sys = system()?;
    sys.refresh_memory();
    Ok(sys.available_memory() / (1024 * 1024))
}

/// Bytes this user can still write on the volume that holds `path` (or its nearest existing parent).
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    let path = crate::absolutize_path(path);
    let existing = path.ancestors().find(|p| p.exists())?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = existing.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &raw mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }
    #[cfg(not(windows))]
    {
        let _ = existing;
        None
    }
}

/// Start time of a running process (seconds since 1970): with the id it names one process for good.
/// `None` when no such process runs.
pub fn process_start(pid: u32) -> Result<Option<u64>> {
    let mut sys = system()?;
    let pid = Pid::from_u32(pid);
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
    Ok(sys.process(pid).map(sysinfo::Process::start_time))
}

/// A process that competes with a measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rival {
    pub pid: u32,
    pub name: String,
    pub what: &'static str,
}

/// Manhattan Engines and dedicated Minecraft servers on this machine that no Deming process
/// started: those that Deming runs are limited by the shared budget.
pub fn rivals() -> Result<Vec<Rival>> {
    let mut sys = system()?;
    let kind = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    let by_deming = |p: &sysinfo::Process| {
        p.parent().is_some_and(|pp| {
            pp.as_u32() == std::process::id()
                || sys.process(pp).is_some_and(|q| q.name().to_string_lossy().to_lowercase().starts_with("deming"))
        })
    };
    let mut out: Vec<Rival> = sys
        .processes()
        .values()
        .filter(|p| !by_deming(p))
        .filter_map(|p| {
            let name = p.name().to_string_lossy().to_lowercase();
            let cmd = || p.cmd().iter().map(|a| a.to_string_lossy().to_lowercase()).collect::<Vec<_>>();
            let what = if name.starts_with("manhattan-engine") {
                "Manhattan Engine"
            } else if name.starts_with("java") && cmd().iter().any(|a| a == "nogui" || a == "--nogui") {
                "Minecraft server"
            } else {
                return None;
            };
            Some(Rival { pid: p.pid().as_u32(), name, what })
        })
        .collect();
    out.sort_by_key(|r| r.pid);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_this_machine() {
        assert!(available_ram_mb().unwrap() > 0);
        let start = process_start(std::process::id()).unwrap().unwrap();
        assert!(start > 1_600_000_000);
        #[cfg(windows)]
        assert!(free_disk_bytes(&std::env::temp_dir().join("not/there")).unwrap() > 0);
    }
}
