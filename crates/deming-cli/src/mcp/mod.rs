//! Stdio JSON-RPC 2.0 MCP (Model Context Protocol) server for Deming.

pub mod handlers;
pub mod protocol;
pub mod tools;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use deming_core::RunManifest;
use deming_runner::AbortHandle;
use serde_json::Value;
use tokio::sync::{watch, Mutex};

pub use handlers::{resolve_sandboxed_path, BatchModOp};
pub use protocol::run_stdio;
pub use tools::tool_definitions;

/// Structured output returned by an MCP tool handler.
#[derive(Debug, Clone)]
pub enum ToolOutput {
    /// Standard JSON text payload.
    Json(Value),
    /// Multimodal image + JSON metadata payload (e.g. `capture_screenshot`).
    ImageAndJson {
        mime_type: String,
        base64_data: String,
        metadata: Value,
    },
}

/// Handle to a background non-blocking test run launched via MCP.
#[derive(Debug, Clone)]
pub struct ActiveRunHandle {
    pub run_id: String,
    pub job_name: String,
    pub started_at: DateTime<Utc>,
    pub abort: Arc<AbortHandle>,
    pub done_rx: watch::Receiver<Option<std::result::Result<RunManifest, String>>>,
}

/// JSON-RPC 2.0 MCP server backed by a Deming configuration file and active run registry.
#[derive(Debug, Clone)]
pub struct McpServer {
    pub(crate) config_path: PathBuf,
    pub(crate) active_runs: Arc<Mutex<HashMap<String, ActiveRunHandle>>>,
}

impl McpServer {
    /// Creates a new [`McpServer`] using `config_path`.
    pub fn new(config_path: impl Into<PathBuf>) -> Self {
        Self {
            config_path: config_path.into(),
            active_runs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns the configured path to `config.json`.
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }
}
