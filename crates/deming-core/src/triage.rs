//! Tier 0–1 deterministic log normalization, error signature clustering, and compact LLM digests.
//!
//! Collapses thousands of repeated worker/server log lines into canonical templates keyed by a
//! stable 64-bit FNV-1a signature ID so downstream humans and AI agents pay ~200–500 tokens per run
//! instead of reading raw multi-megabyte logs.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const DEFAULT_MAX_SAMPLES: usize = 3;
const DEFAULT_MAX_SOURCES: usize = 8;
const MAX_SAMPLE_CHARS: usize = 240;

/// Normalized error/log cluster representing 1..N occurrences of the same template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LogCluster {
    /// Stable 8-hex-character signature ID derived from the canonicalized template.
    pub sig_id: String,
    /// Canonicalized template with dynamic tokens replaced (`<UUID>`, `<MS>`, `<NUM>`, `<HEX>`).
    pub template: String,
    /// Total number of raw lines collapsed into this cluster.
    pub count: u64,
    /// Sample source identifiers (capped to keep digests compact).
    pub sources: Vec<String>,
    /// Bounded representative raw lines (truncated to [`MAX_SAMPLE_CHARS`]).
    pub samples: Vec<String>,
}

/// Compact summary of clustered log output suitable for terminal output or LLM tool responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompactLogDigest {
    /// Total number of lines ingested.
    pub total_lines: u64,
    /// Total number of unique normalized signatures.
    pub unique_signatures: usize,
    /// Top clusters sorted by descending occurrence count.
    pub top_clusters: Vec<LogCluster>,
}

impl CompactLogDigest {
    /// Renders a tight markdown digest designed to stay within a few hundred tokens.
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Collapsed **{}** line(s) into **{}** unique signature(s):",
            self.total_lines, self.unique_signatures
        );
        for c in &self.top_clusters {
            let sources = if c.sources.is_empty() {
                String::new()
            } else {
                format!(" | src: {}", c.sources.join(", "))
            };
            let _ = writeln!(out, "- `[{}]` (x{}{}): `{}`", c.sig_id, c.count, sources, c.template);
            if let Some(sample) = c.samples.first() {
                let _ = writeln!(out, "  - sample: `{sample}`");
            }
        }
        out
    }
}

/// Streaming log clusterer that groups lines by canonical template signature in bounded memory.
#[derive(Debug, Clone)]
pub struct LogClusterer {
    total_lines: u64,
    max_samples: usize,
    max_sources: usize,
    clusters: HashMap<String, ClusterEntry>,
}

#[derive(Debug, Clone)]
struct ClusterEntry {
    template: String,
    count: u64,
    sources: BTreeSet<String>,
    samples: Vec<String>,
}

impl Default for LogClusterer {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_SAMPLES, DEFAULT_MAX_SOURCES)
    }
}

impl LogClusterer {
    /// Creates a new clusterer with bounded sample and source counts per signature.
    pub fn new(max_samples: usize, max_sources: usize) -> Self {
        Self {
            total_lines: 0,
            max_samples: max_samples.max(1),
            max_sources: max_sources.max(1),
            clusters: HashMap::new(),
        }
    }

    /// Ingests a single raw log line from `source` and folds it into its template cluster.
    pub fn push_line(&mut self, source: &str, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        self.total_lines = self.total_lines.saturating_add(1);

        let template = normalize_log_line(trimmed);
        let sig_id = signature_id(&template);

        let entry = self
            .clusters
            .entry(sig_id)
            .or_insert_with(|| ClusterEntry {
                template,
                count: 0,
                sources: BTreeSet::new(),
                samples: Vec::new(),
            });

        entry.count = entry.count.saturating_add(1);
        if !source.is_empty() && entry.sources.len() < self.max_sources {
            entry.sources.insert(source.to_string());
        }
        if entry.samples.len() < self.max_samples {
            entry.samples.push(truncate_chars(trimmed, MAX_SAMPLE_CHARS));
        }
    }

