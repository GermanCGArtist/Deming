//! Shared parts of the fake programs. They speak just enough of Manhattan's protocols to test Deming.

use std::io::Write;
use std::path::PathBuf;

/// An environment variable parsed, or `default`.
pub fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Prints one line and flushes. A closed pipe ends the program, as it would the real one.
pub fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(9);
    }
}

/// Leaves a file named after this process, so that a test can check that it is gone.
pub fn leave_pid(kind: &str) {
    if let Some(dir) = std::env::var_os("FAKE_PID_DIR").map(PathBuf::from) {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(format!("{kind}-{}", std::process::id())), "");
    }
}

/// `true` for the first `n` callers that share this directory.
pub fn first_n(dir: &str, n: u32) -> bool {
    let _ = std::fs::create_dir_all(dir);
    (0..n).any(|i| {
        std::fs::OpenOptions::new().write(true).create_new(true).open(PathBuf::from(dir).join(i.to_string())).is_ok()
    })
}

/// SplitMix64.
pub struct Rng(pub u64);

impl Rng {
    /// Seeded from the clock and the process id.
    pub fn from_time() -> Self {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        Self(t ^ (u64::from(std::process::id()) << 32))
    }

    pub fn bits(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// In `0..1`.
    pub fn unit(&mut self) -> f64 {
        (self.bits() >> 11) as f64 / (1u64 << 53) as f64
    }
}
