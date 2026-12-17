//! Automated parallel binary-search mod conflict bisector.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use deming_core::{
    AccountRef, DemingConfig, InstanceSpec, ModLoader, ModSource, TestCompletionRule, TestJobSpec,
};
use deming_runner::AbortHandle;
use serde::{Deserialize, Serialize};

use crate::orchestrator::execute_job_with_ipc;

/// Configuration for an automated mod-conflict bisection run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectConfig {
    pub mc_version: String,
    pub loader: ModLoader,
    pub mods_dir: PathBuf,
    pub success_regex: String,
    pub failure_regex: Option<String>,
    pub timeout_secs: u64,
    pub cloak: bool,
    pub dry_run: bool,
}

/// Record of a single binary-search bisection step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectStep {
    pub step: usize,
    pub left_count: usize,
    pub right_count: usize,
    pub left_passed: bool,
    pub right_passed: bool,
    pub chosen_half: String,
    pub run_id: Option<String>,
}

/// Final outcome of a mod-conflict bisection session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectResult {
    pub dry_run: bool,
    pub total_candidates: usize,
    pub estimated_steps: usize,
    pub steps: Vec<BisectStep>,
    pub culprit_mods: Vec<String>,
    pub notes: String,
}

/// Collects enabled `.jar` files from `mods_dir` sorted deterministically.
pub fn list_candidate_jars(mods_dir: &Path) -> Result<Vec<PathBuf>> {
    if !mods_dir.is_dir() {
        anyhow::bail!("mods directory does not exist: {}", mods_dir.display());
    }
    let mut jars = Vec::new();
    for entry in std::fs::read_dir(mods_dir)
        .with_context(|| format!("failed to read {}", mods_dir.display()))?
    {
        let path = entry?.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
        {
            jars.push(path);
        }
    }
    jars.sort();
    Ok(jars)
}

/// Executes a parallel binary search over `.jar` files in `bisect_cfg.mods_dir`.
///
/// Each step launches two parallel client instances (left half vs right half of the remaining
/// candidates) so Deming converges in `O(log2 N)` steps.
pub async fn run_bisect(config: &DemingConfig, bisect_cfg: &BisectConfig) -> Result<BisectResult> {
    let mut candidates = list_candidate_jars(&bisect_cfg.mods_dir)?;
    let total_candidates = candidates.len();
    let estimated_steps = if total_candidates <= 1 {
        total_candidates
    } else {
        (total_candidates as f64).log2().ceil() as usize
    };

    if bisect_cfg.dry_run || total_candidates <= 1 {
        let culprit_mods = if total_candidates == 1 {
            candidates
                .iter()
                .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
                .collect()
        } else {
            Vec::new()
        };
        return Ok(BisectResult {
            dry_run: bisect_cfg.dry_run,
            total_candidates,
            estimated_steps,
            steps: Vec::new(),
            culprit_mods,
            notes: if bisect_cfg.dry_run {
                format!(
                    "Dry run: found {total_candidates} candidate mod JAR(s); bisection would take ~{estimated_steps} parallel step(s)."
                )
            } else {
                "Fewer than 2 candidate mods found; bisection not required.".to_string()
            },
        });
    }

    let mut steps = Vec::new();
    let mut step_num = 0usize;

    while candidates.len() > 1 {
        step_num += 1;
        let mid = candidates.len() / 2;
        let left = candidates[..mid].to_vec();
        let right = candidates[mid..].to_vec();

        let rule = TestCompletionRule::LogPattern {
            success_regex: bisect_cfg.success_regex.clone(),
            failure_regex: bisect_cfg.failure_regex.clone(),
        };

        let make_inst = |id: &str, user: &str, jars: &[PathBuf]| InstanceSpec {
            id: id.to_string(),
            mc_version: bisect_cfg.mc_version.clone(),
            loader: bisect_cfg.loader,
            loader_version: None,
            mods: jars.iter().cloned().map(ModSource::LocalPath).collect(),
            account: AccountRef::Offline {
                username: user.to_string(),
            },
            ram_mb: None,
            cpu_cores: None,
            game_dir: None,
            jvm_args: Vec::new(),
            game_args: Vec::new(),
            test_rule: rule.clone(),
            cloak: bisect_cfg.cloak,
            retries: 0,
            screenshot_on_failure: true,
            screenshot_on_ready: false,
        };

        let job = TestJobSpec {
            name: format!("bisect-step-{step_num}"),
            engines: Vec::new(),
            instances: vec![
                make_inst("bisect-left", "BisectLeft", &left),
                make_inst("bisect-right", "BisectRight", &right),
            ],
            matrix: None,
            server: None,
            timeout_secs: bisect_cfg.timeout_secs,
            fail_fast: false,
            cloak_windows: bisect_cfg.cloak,
        };

        let abort = Arc::new(AbortHandle::new());
        let manifest = execute_job_with_ipc(config, &job, abort).await?;
        let left_passed = manifest
            .instances
            .iter()
            .find(|i| i.instance_id == "bisect-left")
            .map(|i| i.passed)
            .unwrap_or(false);
        let right_passed = manifest
            .instances
            .iter()
            .find(|i| i.instance_id == "bisect-right")
            .map(|i| i.passed)
            .unwrap_or(false);

        let chosen_half = if !left_passed && right_passed {
            candidates = left.clone();
            "left"
        } else if left_passed && !right_passed {
            candidates = right.clone();
            "right"
        } else if !left_passed && !right_passed {
            // Both halves fail independently; narrow into left half first.
            candidates = left.clone();
            "both_failed_narrow_left"
        } else {
            // Both halves pass individually -> cross-half interaction conflict!
            steps.push(BisectStep {
                step: step_num,
                left_count: left.len(),
                right_count: right.len(),
                left_passed,
                right_passed,
                chosen_half: "interaction_conflict".to_string(),
                run_id: Some(manifest.run_id.to_string()),
            });
            return Ok(BisectResult {
                dry_run: false,
                total_candidates,
                estimated_steps,
                steps,
                culprit_mods: candidates
                    .iter()
                    .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
                    .collect(),
                notes: "Both halves passed independently — the crash is caused by a multi-mod interaction across the split.".to_string(),
            });
        };

        steps.push(BisectStep {
            step: step_num,
            left_count: left.len(),
            right_count: right.len(),
            left_passed,
            right_passed,
            chosen_half: chosen_half.to_string(),
            run_id: Some(manifest.run_id.to_string()),
        });
    }

    let culprit_mods: Vec<String> = candidates
        .iter()
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
        .collect();

    Ok(BisectResult {
        dry_run: false,
        total_candidates,
        estimated_steps,
        steps,
        culprit_mods: culprit_mods.clone(),
        notes: format!(
            "Isolated culprit mod in {step_num} step(s): {}",
            culprit_mods.join(", ")
        ),
    })
}
