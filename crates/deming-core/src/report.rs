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
    /// How often the process was started again.
    #[serde(default)]
    pub restarts: u32,
}

/// Parsed `FLEET_BENCH_RESULT` outcome emitted by the Manhattan Fleet benchmark bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FleetBenchReport {
    pub scenario: String,
    pub passed: bool,
    pub detail: String,
}

/// Parsed suite case result. Values the bridge did not report are `None`, never `0` or `-1`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuiteCaseReport {
    pub id: String,
    pub family: String,
    pub passed: bool,
    #[serde(default)]
    pub script_pass: Option<bool>,
    #[serde(default)]
    pub checks: Option<String>,
    #[serde(default, deserialize_with = "non_negative")]
    pub elapsed_ms: Option<i64>,
    #[serde(default, deserialize_with = "non_negative")]
    pub blocks_moved: Option<i64>,
    #[serde(default, deserialize_with = "non_negative")]
    pub stuck_count: Option<i64>,
    #[serde(default, deserialize_with = "non_negative")]
    pub interrupts_handled: Option<i64>,
    #[serde(default, deserialize_with = "non_negative")]
    pub deaths: Option<i64>,
    pub reason: String,
    /// The harness could not judge the case (bot offline, setup failed, never reached): not a Manhattan failure.
    #[serde(default)]
    pub infra: bool,
}

/// Older bridges and archives write `-1` for "not measured".
fn non_negative<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(Option::<i64>::deserialize(d)?.filter(|v| *v >= 0))
}

/// Whether a failed case's reason says that the harness, not Manhattan, failed.
///
/// Same rule as Manhattan's `report.py` (`is_infra`), plus cases without any result.
pub fn is_infra_reason(reason: &str) -> bool {
    ["setup failed", "no game log", "never reached", "missing from server log"]
        .iter()
        .any(|m| reason.contains(m))
}

/// One `REAL_TASK` line: the end check of one task of a real Fleet job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RealTaskReport {
    pub task: String,
    pub passed: bool,
    /// Every `key=value` of the line, as text.
    pub fields: BTreeMap<String, String>,
}

/// Outcome of one real Fleet job (`REAL_RESULT`, with its `REAL_TASK` lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RealJobReport {
    pub passed: bool,
    /// Why the job ended (`end=`), e.g. `COMPLETED` or `timeout`.
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default)]
    pub seconds: Option<i64>,
    #[serde(default)]
    pub deaths: Option<i64>,
    /// Every `key=value` of the line, as text.
    pub fields: BTreeMap<String, String>,
    #[serde(default)]
    pub tasks: Vec<RealTaskReport>,
}

/// Who is to blame for a run that did not pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// Server crash, provisioning, disk, bots offline: says nothing about Manhattan.
    Infrastructure,
    /// Manhattan had its chance and failed.
    Manhattan,
    /// The run hit its time limit.
    Timeout,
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
    /// Cases the bridge counted as done but whose result was not found.
    #[serde(default)]
    pub unknown: usize,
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
            unknown: 0,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub real_jobs: Vec<RealJobReport>,
    /// Set when the run did not pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
    /// What went wrong, for a run that did not pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

impl ManhattanRunReport {
    /// Builds a [`ManhattanRunReport`] if any engine groups, Fleet benchmarks, or suite results exist.
    pub fn from_parts(engines: Vec<EngineGroupReport>, server_logs: &[String]) -> Option<Self> {
        let mut acc = ServerOutputAccumulator::default();
        for line in server_logs {
            acc.push_line(line);
        }
        Self::from_output(engines, acc.finish(None))
    }

