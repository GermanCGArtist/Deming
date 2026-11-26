//! Core domain types, configuration, specifications, and event schemas for Deming.

pub mod config;
pub mod error;
pub mod events;
pub mod lockfile;
pub mod spec;

pub use config::{DemingConfig, GlobalResourceLimits, ProcessPriority, RetentionPolicy};
pub use error::{DemingError, Result};
pub use events::{InstanceResult, InstanceState, RunEvent, RunManifest, RunStatus};
pub use lockfile::{DemingLockfile, LockedMod, ModsManifest, LOCKFILE_SCHEMA_VERSION};
pub use spec::{
    AccountRef, InstanceSpec, MatrixSpec, ModLoader, ModSource, ServerSpec, TestCompletionRule,
    TestJobSpec,
};
