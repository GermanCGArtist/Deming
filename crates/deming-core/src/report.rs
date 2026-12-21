//! Structured Manhattan Rust bot execution, Fleet benchmark, and Suite reporting.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::events::RunStatus;
use crate::spec::{EngineMode, EngineSpec};

/// Execution telemetry and verification outcome for a single Manhattan worker identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotWorkerReport {
    pub worker: String,
    pub engine_id: String,
    pub mode: EngineMode,
    pub ready: bool,
    pub fleet_welcomed: bool,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<String>,
    pub leases_claimed: u32,
    pub chunks_completed: u32,
    pub chunks_accepted: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suite_cases_run: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Execution telemetry and verification outcome for one `manhattan-engine` process group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EngineGroupReport {
    pub engine_id: String,
    pub mode: EngineMode,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub workers: Vec<BotWorkerReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Parsed `FLEET_BENCH_RESULT` outcome emitted by the Manhattan Fleet benchmark bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FleetBenchReport {
    pub scenario: String,
    pub passed: bool,
    pub detail: String,
}

/// Parsed `SUITE_RESULT` entry emitted by the Manhattan suite server bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuiteCaseReport {
    pub id: String,
    pub family: String,
    pub passed: bool,
    pub script_pass: bool,
    pub checks: String,
    pub elapsed_ms: i64,
    pub blocks_moved: i64,
    pub stuck_count: i64,
    pub interrupts_handled: i64,
    pub deaths: i64,
    pub reason: String,
}

/// Per-family pass/fail rollup for a Manhattan suite batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuiteFamilySummary {
    pub family: String,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
}

/// Aggregated summary of a Manhattan suite run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuiteBatchReport {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    /// Pass rate in basis points (`0..=10_000`, where `10_000` equals `100.00%`).
    pub pass_rate_bps: u32,
    pub cases: Vec<SuiteCaseReport>,
    pub families: Vec<SuiteFamilySummary>,
}

impl SuiteBatchReport {
    /// Returns the pass rate percentage rounded to 2 decimal places.
    pub fn pass_rate_pct(&self) -> f64 {
        f64::from(self.pass_rate_bps) / 100.0
    }

    /// Builds a [`SuiteBatchReport`] from an explicit list of [`SuiteCaseReport`] entries.
    pub fn from_cases(cases: Vec<SuiteCaseReport>) -> Self {
        let mut fam_map: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let mut passed = 0usize;
        for case in &cases {
            let entry = fam_map.entry(case.family.clone()).or_insert((0, 0));
            entry.0 += 1;
            if case.passed {
                entry.1 += 1;
                passed += 1;
            }
        }
        let total = cases.len();
        let failed = total.saturating_sub(passed);
        let pass_rate_bps = compute_pass_rate_bps(passed, total);
        let families = fam_map
            .into_iter()
            .map(|(family, (ftotal, fpassed))| SuiteFamilySummary {
                family,
                total: ftotal,
                passed: fpassed,
                failed: ftotal.saturating_sub(fpassed),
            })
            .collect();
        Self {
            total,
            passed,
            failed,
            pass_rate_bps,
            cases,
            families,
        }
    }
}

/// Combined Manhattan Rust bot, Fleet benchmark, and Suite report for a Deming run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManhattanRunReport {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<EngineGroupReport>,
    pub total_workers: usize,
    pub passed_workers: usize,
    pub total_chunks_completed: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bench_results: Vec<FleetBenchReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite: Option<SuiteBatchReport>,
}

impl ManhattanRunReport {
    /// Builds a [`ManhattanRunReport`] if any engine groups, Fleet benchmarks, or suite results exist.
    pub fn from_parts(engines: Vec<EngineGroupReport>, server_logs: &[String]) -> Option<Self> {
        let bench_results = parse_fleet_bench_results(server_logs);
        let suite = parse_suite_results(server_logs);
        if engines.is_empty() && bench_results.is_empty() && suite.is_none() {
            return None;
        }
        let total_workers: usize = engines.iter().map(|e| e.workers.len()).sum();
        let passed_workers: usize = engines
            .iter()
            .flat_map(|e| e.workers.iter())
            .filter(|w| w.passed)
            .count();
        let total_chunks_completed: u32 = engines
            .iter()
            .flat_map(|e| e.workers.iter())
            .map(|w| w.chunks_completed)
            .sum();

        Some(Self {
            engines,
            total_workers,
            passed_workers,
            total_chunks_completed,
            bench_results,
            suite,
        })
    }

