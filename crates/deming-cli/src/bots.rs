//! High-level helpers for running and reporting Manhattan Rust bot jobs and suites.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use deming_core::suite_plan::{property_path, SuiteBatch};
use deming_core::{
    DemingConfig, EngineMode, EngineSpec, ModLoader, ModSource, RunStatus, ServerSpec,
    SuiteBatchReport, SuiteCaseReport, TestCompletionRule, TestJobSpec,
};
use deming_engine::{execute_job_with_ipc_options, JobExecutionOptions};
use deming_runner::AbortHandle;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::cli::args::{BotsRunArgs, BotsSuiteArgs};

/// Metadata for a discovered Manhattan suite JSON test case.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredSuiteCase {
    pub family: String,
    pub id: String,
    pub path: PathBuf,
    pub estimated_timeout_secs: u64,
}

/// Splits comma-separated worker names into `groups` non-empty buckets.
pub fn split_workers_into_groups(raw_workers: &str, groups: usize) -> Result<Vec<Vec<String>>> {
    let workers: Vec<String> = raw_workers
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    anyhow::ensure!(!workers.is_empty(), "at least one worker name is required");

    let group_count = groups.max(1).min(workers.len());
    let mut buckets: Vec<Vec<String>> = vec![Vec::new(); group_count];
    for (idx, worker) in workers.into_iter().enumerate() {
        buckets[idx % group_count].push(worker);
    }
    Ok(buckets)
}

/// Builds a [`TestJobSpec`] from `deming bots run` CLI arguments.
pub fn build_bots_job_spec(args: &BotsRunArgs) -> Result<TestJobSpec> {
    let mode: EngineMode = args.mode.into();
    let require_fleet = !matches!(mode, EngineMode::JoinProbe);
    let require_lease = matches!(mode, EngineMode::LeaseProbe);

    let batch = match &args.suite_batch {
        Some(p) => Some(SuiteBatch::load(p).with_context(|| format!("cannot read batch {}", p.display()))?),
        None => None,
    };
    let workers = batch.as_ref().map_or_else(|| args.workers.clone(), |b| b.bots().join(","));
    let worker_groups = split_workers_into_groups(&workers, args.groups)?;
    let worker_count: usize = worker_groups.iter().map(Vec::len).sum();
    let engines: Vec<EngineSpec> = worker_groups
        .into_iter()
        .enumerate()
        .map(|(idx, workers)| EngineSpec {
            id: if args.groups <= 1 && idx == 0 {
                "engine_a".to_string()
            } else {
                let suffix = char::from(b'a' + (idx % 26) as u8);
                if idx < 26 {
                    format!("engine_{suffix}")
                } else {
                    format!("engine_{}", idx + 1)
                }
            },
            workers,
            require_fleet,
            require_lease,
            mode: Some(mode),
            binary_path: args.engine_bin.clone(),
            ram_mb: None,
            worker_timeout_secs: if matches!(mode, EngineMode::Worker) {
                Some(args.timeout)
            } else {
                None
            },
            env: BTreeMap::new(),
            restarts: args.engine_restarts,
            ..EngineSpec::default()
        })
        .collect();

    let loader = args.loader.map(Into::into).unwrap_or(if require_fleet {
        ModLoader::Fabric
    } else {
        ModLoader::Vanilla
    });
    let loader_version = args.loader_version.clone().or_else(|| {
        if loader == ModLoader::Fabric {
            Some("0.20.1".to_string())
        } else {
            None
        }
    });

    let mut mods = Vec::new();
    if loader == ModLoader::Fabric && require_fleet {
        mods.push(ModSource::Modrinth {
            project_id_or_slug: "fabric-api".to_string(),
            version_id: None,
        });
    }
    if let Some(ref fleet_jar) = args.fleet_jar {
        mods.push(ModSource::LocalPath(fleet_jar.clone()));
    }
    if let Some(ref bench_jar) = args.bench_jar {
        mods.push(ModSource::LocalPath(bench_jar.clone()));
    }
    for extra in &args.extra_mods {
        mods.push(ModSource::LocalPath(extra.clone()));
    }

    let mut server_properties = BTreeMap::from([
        ("server-ip".to_string(), "127.0.0.1".to_string()),
        ("level-type".to_string(), "minecraft:flat".to_string()),
        ("view-distance".to_string(), "4".to_string()),
        ("simulation-distance".to_string(), "4".to_string()),
        ("enforce-secure-profile".to_string(), "false".to_string()),
        ("pause-when-empty-seconds".to_string(), "0".to_string()),
        ("difficulty".to_string(), "peaceful".to_string()),
        ("white-list".to_string(), "false".to_string()),
        ("enforce-whitelist".to_string(), "false".to_string()),
    ]);

    let mut test_rule = None;
    if let Some(ref scenario) = args.scenario {
        server_properties.insert("manhattan-fleet-bench".to_string(), scenario.clone());
        test_rule = Some(TestCompletionRule::LogPattern {
            success_regex: format!("FLEET_BENCH_RESULT scenario={scenario} pass=true"),
            failure_regex: Some(format!("FLEET_BENCH_RESULT scenario={scenario} pass=false")),
        });
    }
    if let Some(ref manifest) = args.suite_manifest {
        let norm = manifest.to_string_lossy().replace('\\', "/");
        server_properties.insert("manhattan-suite-manifest".to_string(), norm);
        server_properties
            .entry("manhattan-fleet-bench".to_string())
            .or_insert_with(|| "rust_suite".to_string());
        test_rule = Some(TestCompletionRule::LogPattern {
            success_regex: "SUITE_BATCH_DONE".to_string(),
            failure_regex: None,
        });
    }

    let mut ready_pattern = r"Done \(".to_string();
    if let (Some(batch), Some(path)) = (&batch, &args.suite_batch) {
        server_properties = batch.server_properties(&std::path::absolute(path)?);
        // the bridge builds the world after "Done" and asks for the bots only then
        ready_pattern = r"\[Suite\] world set up".to_string();
    }
    if let Some(project) = &args.real_project {
        let project = std::path::absolute(project)?;
        server_properties.insert("manhattan-real-project".to_string(), property_path(&project));
        server_properties.insert("manhattan-real-bots".to_string(), worker_count.to_string());
    }
    for prop in &args.server_props {
        let (k, v) = prop.split_once('=').with_context(|| format!("--server-prop '{prop}' is not KEY=VALUE"))?;
        server_properties.insert(k.trim().to_string(), v.to_string());
    }

    Ok(TestJobSpec {
        name: args.name.clone(),
        engines,
        instances: Vec::new(),
        matrix: None,
        server: Some(ServerSpec {
            mc_version: args.mc_version.clone(),
            loader,
            loader_version,
            mods,
            online_mode: false,
            port: None,
            server_properties,
            ready_pattern,
            auto_connect_clients: true,
            ram_mb: Some(args.server_ram_mb),
            on_ready_commands: Vec::new(),
            test_rule,
            ..ServerSpec::default()
        }),
        timeout_secs: args.timeout,
        fail_fast: true,
        cloak_windows: false,
    })
}