    /// Like [`Self::from_parts`], from server output that was parsed while it streamed.
    pub fn from_output(engines: Vec<EngineGroupReport>, server: ServerOutput) -> Option<Self> {
        let ServerOutput { bench_results, suite, real_jobs } = server;
        if engines.is_empty() && bench_results.is_empty() && suite.is_none() && real_jobs.is_empty() {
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
            real_jobs,
            failure_kind: None,
            failure_reason: None,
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
            let infra = suite.cases.iter().filter(|c| c.infra).count();
            if infra + suite.unknown > 0 {
                let _ = writeln!(
                    out,
                    "- **Not judged:** {infra} infrastructure failure(s), {} without a result",
                    suite.unknown
                );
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
                        escape_md_cell(c.checks.as_deref().unwrap_or("-")),
                        escape_md_cell(&c.reason)
                    );
                }
            }
        }

        if !self.real_jobs.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "## Real Jobs");
            let _ = writeln!(out);
            let _ = writeln!(out, "| Pass | End | Seconds | Deaths | Tasks passed |");
            let _ = writeln!(out, "| :---: | --- | ---: | ---: | ---: |");
            for j in &self.real_jobs {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {}/{} |",
                    if j.passed { "yes" } else { "no" },
                    escape_md_cell(j.end.as_deref().unwrap_or("-")),
                    j.seconds.map_or("-".to_string(), |v| v.to_string()),
                    j.deaths.map_or("-".to_string(), |v| v.to_string()),
                    j.tasks.iter().filter(|t| t.passed).count(),
                    j.tasks.len()
                );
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
        for j in &self.real_jobs {
            let _ = writeln!(
                out,
                "  Real job: {} (end={}, {} s)",
                if j.passed { "PASS" } else { "FAIL" },
                j.end.as_deref().unwrap_or("-"),
                j.seconds.map_or("?".to_string(), |v| v.to_string())
            );
        }
        if let Some(kind) = self.failure_kind {
            let _ = writeln!(
                out,
                "  Failure: {kind:?} ({})",
                self.failure_reason.as_deref().unwrap_or("no reason given")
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
        self.push_event(&event);
    }

    /// Consumes one already parsed event.
    pub fn push_event(&mut self, event: &Value) {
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
            restarts: 0,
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
    let mut acc = ServerOutputAccumulator::default();
    for line in server_logs {
        acc.push_line(line);
    }
    acc.finish(None).suite
}

/// Parses a bridge's `suite-results.jsonl`. Returns the cases and the number of unreadable lines.
pub fn parse_suite_results_jsonl(text: &str) -> (Vec<SuiteCaseReport>, usize) {
    let mut cases = Vec::new();
    let mut bad = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let parsed = serde_json::from_str::<Value>(line).ok().and_then(|v| {
            let str_of = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
            let num = |k: &str| v.get(k).and_then(Value::as_i64).filter(|n| *n >= 0);
            let id = str_of("id")?;
            let passed = v.get("pass").and_then(Value::as_bool)?;
            let reason = str_of("reason").unwrap_or_default();
            Some(SuiteCaseReport {
                family: str_of("family").unwrap_or_else(|| family_of(&id)),
                script_pass: v.get("script_pass").and_then(Value::as_bool),
                checks: str_of("checks"),
                elapsed_ms: num("elapsed_ms"),
                blocks_moved: num("blocks_moved"),
                stuck_count: num("stuck_count"),
                interrupts_handled: num("interrupts_handled"),
                deaths: num("deaths"),
                infra: !passed && is_infra_reason(&reason),
                id,
                passed,
                reason,
            })
        });
        match parsed {
            Some(c) => cases.push(c),
            None => bad += 1,
        }
    }
    (cases, bad)
}

/// `family/hash` ids carry their family.
fn family_of(id: &str) -> String {
    id.split_once('/').map_or("unknown", |(f, _)| f).to_string()
}