    /// Renders a Markdown report suitable for saving to disk or returning to AI agents.
    pub fn render_markdown(&self, run_id: Uuid, job_name: &str, status: RunStatus) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Manhattan Rust Bot Report: {job_name}");
        let _ = writeln!(out);
        let _ = writeln!(out, "- **Run ID:** `{run_id}`");
        let _ = writeln!(out, "- **Status:** `{status:?}`");
        let _ = writeln!(
            out,
            "- **Workers Passed:** {}/{}",
            self.passed_workers, self.total_workers
        );
        let _ = writeln!(
            out,
            "- **Total Chunks Completed:** {}",
            self.total_chunks_completed
        );

        if !self.engines.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "## Engine Workers");
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "| Engine | Worker | Mode | Ready | Fleet | Chunks | Lease | Status |"
            );
            let _ = writeln!(
                out,
                "| --- | --- | --- | :---: | :---: | ---: | --- | --- |"
            );
            for eng in &self.engines {
                for w in &eng.workers {
                    let status_txt = if w.passed {
                        "PASS".to_string()
                    } else if let Some(ref err) = w.error {
                        format!("FAIL ({})", escape_md_cell(err))
                    } else if let Some(ref reason) = eng.reason {
                        format!("FAIL ({})", escape_md_cell(reason))
                    } else {
                        "FAIL".to_string()
                    };
                    let lease_txt = w.lease.as_deref().unwrap_or("-");
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} | {} | {} | {} | {} |",
                        escape_md_cell(&w.engine_id),
                        escape_md_cell(&w.worker),
                        w.mode.as_cli_arg(),
                        if w.ready { "yes" } else { "no" },
                        if w.fleet_welcomed { "yes" } else { "no" },
                        w.chunks_completed,
                        escape_md_cell(lease_txt),
                        status_txt
                    );
                }
            }
        }

        if !self.bench_results.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "## Fleet Benchmarks");
            let _ = writeln!(out);
            let _ = writeln!(out, "| Scenario | Pass | Detail |");
            let _ = writeln!(out, "| --- | :---: | --- |");
            for b in &self.bench_results {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} |",
                    escape_md_cell(&b.scenario),
                    if b.passed { "yes" } else { "no" },
                    escape_md_cell(&b.detail)
                );
            }
        }

        if let Some(ref suite) = self.suite {
            let _ = writeln!(out);
            let _ = writeln!(out, "## Suite Results");
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "- **Total:** {} | **Passed:** {} ({:.2}%) | **Failed:** {}",
                suite.total,
                suite.passed,
                suite.pass_rate_pct(),
                suite.failed
            );
            if !suite.families.is_empty() {
                let _ = writeln!(out);
                let _ = writeln!(out, "| Family | Passed | Failed | Total |");
                let _ = writeln!(out, "| --- | ---: | ---: | ---: |");
                for fam in &suite.families {
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} |",
                        escape_md_cell(&fam.family),
                        fam.passed,
                        fam.failed,
                        fam.total
                    );
                }
            }
            let failed_cases: Vec<&SuiteCaseReport> =
                suite.cases.iter().filter(|c| !c.passed).collect();
            if !failed_cases.is_empty() {
                let _ = writeln!(out);
                let _ = writeln!(out, "### Failed Suite Cases");
                let _ = writeln!(out);
                let _ = writeln!(out, "| Case | Family | Checks | Reason |");
                let _ = writeln!(out, "| --- | --- | --- | --- |");
                for c in failed_cases {
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} |",
                        escape_md_cell(&c.id),
                        escape_md_cell(&c.family),
                        escape_md_cell(&c.checks),
                        escape_md_cell(&c.reason)
                    );
                }
            }
        }

        out
    }

    /// Renders a compact terminal summary for CLI printing.
    pub fn render_text_summary(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Manhattan Bots: {}/{} worker(s) passed, {} chunk(s) completed",
            self.passed_workers, self.total_workers, self.total_chunks_completed
        );
        for eng in &self.engines {
            let state = if eng.passed { "PASS" } else { "FAIL" };
            let _ = writeln!(
                out,
                "  Engine {} [{}]: {} ({} worker(s){})",
                eng.engine_id,
                eng.mode.as_cli_arg(),
                state,
                eng.workers.len(),
                eng.reason
                    .as_deref()
                    .map(|r| format!(", {r}"))
                    .unwrap_or_default()
            );
            for w in &eng.workers {
                let _ = writeln!(
                    out,
                    "    - {}: {} ready={} fleet={} chunks={} lease={}",
                    w.worker,
                    if w.passed { "PASS" } else { "FAIL" },
                    w.ready,
                    w.fleet_welcomed,
                    w.chunks_completed,
                    w.lease.as_deref().unwrap_or("-")
                );
            }
        }
        for b in &self.bench_results {
            let _ = writeln!(
                out,
                "  Bench {}: {} ({})",
                b.scenario,
                if b.passed { "PASS" } else { "FAIL" },
                b.detail
            );
        }
        if let Some(ref suite) = self.suite {
            let _ = writeln!(
                out,
                "  Suite: {}/{} passed ({:.2}%), {} failed",
                suite.passed,
                suite.total,
                suite.pass_rate_pct(),
                suite.failed
            );
        }
        out
    }
}