/// Discovers Manhattan suite case JSON files matching optional family, area, and limit filters.
pub fn discover_suite_cases(
    cases_dir: &Path,
    families: Option<&HashSet<String>>,
    area: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<DiscoveredSuiteCase>> {
    anyhow::ensure!(
        cases_dir.is_dir(),
        "suite cases directory '{}' does not exist",
        cases_dir.display()
    );

    let mut files = Vec::new();
    collect_json_files(cases_dir, &mut files)?;
    files.sort();

    let mut cases = Vec::new();
    for path in files {
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(fname.as_str(), "index.json" | "manifest.json" | "summary.json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        if !obj.contains_key("setup") || !obj.contains_key("script") {
            continue;
        }

        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("case")
            .to_string();
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or(stem);
        let family = obj
            .get("family")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                id.split('/')
                    .next()
                    .filter(|_| id.contains('/'))
                    .unwrap_or("unknown")
                    .to_string()
            });
        let data_area = obj.get("area").and_then(Value::as_str).unwrap_or("");

        if let Some(fam_set) = families {
            if !fam_set.contains(&family) {
                continue;
            }
        }
        if let Some(target_area) = area {
            if !target_area.is_empty() && data_area != target_area {
                continue;
            }
        }

        let limit_s = obj
            .get("limit_s")
            .and_then(Value::as_f64)
            .or_else(|| obj.get("est").and_then(Value::as_f64).map(|e| (e * 2.0).max(60.0)))
            .unwrap_or(60.0);
        let abs_path = path.canonicalize().unwrap_or(path);

        cases.push(DiscoveredSuiteCase {
            family,
            id,
            path: abs_path,
            estimated_timeout_secs: limit_s.ceil().max(1.0) as u64,
        });
    }

    cases.sort_by(|a, b| a.family.cmp(&b.family).then_with(|| a.id.cmp(&b.id)));
    if let Some(max) = limit.filter(|&n| n > 0) {
        cases.truncate(max);
    }
    Ok(cases)
}