/// `key=value` tokens of a bridge line; other tokens are skipped.
fn key_values(text: &str) -> BTreeMap<String, String> {
    text.split_whitespace()
        .filter_map(|t| t.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn number(map: &BTreeMap<String, String>, key: &str) -> Option<i64> {
    map.get(key)?.parse::<i64>().ok().filter(|v| *v >= 0)
}

fn parse_suite_result_line(slice: &str) -> Option<SuiteCaseReport> {
    let rest = slice.strip_prefix("SUITE_RESULT ")?;
    // the reason is free text and may hold key=value pairs of its own
    let (head, reason) = match rest.find("reason=") {
        Some(idx) => (&rest[..idx], rest[idx + "reason=".len()..].trim().to_string()),
        None => (rest, String::new()),
    };
    let kv = key_values(head);
    let id = kv.get("id")?.clone();
    let passed = kv.get("pass")? == "true";
    Some(SuiteCaseReport {
        family: kv.get("family").cloned().unwrap_or_else(|| family_of(&id)),
        script_pass: kv.get("script_pass").map(|v| v == "true"),
        checks: kv.get("checks").cloned(),
        elapsed_ms: number(&kv, "elapsed_ms"),
        blocks_moved: number(&kv, "blocks_moved"),
        stuck_count: number(&kv, "stuck_count"),
        interrupts_handled: number(&kv, "interrupts_handled"),
        deaths: number(&kv, "deaths"),
        infra: !passed && is_infra_reason(&reason),
        id,
        passed,
        reason,
    })
}

/// One `REAL_PROGRESS` line: every numeric `key=value` in it.
pub fn parse_real_progress(line: &str) -> Option<BTreeMap<String, f64>> {
    let rest = &line[line.find("REAL_PROGRESS ")? + "REAL_PROGRESS ".len()..];
    Some(
        key_values(rest)
            .into_iter()
            .filter_map(|(k, v)| Some((k, v.parse::<f64>().ok().filter(|n| n.is_finite())?)))
            .collect(),
    )
}

/// The line that says the server's work is over (`SUITE_BATCH_DONE` or `REAL_RESULT`).
pub fn is_server_end_line(line: &str) -> bool {
    line.contains("SUITE_BATCH_DONE ") || line.contains("REAL_RESULT ")
}

/// Everything the bridges reported on the server's log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerOutput {
    pub bench_results: Vec<FleetBenchReport>,
    pub suite: Option<SuiteBatchReport>,
    pub real_jobs: Vec<RealJobReport>,
}

/// Streaming parser of the bridges' result lines, in O(results) memory. Both the logger's and the
/// console's copy of a line may arrive; each result counts once.
#[derive(Debug, Clone, Default)]
pub struct ServerOutputAccumulator {
    bench: Vec<FleetBenchReport>,
    cases: Vec<SuiteCaseReport>,
    seen: HashSet<String>,
    batch_done: Option<BTreeMap<String, String>>,
    tasks: Vec<RealTaskReport>,
    jobs: Vec<RealJobReport>,
}

impl ServerOutputAccumulator {
    /// Consumes one server log line.
    pub fn push_line(&mut self, line: &str) {
        if let Some(idx) = line.find("SUITE_RESULT ") {
            if let Some(case) = parse_suite_result_line(&line[idx..]) {
                if self.seen.insert(case.id.clone()) {
                    self.cases.push(case);
                }
            }
        } else if let Some(idx) = line.find("SUITE_BATCH_DONE ") {
            self.batch_done = Some(key_values(&line[idx..]));
        } else if let Some(idx) = line.find("REAL_TASK ") {
            let fields = key_values(&line[idx..]);
            if let Some(task) = fields.get("task").cloned() {
                let passed = fields.get("pass").is_some_and(|v| v == "true");
                let report = RealTaskReport { task, passed, fields };
                if !self.tasks.contains(&report) {
                    self.tasks.push(report);
                }
            }
        } else if let Some(idx) = line.find("REAL_RESULT ") {
            let fields = key_values(&line[idx..]);
            let Some(pass) = fields.get("pass") else { return };
            if self.jobs.iter().any(|j| j.fields == fields) {
                return;
            }
            self.jobs.push(RealJobReport {
                passed: pass == "true",
                end: fields.get("end").cloned(),
                seconds: number(&fields, "seconds"),
                deaths: number(&fields, "deaths"),
                tasks: std::mem::take(&mut self.tasks),
                fields,
            });
        } else if line.contains("FLEET_BENCH_RESULT ") {
            self.bench.extend(parse_fleet_bench_results(std::slice::from_ref(&line.to_string())));
        }
    }

    /// Ends the parse. `results_file` is the text of the bridge's `suite-results.jsonl`, if it wrote one: its
    /// entries win over the log lines, which only fill in cases the file lacks.
    pub fn finish(self, results_file: Option<&str>) -> ServerOutput {
        let mut cases = Vec::new();
        let mut seen = HashSet::new();
        let from_file = results_file.map(|t| parse_suite_results_jsonl(t).0).unwrap_or_default();
        for case in from_file.into_iter().chain(self.cases) {
            if seen.insert(case.id.clone()) {
                cases.push(case);
            }
        }
        let count = |key: &str| {
            self.batch_done
                .as_ref()
                .and_then(|m| number(m, key))
                .map(|n| n as usize)
        };
        let total = count("total").or_else(|| count("cases"));
        let suite = if !cases.is_empty() {
            let mut s = SuiteBatchReport::from_cases(cases);
            s.unknown = total.unwrap_or(0).saturating_sub(s.total);
            Some(s)
        } else {
            total.map(|total| {
                let passed = count("passed").unwrap_or(0);
                let failed = count("failed").unwrap_or(0);
                SuiteBatchReport {
                    total,
                    passed,
                    failed,
                    pass_rate_bps: compute_pass_rate_bps(passed, total),
                    cases: Vec::new(),
                    families: Vec::new(),
                    unknown: total.saturating_sub(passed + failed),
                }
            })
        };
        ServerOutput { bench_results: self.bench, suite, real_jobs: self.jobs }
    }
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
            ..EngineSpec::default()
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

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    /// Excerpt of a slot-suite server's log (`SlotSuiteBridge`, 2026-12).
    #[test]
    fn fixture_slot_suite() {
        let log = lines(include_str!("../fixtures/slot_suite.log.txt"));
        let suite = parse_suite_results(&log).unwrap();
        assert_eq!((suite.total, suite.passed, suite.failed, suite.unknown), (4, 2, 2, 1));
        let by_id = |id: &str| suite.cases.iter().find(|c| c.id == id).unwrap();
        let ok = by_id("terrain_clear/5e1b0aa4de");
        assert_eq!((ok.family.as_str(), ok.elapsed_ms, ok.deaths), ("terrain_clear", Some(1984), Some(0)));
        assert_eq!((ok.blocks_moved, ok.stuck_count, ok.interrupts_handled), (None, None, None));
        // elapsed_ms=-1 is "never started", and a failed setup is the harness' fault
        let setup = by_id("terrain_nav/34a25d8e82");
        assert!(setup.infra && setup.elapsed_ms.is_none());
        let slow = by_id("terrain_nav/881a5a5f38");
        assert!(!slow.infra && !slow.passed);
        assert!(slow.reason.starts_with("script timeout; reached target"));
    }

    #[test]
    fn fixture_results_file_wins_over_the_log() {
        let mut acc = ServerOutputAccumulator::default();
        for l in lines(include_str!("../fixtures/slot_suite.log.txt")) {
            acc.push_line(&l);
        }
        let file = include_str!("../fixtures/suite-results.jsonl");
        let (cases, bad) = parse_suite_results_jsonl(file);
        assert_eq!((cases.len(), bad), (2, 1));
        let suite = acc.finish(Some(file)).suite.unwrap();
        assert_eq!(suite.total, 4);
        let c = suite.cases.iter().find(|c| c.id == "terrain_nav/23886733fe").unwrap();
        assert_eq!(c.blocks_moved, Some(123));
    }

    /// The one-bot bridge (`SuiteServerBridge`) logs every line twice.
    #[test]
    fn fixture_manifest_suite() {
        let log = lines(include_str!("../fixtures/manifest_suite.log.txt"));
        let suite = parse_suite_results(&log).unwrap();
        assert_eq!((suite.total, suite.passed, suite.unknown), (2, 2, 0));
        assert_eq!(suite.cases[0].checks.as_deref(), Some("2/2"));
        assert_eq!(suite.cases[0].blocks_moved, Some(4));
    }

    #[test]
    fn fixture_real_job() {
        let log = lines(include_str!("../fixtures/real_job.log.txt"));
        let report = ManhattanRunReport::from_parts(Vec::new(), &log).unwrap();
        assert_eq!(report.real_jobs.len(), 1);
        let job = &report.real_jobs[0];
        assert!(job.passed);
        assert_eq!((job.seconds, job.deaths, job.end.as_deref()), (Some(1005), Some(0), Some("DONE")));
        assert_eq!(job.tasks.len(), 1);
        let progress: Vec<_> = log.iter().filter_map(|l| parse_real_progress(l)).collect();
        assert_eq!(progress.len(), 2);
        assert_eq!(progress[0]["solid_left"], 38283.0);
        assert_eq!(progress[1]["mspt"], 12.5);
        assert!(!progress[0].contains_key("mspt") && !progress[0].contains_key("status"));
        assert_eq!(log.iter().filter(|l| is_server_end_line(l)).count(), 2);
    }

    #[test]
    fn old_archives_with_minus_one_read_as_missing() {
        let c: SuiteCaseReport = serde_json::from_str(
            r#"{"id":"a/1","family":"a","passed":false,"script_pass":false,"checks":"0/0","elapsed_ms":-1,"blocks_moved":0,"stuck_count":0,"interrupts_handled":0,"deaths":0,"reason":"x"}"#,
        )
        .unwrap();
        assert_eq!((c.elapsed_ms, c.blocks_moved), (None, Some(0)));
    }
}
