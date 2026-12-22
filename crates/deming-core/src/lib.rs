//! Core domain types, configuration, specifications, and event schemas for Deming.

pub mod config;
pub mod error;
pub mod events;
pub mod lockfile;
pub mod report;
pub mod spec;
pub mod suite_plan;
pub mod telemetry;
pub mod triage;

pub use config::{CpuPolicy, DemingConfig, GlobalResourceLimits, ProcessPriority, RetentionPolicy};
pub use error::{DemingError, Result};
pub use events::{InstanceResult, InstanceState, RunEvent, RunManifest, RunStatus};
pub use lockfile::{DemingLockfile, LockedMod, ModsManifest, LOCKFILE_SCHEMA_VERSION};
pub use report::{
    is_infra_reason, is_server_end_line, parse_engine_output, parse_fleet_bench_results,
    parse_real_progress, parse_suite_results, parse_suite_results_jsonl, BotWorkerReport,
    EngineGroupReport, EngineOutputAccumulator, FailureKind, FleetBenchReport, ManhattanRunReport,
    RealJobReport, RealTaskReport, ServerOutput, ServerOutputAccumulator,
    SuiteBatchReport, SuiteCaseReport, SuiteFamilySummary,
};
pub use spec::{
    AccountRef, EngineMode, EngineSpec, InstanceSpec, MatrixSpec, ModLoader, ModSource, ServerSpec,
    TestCompletionRule, TestJobSpec, WorldSource,
};
pub use triage::{
    normalize_log_line, signature_id, CompactLogDigest, LogCluster, LogClusterer,
};