/// Streaming parser and verifier for JSON-line events emitted by `manhattan-engine`.
///
/// Processes lines incrementally in O(workers) memory without buffering raw stdout.
#[derive(Debug, Clone)]
pub struct EngineOutputAccumulator {
    engine_id: String,
    mode: EngineMode,
    require_fleet: bool,
    require_lease: bool,
    workers: Vec<BotWorkerReport>,
    index_by_name: HashMap<String, usize>,
    pending: HashSet<String>,
    verification_error: Option<String>,
}

impl EngineOutputAccumulator {
    /// Creates a new accumulator initialized from an [`EngineSpec`].
    pub fn new(spec: &EngineSpec) -> Self {
        let mode = spec.resolved_mode();
        let require_fleet = spec.effective_require_fleet();
        let require_lease = spec.effective_require_lease();

        let workers: Vec<BotWorkerReport> = spec
            .workers
            .iter()
            .map(|name| BotWorkerReport {
                worker: name.clone(),
                engine_id: spec.id.clone(),
                mode,
                ready: false,
                fleet_welcomed: false,
                passed: false,
                lease: None,
                leases_claimed: 0,
                chunks_completed: 0,
                chunks_accepted: 0,
                suite_cases_run: Vec::new(),
                error: None,
            })
            .collect();

        let index_by_name: HashMap<String, usize> = workers
            .iter()
            .enumerate()
            .map(|(i, w)| (w.worker.clone(), i))
            .collect();

        let pending: HashSet<String> = spec.workers.iter().cloned().collect();

        Self {
            engine_id: spec.id.clone(),
            mode,
            require_fleet,
            require_lease,
            workers,
            index_by_name,
            pending,
            verification_error: None,
        }
    }