    /// Produces a compact digest containing up to `max_clusters` most frequent signatures.
    pub fn digest(&self, max_clusters: usize) -> CompactLogDigest {
        let mut clusters: Vec<LogCluster> = self
            .clusters
            .iter()
            .map(|(sig_id, e)| LogCluster {
                sig_id: sig_id.clone(),
                template: e.template.clone(),
                count: e.count,
                sources: e.sources.iter().cloned().collect(),
                samples: e.samples.clone(),
            })
            .collect();

        clusters.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.sig_id.cmp(&b.sig_id)));
        let unique_signatures = clusters.len();
        clusters.truncate(max_clusters);

        CompactLogDigest {
            total_lines: self.total_lines,
            unique_signatures,
            top_clusters: clusters,
        }
    }
}

/// Canonicalizes volatile tokens (timestamps, UUIDs, hex values, durations, numbers) so
/// identical failures across thousands of bots share one signature template.
pub fn normalize_log_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut first = true;

    for raw_tok in line.split_whitespace() {
        if !first {
            out.push(' ');
        }
        first = false;

        let tok = raw_tok.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '(' | ')' | '[' | ']'));
        let replacement = if looks_like_timestamp(tok) {
            "<TS>"
        } else if looks_like_uuid(tok) {
            "<UUID>"
        } else if tok.starts_with("0x") && tok.len() > 2 && tok[2..].bytes().all(|b| b.is_ascii_hexdigit()) {
            "<HEX>"
        } else if is_duration_token(tok) {
            "<MS>"
        } else if tok.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b'-') && tok.bytes().any(|b| b.is_ascii_digit()) {
            "<NUM>"
        } else if looks_like_worker_token(tok) {
            "<WORKER>"
        } else {
            raw_tok
        };

        out.push_str(replacement);
    }

    out
}

/// Computes a stable 8-hex-char FNV-1a signature ID for a canonicalized template.
pub fn signature_id(template: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in template.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", (hash ^ (hash >> 32)) as u32)
}

fn looks_like_timestamp(tok: &str) -> bool {
    let b = tok.as_bytes();
    // Matches HH:MM:SS(.fff) or YYYY-MM-DDTHH:MM:SS...
    (b.len() >= 8 && b[2] == b':' && b[5] == b':' && b[0].is_ascii_digit() && b[1].is_ascii_digit())
        || (b.len() >= 19 && b[4] == b'-' && b[7] == b'-' && (b[10] == b'T' || b[10] == b' '))
}

fn looks_like_uuid(tok: &str) -> bool {
    let b = tok.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn is_duration_token(tok: &str) -> bool {
    let Some(num) = tok
        .strip_suffix("ms")
        .or_else(|| tok.strip_suffix("us"))
        .or_else(|| tok.strip_suffix("ns"))
        .or_else(|| tok.strip_suffix('s'))
    else {
        return false;
    };
    !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && num.bytes().any(|b| b.is_ascii_digit())
}

fn looks_like_worker_token(tok: &str) -> bool {
    // Matches common indexed bot IDs such as Rust01, Rust042, worker_12, b0042.
    if let Some(rest) = tok.strip_prefix("Rust").or_else(|| tok.strip_prefix("rust")) {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(rest) = tok.strip_prefix("worker_") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(rest) = tok.strip_prefix('b') {
        return rest.len() >= 2 && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_repeated_worker_timeouts_into_one_signature() {
        let mut clusterer = LogClusterer::default();
        for i in 0..1000 {
            let line = format!(
                "[12:00:{:02}] Lease timeout after {}ms for Rust{:04} chunk 12,-34",
                i % 60,
                100 + i,
                i
            );
            clusterer.push_line(&format!("shard_{}", i % 4), &line);
        }
        clusterer.push_line("shard_0", "Connection reset by peer 0x7ff0ab12");

        let digest = clusterer.digest(10);
        assert_eq!(digest.total_lines, 1001);
        assert_eq!(digest.unique_signatures, 2);
        assert_eq!(digest.top_clusters[0].count, 1000);
        assert_eq!(digest.top_clusters[0].samples.len(), DEFAULT_MAX_SAMPLES);
        assert_eq!(digest.top_clusters[0].sources.len(), 4);

        let md = digest.render_markdown();
        assert!(md.contains("x1000"));
        assert!(md.contains("<WORKER>"));
        assert!(md.contains("<MS>"));
    }
}