fn collect_json_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_dir() {
            collect_json_files(&p, out)?;
        } else if p
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            out.push(p);
        }
    }
    Ok(())
}

/// Executes a Manhattan suite in batches via Deming and writes `results.jsonl`, `summary.json`, and `report.md`.
pub async fn run_bots_suite(
    config: &DemingConfig,
    args: &BotsSuiteArgs,
    json_out: bool,
) -> Result<()> {
    let fam_set: Option<HashSet<String>> = {
        let s: HashSet<String> = args
            .families
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    };

    let cases = discover_suite_cases(
        &args.cases,
        fam_set.as_ref(),
        args.area.as_deref(),
        args.limit,
    )?;
    anyhow::ensure!(
        !cases.is_empty(),
        "no matching suite cases found in {}",
        args.cases.display()
    );

    let batch_size = args.batch_size.max(1);
    let batches: Vec<&[DiscoveredSuiteCase]> = cases.chunks(batch_size).collect();

    if args.dry_run {
        let preview = json!({
            "dry_run": true,
            "total_cases": cases.len(),
            "batch_count": batches.len(),
            "batch_size": batch_size,
            "families": cases.iter().map(|c| c.family.as_str()).collect::<HashSet<_>>(),
            "case_ids": cases.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&preview)?);
        } else {
            println!(
                "[dry-run] Discovered {} suite case(s) across {} batch(es).",
                cases.len(),
                batches.len()
            );
        }
        return Ok(());
    }

    std::fs::create_dir_all(&args.out)
        .with_context(|| format!("failed to create suite output dir {}", args.out.display()))?;

    let mut all_cases_by_id: BTreeMap<String, SuiteCaseReport> = BTreeMap::new();
    let workers = split_workers_into_groups(&args.workers, 1)?
        .into_iter()
        .next()
        .unwrap_or_else(|| vec!["Rust01".to_string()]);

    let fleet_jar = args.fleet_jar.clone().unwrap_or_else(|| {
        PathBuf::from("fleet-server/build/libs/manhattan-fleet-server-1.0.0.jar")
    });
    let bench_jar = args.bench_jar.clone().unwrap_or_else(|| {
        PathBuf::from("fleet-server/build/libs/manhattan-fleet-benchbridge-1.0.0.jar")
    });

    for (idx, batch) in batches.iter().enumerate() {
        let batch_num = idx + 1;
        let manifest_path = args.out.join(format!("batch_{batch_num:03}_manifest.json"));
        let manifest_entries: Vec<String> = batch
            .iter()
            .map(|c| c.path.to_string_lossy().replace('\\', "/"))
            .collect();
        std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest_entries)?)?;
        let abs_manifest = manifest_path.canonicalize().unwrap_or(manifest_path.clone());

        let est_sum: u64 = batch.iter().map(|c| c.estimated_timeout_secs).sum();
        let timeout_secs = est_sum.saturating_add(args.timeout_pad).max(240);

        let spec = TestJobSpec {
            name: format!("rust-suite-batch-{batch_num:03}"),
            engines: vec![EngineSpec {
                id: "suite_engine".to_string(),
                workers: workers.clone(),
                require_fleet: true,
                require_lease: false,
                mode: Some(EngineMode::Worker),
                binary_path: args.engine_bin.clone(),
                ram_mb: None,
                worker_timeout_secs: Some(timeout_secs),
                env: BTreeMap::new(),
                ..EngineSpec::default()
            }],
            instances: Vec::new(),
            matrix: None,
            server: Some(ServerSpec {
                mc_version: "26.3".to_string(),
                loader: ModLoader::Fabric,
                loader_version: Some(args.loader_version.clone()),
                mods: vec![
                    ModSource::Modrinth {
                        project_id_or_slug: "fabric-api".to_string(),
                        version_id: None,
                    },
                    ModSource::LocalPath(fleet_jar.clone()),
                    ModSource::LocalPath(bench_jar.clone()),
                ],
                online_mode: false,
                port: None,
                server_properties: BTreeMap::from([
                    ("server-ip".to_string(), "127.0.0.1".to_string()),
                    ("level-type".to_string(), "minecraft:flat".to_string()),
                    ("view-distance".to_string(), "8".to_string()),
                    ("simulation-distance".to_string(), "8".to_string()),
                    ("enforce-secure-profile".to_string(), "false".to_string()),
                    ("pause-when-empty-seconds".to_string(), "0".to_string()),
                    ("difficulty".to_string(), "peaceful".to_string()),
                    ("white-list".to_string(), "false".to_string()),
                    ("enforce-whitelist".to_string(), "false".to_string()),
                    (
                        "manhattan-fleet-bench".to_string(),
                        "rust_clear_4".to_string(),
                    ),
                    (
                        "manhattan-suite-manifest".to_string(),
                        abs_manifest.to_string_lossy().replace('\\', "/"),
                    ),
                ]),
                ready_pattern: r"Done \(".to_string(),
                auto_connect_clients: true,
                ram_mb: Some(args.server_ram_mb),
                on_ready_commands: Vec::new(),
                test_rule: Some(TestCompletionRule::LogPattern {
                    success_regex: "SUITE_BATCH_DONE".to_string(),
                    failure_regex: None,
                }),
                ..ServerSpec::default()
            }),
            timeout_secs,
            fail_fast: true,
            cloak_windows: false,
        };

        let abort = Arc::new(AbortHandle::new());
        let manifest = execute_job_with_ipc_options(
            config,
            &spec,
            abort,
            JobExecutionOptions::default(),
        )
        .await?;

        if let Some(suite) = manifest.manhattan_report.and_then(|r| r.suite) {
            for case in suite.cases {
                all_cases_by_id.entry(case.id.clone()).or_insert(case);
            }
        }
    }

    let summary = write_suite_report_files(&args.out, &cases, &all_cases_by_id)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!(
            "Suite complete: {}/{} passed ({:.2}%), {} failed. Reports written to {}",
            summary.passed,
            summary.total,
            summary.pass_rate_pct(),
            summary.failed,
            args.out.display()
        );
    }
    Ok(())
}