    /// Consumes a single stdout line, updating worker state and verification flags inline.
    pub fn push_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            return;
        }
        let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
            return;
        };
        let Some(event_name) = event.get("event").and_then(Value::as_str) else {
            return;
        };
        let Some(worker_name) = event.get("worker").and_then(Value::as_str) else {
            return;
        };

        match event_name {
            "ready" => {
                if let Some(&idx) = self.index_by_name.get(worker_name) {
                    self.workers[idx].ready = true;
                }
            }
            "lease_claimed" => {
                if let Some(&idx) = self.index_by_name.get(worker_name) {
                    self.workers[idx].leases_claimed =
                        self.workers[idx].leases_claimed.saturating_add(1);
                    if let Some(key) = event.get("chunkKey").and_then(Value::as_str) {
                        self.workers[idx].lease = Some(key.to_string());
                    }
                }
            }
            "chunk_done" => {
                if let Some(&idx) = self.index_by_name.get(worker_name) {
                    self.workers[idx].chunks_completed =
                        self.workers[idx].chunks_completed.saturating_add(1);
                    if event.get("accepted").and_then(Value::as_bool) == Some(true) {
                        self.workers[idx].chunks_accepted =
                            self.workers[idx].chunks_accepted.saturating_add(1);
                    }
                }
            }
            "suite_run" => {
                if let Some(&idx) = self.index_by_name.get(worker_name) {
                    if let Some(case_id) = event.get("caseId").and_then(Value::as_str) {
                        self.workers[idx].suite_cases_run.push(case_id.to_string());
                    }
                }
            }
            "worker_done" => {
                if let Some(&idx) = self.index_by_name.get(worker_name) {
                    if let Some(chunks) = event.get("chunks").and_then(Value::as_u64) {
                        self.workers[idx].chunks_completed =
                            self.workers[idx].chunks_completed.max(chunks as u32);
                    }
                }
            }
            "probe_passed" => {
                let Some(&idx) = self.index_by_name.get(worker_name) else {
                    if self.verification_error.is_none() {
                        self.verification_error =
                            Some(format!("unexpected worker result {worker_name}"));
                    }
                    return;
                };
                if !self.pending.remove(worker_name) {
                    let msg = format!("unexpected worker result {worker_name}");
                    self.workers[idx].error = Some(msg.clone());
                    if self.verification_error.is_none() {
                        self.verification_error = Some(msg);
                    }
                    return;
                }

                let lease = event
                    .get("lease")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(ref l) = lease {
                    self.workers[idx].lease = Some(l.clone());
                }
                let fleet_ok = event.get("fleet").and_then(Value::as_bool) == Some(true);
                self.workers[idx].fleet_welcomed = fleet_ok;
                if let Some(chunks) = event.get("chunks").and_then(Value::as_u64) {
                    self.workers[idx].chunks_completed =
                        self.workers[idx].chunks_completed.max(chunks as u32);
                }

                if self.require_lease
                    && !lease
                        .as_deref()
                        .is_some_and(|s| s.starts_with("clear/"))
                {
                    let msg = "missing worker lease".to_string();
                    self.workers[idx].error = Some(msg.clone());
                    if self.verification_error.is_none() {
                        self.verification_error = Some(msg);
                    }
                    return;
                }
                if self.require_fleet && !fleet_ok {
                    let msg = "missing Fleet welcome".to_string();
                    self.workers[idx].error = Some(msg.clone());
                    if self.verification_error.is_none() {
                        self.verification_error = Some(msg);
                    }
                    return;
                }
                self.workers[idx].passed = true;
            }
            _ => {}
        }
    }

    /// Finalizes the accumulated state into an [`EngineGroupReport`] and pass/fail outcome.
    pub fn finish(
        mut self,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
        error_override: Option<String>,
    ) -> (EngineGroupReport, Result<(), String>) {
        if let Some(err) = error_override {
            self.verification_error = Some(err);
        }

        if self.verification_error.is_none() && !self.pending.is_empty() {
            let mut missing: Vec<String> = self.pending.into_iter().collect();
            missing.sort();
            for w in &mut self.workers {
                if missing.contains(&w.worker) && w.error.is_none() {
                    w.error = Some("missing probe_passed event".to_string());
                }
            }
            self.verification_error = Some(format!("missing worker results: {missing:?}"));
        }

        let passed = self.verification_error.is_none();
        let group = EngineGroupReport {
            engine_id: self.engine_id,
            mode: self.mode,
            passed,
            exit_code,
            duration_ms,
            workers: self.workers,
            reason: self.verification_error.clone(),
        };

        match self.verification_error {
            Some(err) => (group, Err(err)),
            None => (group, Ok(())),
        }
    }
}

/// Parses JSON-line events emitted by `manhattan-engine` and verifies worker completion rules.
pub fn parse_engine_output(
    spec: &EngineSpec,
    output: &str,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    error_override: Option<String>,
) -> (EngineGroupReport, Result<(), String>) {
    let mut acc = EngineOutputAccumulator::new(spec);
    for line in output.lines() {
        acc.push_line(line);
    }
    acc.finish(exit_code, duration_ms, error_override)
}

/// Parses `FLEET_BENCH_RESULT` lines from dedicated server logs.
pub fn parse_fleet_bench_results(server_logs: &[String]) -> Vec<FleetBenchReport> {
    let mut out = Vec::new();
    for line in server_logs {
        let Some(idx) = line.find("FLEET_BENCH_RESULT ") else {
            continue;
        };
        let rest = line[idx + "FLEET_BENCH_RESULT ".len()..].trim();
        let mut scenario = None;
        let mut passed = None;
        let mut detail_parts = Vec::new();
        for tok in rest.split_whitespace() {
            if let Some(val) = tok.strip_prefix("scenario=") {
                if scenario.is_none() {
                    scenario = Some(val.to_string());
                    continue;
                }
            }
            if let Some(val) = tok.strip_prefix("pass=") {
                if passed.is_none() {
                    passed = Some(val == "true");
                    continue;
                }
            }
            detail_parts.push(tok);
        }
        if let (Some(scenario), Some(passed)) = (scenario, passed) {
            out.push(FleetBenchReport {
                scenario,
                passed,
                detail: detail_parts.join(" "),
            });
        }
    }
    out
}

