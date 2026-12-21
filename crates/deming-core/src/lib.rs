//! Core domain types, configuration, specifications, and event schemas for Deming.

pub mod config;
pub mod error;
pub mod events;
pub mod lockfile;
pub mod report;
pub mod spec;
pub mod triage;

pub use config::{DemingConfig, GlobalResourceLimits, ProcessPriority, RetentionPolicy};
pub use error::{DemingError, Result};
pub use events::{InstanceResult, InstanceState, RunEvent, RunManifest, RunStatus};
pub use lockfile::{DemingLockfile, LockedMod, ModsManifest, LOCKFILE_SCHEMA_VERSION};
pub use report::{
    parse_engine_output, parse_fleet_bench_results, parse_suite_results, BotWorkerReport,
    EngineGroupReport, EngineOutputAccumulator, FleetBenchReport, ManhattanRunReport,
    SuiteBatchReport, SuiteCaseReport, SuiteFamilySummary,
};
pub use spec::{
    AccountRef, EngineMode, EngineSpec, InstanceSpec, MatrixSpec, ModLoader, ModSource, ServerSpec,
    TestCompletionRule, TestJobSpec,
};
pub use triage::{
    normalize_log_line, signature_id, CompactLogDigest, LogCluster, LogClusterer,
};
