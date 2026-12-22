//! Sets of logical CPUs that processes are pinned to.

/// Logical CPU numbers, ascending. Limited to the first 64 (one Windows processor group).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuSet(Vec<usize>);

impl CpuSet {
    /// Builds a set; duplicates and numbers above 63 are dropped.
    pub fn new(cpus: impl IntoIterator<Item = usize>) -> Self {
        let mut v: Vec<usize> = cpus.into_iter().filter(|c| *c < 64).collect();
        v.sort_unstable();
        v.dedup();
        Self(v)
    }

    /// The CPU numbers.
    pub fn cpus(&self) -> &[usize] {
        &self.0
    }

    /// Number of CPUs.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the set has no CPU.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Affinity bit mask.
    pub fn mask(&self) -> usize {
        self.0.iter().filter(|c| **c < usize::BITS as usize).fold(0, |m, c| m | (1 << c))
    }

    /// Moves up to `n` CPUs out of this set. Takes neighbours, which on SMT machines share a core.
    pub fn take(&mut self, n: usize) -> CpuSet {
        CpuSet(self.0.drain(..n.min(self.0.len())).collect())
    }

    /// Puts CPUs back.
    pub fn give_back(&mut self, other: &CpuSet) {
        *self = Self::new(self.0.iter().chain(&other.0).copied());
    }
}

/// Number of logical CPUs of this machine (at least 1).
pub fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_disjoint_neighbours_and_gives_them_back() {
        let mut free = CpuSet::new([3, 0, 1, 2, 2, 99]);
        let a = free.take(2);
        let b = free.take(8);
        assert_eq!((a.cpus(), b.cpus()), (&[0, 1][..], &[2, 3][..]));
        assert_eq!(a.mask() & b.mask(), 0);
        assert!(free.is_empty());
        free.give_back(&b);
        free.give_back(&a);
        assert_eq!(free.mask(), 0b1111);
    }
}