/// Writes `results.jsonl`, `summary.json`, and `report.md` into `out_dir` for discovered cases.
pub fn write_suite_report_files(
    out_dir: &Path,
    expected: &[DiscoveredSuiteCase],
    results_by_id: &BTreeMap<String, SuiteCaseReport>,
) -> Result<SuiteBatchReport> {
    std::fs::create_dir_all(out_dir)?;
    let mut ordered = Vec::with_capacity(expected.len());
    let mut jsonl = String::new();

    for case in expected {
        let row = results_by_id
            .get(&case.id)
            .cloned()
            .unwrap_or_else(|| SuiteCaseReport {
                id: case.id.clone(),
                family: case.family.clone(),
                reason: "missing from server log".to_string(),
                infra: true,
                ..SuiteCaseReport::default()
            });
        jsonl.push_str(&serde_json::to_string(&row)?);
        jsonl.push('\n');
        ordered.push(row);
    }

    let summary = SuiteBatchReport::from_cases(ordered);
    std::fs::write(out_dir.join("results.jsonl"), jsonl)?;

    let summary_json = json!({
        "total": summary.total,
        "passed": summary.passed,
        "failed": summary.failed,
        "pass_rate": (summary.pass_rate_pct() * 100.0).round() / 100.0,
        "families": summary.families,
    });
    std::fs::write(
        out_dir.join("summary.json"),
        serde_json::to_string_pretty(&summary_json)?,
    )?;

    let report = deming_core::ManhattanRunReport {
        engines: Vec::new(),
        total_workers: 0,
        passed_workers: 0,
        total_chunks_completed: 0,
        bench_results: Vec::new(),
        suite: Some(summary.clone()),
        real_jobs: Vec::new(),
        failure_kind: None,
        failure_reason: None,
    };
    let status = if summary.failed == 0 {
        RunStatus::Passed
    } else {
        RunStatus::Failed
    };
    std::fs::write(
        out_dir.join("report.md"),
        report.render_markdown(Uuid::nil(), "rust-suite", status),
    )?;

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::BotsModeArg;

    #[test]
    fn builds_bots_spec_with_grouped_workers_and_scenario() {
        let args = BotsRunArgs {
            name: "clear-smoke".into(),
            mode: BotsModeArg::Worker,
            workers: "Rust01,Rust02,Rust03,Rust04".into(),
            groups: 2,
            mc_version: "26.3".into(),
            loader: None,
            loader_version: None,
            fleet_jar: Some(PathBuf::from("fleet.jar")),
            bench_jar: Some(PathBuf::from("bench.jar")),
            extra_mods: vec![],
            scenario: Some("rust_clear_4".into()),
            suite_manifest: None,
            suite_batch: None,
            real_project: None,
            server_props: vec![],
            engine_restarts: 0,
            server_ram_mb: 2048,
            engine_bin: None,
            timeout: 420,
            report_md: None,
            report_json: None,
            dry_run: true,
        };

        let spec = build_bots_job_spec(&args).unwrap();
        assert_eq!(spec.engines.len(), 2);
        assert_eq!(spec.engines[0].id, "engine_a");
        assert_eq!(spec.engines[0].workers, vec!["Rust01", "Rust03"]);
        assert_eq!(spec.engines[1].id, "engine_b");
        assert_eq!(spec.engines[1].workers, vec!["Rust02", "Rust04"]);
        assert_eq!(spec.engines[0].mode, Some(EngineMode::Worker));
        let srv = spec.server.unwrap();
        assert_eq!(srv.loader, ModLoader::Fabric);
        assert_eq!(
            srv.server_properties.get("manhattan-fleet-bench").map(String::as_str),
            Some("rust_clear_4")
        );
        assert!(srv.test_rule.is_some());
    }

    #[test]
    fn builds_specs_for_a_suite_batch_and_a_real_job() {
        use clap::Parser;
        let dir = std::env::temp_dir().join(format!("deming-batch-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let batch = dir.join("batch.json");
        std::fs::write(
            &batch,
            r#"{"night":false,"seed":42,"slots":[{"bot":"S00B00","cases":[{"id":"a/1"}]},{"bot":"S00B01","cases":[{"id":"a/2"}]}]}"#,
        )
        .unwrap();
        let spec = |extra: &[&str]| {
            let mut argv = vec!["deming", "bots", "run"];
            argv.extend(extra);
            match crate::cli::Cli::try_parse_from(argv).unwrap().command {
                Some(crate::cli::args::Commands::Bots(b)) => match b.action {
                    crate::cli::args::BotsAction::Run(a) => build_bots_job_spec(&a).unwrap(),
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            }
        };
        let job = spec(&["--suite-batch", batch.to_str().unwrap()]);
        assert_eq!(job.engines[0].workers, ["S00B00", "S00B01"]);
        let srv = job.server.unwrap();
        assert_eq!(srv.server_properties["level-seed"], "42");
        assert_eq!(srv.server_properties["view-distance"], "6");
        assert!(srv.server_properties["manhattan-suite-batch"].ends_with("batch.json"));
        assert!(srv.test_rule.is_none());

        let job = spec(&["--real-project", "job.mproj", "--workers", "T01,T02,T03", "--server-prop", "manhattan-real-timeout=60"]);
        let srv = job.server.unwrap();
        assert_eq!(srv.server_properties["manhattan-real-bots"], "3");
        assert_eq!(srv.server_properties["manhattan-real-timeout"], "60");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_and_filters_suite_cases_and_writes_reports() {
        let dir = std::env::temp_dir().join(format!("deming-suite-test-{}", Uuid::new_v4()));
        let c1 = dir.join("clear_box").join("case_01.json");
        let c2 = dir.join("clear_wet").join("case_02.json");
        let idx = dir.join("index.json");
        std::fs::create_dir_all(c1.parent().unwrap()).unwrap();
        std::fs::create_dir_all(c2.parent().unwrap()).unwrap();
        std::fs::write(
            &c1,
            r#"{"id":"clear_box/01","family":"clear_box","area":"pit","setup":{},"script":[]}"#,
        )
        .unwrap();
        std::fs::write(
            &c2,
            r#"{"id":"clear_wet/02","family":"clear_wet","area":"river","setup":{},"script":[]}"#,
        )
        .unwrap();
        std::fs::write(&idx, r#"{"ignore":true}"#).unwrap();

        let all = discover_suite_cases(&dir, None, None, None).unwrap();
        assert_eq!(all.len(), 2);

        let fams = HashSet::from(["clear_box".to_string()]);
        let filtered = discover_suite_cases(&dir, Some(&fams), None, None).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "clear_box/01");

        let out_dir = dir.join("out");
        let mut results = BTreeMap::new();
        results.insert(
            "clear_box/01".to_string(),
            SuiteCaseReport {
                id: "clear_box/01".into(),
                family: "clear_box".into(),
                passed: true,
                elapsed_ms: Some(800),
                reason: "ok".into(),
                ..SuiteCaseReport::default()
            },
        );
        let summary = write_suite_report_files(&out_dir, &all, &results).unwrap();
        assert_eq!(summary.total, 2);
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert!(out_dir.join("results.jsonl").is_file());
        assert!(out_dir.join("summary.json").is_file());
        assert!(out_dir.join("report.md").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
