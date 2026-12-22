//! Bounded in-memory log: the newest lines plus every line that decides a result.

use std::collections::VecDeque;

use deming_core::TestCompletionRule;
use regex::RegexSet;

/// Newest lines kept in memory. The complete log is on disk.
const TAIL_LINES: usize = 4_000;
/// Kept result lines; far above the largest suite (3,076 cases, each logged twice).
const KEPT_LINES: usize = 100_000;

/// Keeps the last [`TAIL_LINES`] lines and all lines that match a completion rule.
#[derive(Debug)]
pub struct LogBuffer {
    tail: VecDeque<(u64, String)>,
    kept: Vec<(u64, String)>,
    keep: RegexSet,
    seq: u64,
    dropped: u64,
    lost_kept: u64,
}

impl LogBuffer {
    /// Creates a buffer that never drops a line `rule` could match (up to a very large cap).
    pub fn new(rule: Option<&TestCompletionRule>) -> Self {
        let mut patterns = Vec::new();
        if let Some(rule) = rule {
            collect_patterns(rule, &mut patterns);
        }
        Self {
            tail: VecDeque::new(),
            kept: Vec::new(),
            // an invalid pattern is reported when the rule is evaluated
            keep: RegexSet::new(&patterns).unwrap_or_else(|_| RegexSet::empty()),
            seq: 0,
            dropped: 0,
            lost_kept: 0,
        }
    }

    /// Appends one line.
    pub fn push(&mut self, line: String) {
        self.seq += 1;
        self.tail.push_back((self.seq, line));
        if self.tail.len() > TAIL_LINES {
            let Some((seq, old)) = self.tail.pop_front() else { return };
            if !self.keep.is_match(&old) {
                self.dropped += 1;
            } else if self.kept.len() < KEPT_LINES {
                self.kept.push((seq, old));
            } else {
                self.lost_kept += 1;
            }
        }
    }

    /// Kept lines followed by the tail, in log order.
    pub fn snapshot(&self) -> Vec<String> {
        self.kept.iter().chain(self.tail.iter()).map(|(_, l)| l.clone()).collect()
    }

    /// Like [`Self::snapshot`], with a first line that says how much is missing.
    pub fn snapshot_with_note(&self) -> Vec<String> {
        let mut lines = self.snapshot();
        if self.dropped().0 > 0 {
            lines.insert(0, format!("[deming] {} earlier lines left out, see latest.log", self.dropped().0));
        }
        lines
    }

    /// Lines no longer in memory, and how many of them a completion rule could have matched.
    pub fn dropped(&self) -> (u64, u64) {
        (self.dropped + self.lost_kept, self.lost_kept)
    }
}

fn collect_patterns(rule: &TestCompletionRule, out: &mut Vec<String>) {
    match rule {
        TestCompletionRule::LogPattern { success_regex, failure_regex } => {
            out.push(success_regex.clone());
            out.extend(failure_regex.clone());
        }
        TestCompletionRule::Composite(rules) => rules.iter().for_each(|r| collect_patterns(r, out)),
        TestCompletionRule::ExitCodeZero | TestCompletionRule::GameTestReport { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_bounded_and_keeps_result_lines() {
        let rule = TestCompletionRule::Composite(vec![TestCompletionRule::LogPattern {
            success_regex: "DONE".into(),
            failure_regex: Some("FATAL".into()),
        }]);
        let mut buf = LogBuffer::new(Some(&rule));
        buf.push("early DONE".into());
        buf.push("noise".into());
        for i in 0..TAIL_LINES * 3 {
            buf.push(format!("line {i}"));
        }
        let snap = buf.snapshot();
        assert_eq!(snap.len(), TAIL_LINES + 1);
        assert_eq!(snap[0], "early DONE");
        assert_eq!(buf.dropped().1, 0);
        assert_eq!(buf.dropped().0, (TAIL_LINES * 2 + 1) as u64);
    }
}