/// Parses `SUITE_RESULT` (and fallback `SUITE_BATCH_DONE`) lines from dedicated server logs.
pub fn parse_suite_results(server_logs: &[String]) -> Option<SuiteBatchReport> {
    let mut cases = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut batch_totals: Option<(usize, usize, usize)> = None;

    for line in server_logs {
        if let Some(idx) = line.find("SUITE_RESULT ") {
            if let Some(case) = parse_suite_result_line(&line[idx..]) {
                if seen_ids.insert(case.id.clone()) {
                    cases.push(case);
                }
            }
        } else if let Some(idx) = line.find("SUITE_BATCH_DONE ") {
            batch_totals = parse_suite_batch_done(&line[idx..]);
        }
    }

    if !cases.is_empty() {
        return Some(SuiteBatchReport::from_cases(cases));
    }

    batch_totals.map(|(total, passed, failed)| SuiteBatchReport {
        total,
        passed,
        failed,
        pass_rate_bps: compute_pass_rate_bps(passed, total),
        cases: Vec::new(),
        families: Vec::new(),
    })
}

fn parse_suite_result_line(slice: &str) -> Option<SuiteCaseReport> {
    let rest = slice.strip_prefix("SUITE_RESULT ")?;
    let (head, reason) = match rest.find("reason=") {
        Some(idx) => (&rest[..idx], rest[idx + "reason=".len()..].trim().to_string()),
        None => (rest, String::new()),
    };

    let mut id = None;
    let mut family = None;
    let mut passed = None;
    let mut script_pass = None;
    let mut checks = None;
    let mut elapsed_ms = None;
    let mut blocks_moved = None;
    let mut stuck_count = None;
    let mut interrupts_handled = None;
    let mut deaths = None;

    for tok in head.split_whitespace() {
        if let Some(v) = tok.strip_prefix("id=") {
            id = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("family=") {
            family = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("pass=") {
            passed = Some(v == "true");
        } else if let Some(v) = tok.strip_prefix("script_pass=") {
            script_pass = Some(v == "true");
        } else if let Some(v) = tok.strip_prefix("checks=") {
            checks = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("elapsed_ms=") {
            elapsed_ms = v.parse::<i64>().ok();
        } else if let Some(v) = tok.strip_prefix("blocks_moved=") {
            blocks_moved = v.parse::<i64>().ok();
        } else if let Some(v) = tok.strip_prefix("stuck_count=") {
            stuck_count = v.parse::<i64>().ok();
        } else if let Some(v) = tok.strip_prefix("interrupts_handled=") {
            interrupts_handled = v.parse::<i64>().ok();
        } else if let Some(v) = tok.strip_prefix("deaths=") {
            deaths = v.parse::<i64>().ok();
        }
    }

    Some(SuiteCaseReport {
        id: id?,
        family: family?,
        passed: passed?,
        script_pass: script_pass.unwrap_or(false),
        checks: checks.unwrap_or_else(|| "0/0".to_string()),
        elapsed_ms: elapsed_ms.unwrap_or(-1),
        blocks_moved: blocks_moved.unwrap_or(0),
        stuck_count: stuck_count.unwrap_or(0),
        interrupts_handled: interrupts_handled.unwrap_or(0),
        deaths: deaths.unwrap_or(0),
        reason,
    })
}

fn parse_suite_batch_done(slice: &str) -> Option<(usize, usize, usize)> {
    let rest = slice.strip_prefix("SUITE_BATCH_DONE ")?;
    let mut total = None;
    let mut passed = None;
    let mut failed = None;
    for tok in rest.split_whitespace() {
        if let Some(v) = tok.strip_prefix("total=") {
            total = v.parse::<usize>().ok();
        } else if let Some(v) = tok.strip_prefix("passed=") {
            passed = v.parse::<usize>().ok();
        } else if let Some(v) = tok.strip_prefix("failed=") {
            failed = v.parse::<usize>().ok();
        }
    }
    Some((total?, passed?, failed?))
}

fn compute_pass_rate_bps(passed: usize, total: usize) -> u32 {
    if total == 0 {
        0
    } else {
        ((passed as u64 * 10_000 + (total as u64 / 2)) / total as u64) as u32
    }
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker_spec() -> EngineSpec {
        EngineSpec {
            id: "engine_a".to_string(),
            workers: vec!["Rust01".to_string(), "Rust02".to_string()],
            require_fleet: true,
            require_lease: false,
            mode: Some(EngineMode::Worker),
            binary_path: None,
            ram_mb: None,
            worker_timeout_secs: None,
            env: BTreeMap::new(),
        }
    }

    #[test]
    fn parses_worker_telemetry_and_bench_and_suite_results() {
        let log = [
            r#"{"event":"ready","worker":"Rust01","chunk":true}"#,
            r#"{"event":"ready","worker":"Rust02","chunk":true}"#,
            r#"{"event":"lease_claimed","worker":"Rust01","jobId":"j1","chunkKey":"clear/8,8","epoch":1}"#,
            r#"{"event":"chunk_done","worker":"Rust01","chunkKey":"clear/8,8","accepted":true}"#,
            r#"{"event":"suite_run","worker":"Rust01","caseId":"clear_box/01"}"#,
            r#"{"event":"worker_done","worker":"Rust01","chunks":3}"#,
            r#"{"event":"probe_passed","worker":"Rust01","fleet":true,"chunks":3}"#,
            r#"{"event":"worker_done","worker":"Rust02","chunks":2}"#,
            r#"{"event":"probe_passed","worker":"Rust02","fleet":true,"chunks":2}"#,
        ]
        .join("\n");

        let (group, res) = parse_engine_output(&worker_spec(), &log, Some(0), Some(1500), None);
        assert!(res.is_ok());
        assert!(group.passed);
        assert_eq!(group.workers[0].chunks_completed, 3);
        assert_eq!(group.workers[0].chunks_accepted, 1);
        assert_eq!(group.workers[0].leases_claimed, 1);
        assert_eq!(group.workers[0].lease.as_deref(), Some("clear/8,8"));
        assert_eq!(group.workers[0].suite_cases_run, vec!["clear_box/01"]);
        assert_eq!(group.workers[1].chunks_completed, 2);

        let server_logs = vec![
            "[Server] FLEET_BENCH_RESULT scenario=rust_clear_4 pass=true chunks=9 secs=12 bots=4 ok".to_string(),
            "[Server] SUITE_RESULT id=clear_box/01 family=clear_box pass=true script_pass=true checks=4/4 elapsed_ms=1200 blocks_moved=10 stuck_count=0 interrupts_handled=0 deaths=0 reason=ok".to_string(),
            "[Server] SUITE_RESULT id=clear_wet/02 family=clear_wet pass=false script_pass=false checks=1/3 elapsed_ms=5000 blocks_moved=2 stuck_count=1 interrupts_handled=0 deaths=0 reason=water leak".to_string(),
        ];

        let report = ManhattanRunReport::from_parts(vec![group], &server_logs).unwrap();
        assert_eq!(report.total_workers, 2);
        assert_eq!(report.passed_workers, 2);
        assert_eq!(report.total_chunks_completed, 5);
        assert_eq!(report.bench_results.len(), 1);
        assert_eq!(report.bench_results[0].scenario, "rust_clear_4");
        assert!(report.bench_results[0].passed);
        let suite = report.suite.as_ref().unwrap();
        assert_eq!(suite.total, 2);
        assert_eq!(suite.passed, 1);
        assert_eq!(suite.failed, 1);
        assert_eq!(suite.pass_rate_bps, 5000);
        assert_eq!(suite.cases[1].reason, "water leak");

        let md = report.render_markdown(Uuid::nil(), "rust-test", RunStatus::Failed);
        assert!(md.contains("Manhattan Rust Bot Report: rust-test"));
        assert!(md.contains("Rust01"));
        assert!(md.contains("rust_clear_4"));
        assert!(md.contains("clear_wet/02"));
        assert!(md.contains("water leak"));
    }

    #[test]
    fn rejects_missing_duplicate_and_missing_lease_or_fleet() {
        let mut spec = worker_spec();
        spec.require_lease = true;
        spec.mode = Some(EngineMode::LeaseProbe);

        let missing_lease = r#"{"event":"probe_passed","worker":"Rust01","fleet":true}"#;
        let (g1, r1) = parse_engine_output(&spec, missing_lease, Some(0), None, None);
        assert!(r1.is_err());
        assert!(!g1.passed);

        let dup = [
            r#"{"event":"probe_passed","worker":"Rust01","fleet":true,"lease":"clear/8,8"}"#,
            r#"{"event":"probe_passed","worker":"Rust01","fleet":true,"lease":"clear/8,8"}"#,
        ]
        .join("\n");
        let (g2, r2) = parse_engine_output(&spec, &dup, Some(0), None, None);
        assert!(r2.is_err());
        assert!(!g2.passed);
    }
}
