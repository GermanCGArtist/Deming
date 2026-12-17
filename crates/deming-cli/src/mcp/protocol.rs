//! JSON-RPC 2.0 protocol framing, resources/prompts, and concurrent stdio transport for MCP.

use std::path::PathBuf;

use anyhow::Result;
use deming_archive::RunArchiveReader;
use deming_core::DemingConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::tools::tool_definitions;
use super::{McpServer, ToolOutput};

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

impl McpServer {
    /// Handles a single parsed JSON-RPC 2.0 request.
    ///
    /// Returns `None` for notifications (requests without an `id`).
    pub async fn handle_request(&self, raw: Value) -> Option<Value> {
        let req: JsonRpcRequest = match serde_json::from_value(raw) {
            Ok(r) => r,
            Err(e) => {
                return Some(
                    serde_json::to_value(JsonRpcResponse {
                        jsonrpc: "2.0",
                        id: Value::Null,
                        result: None,
                        error: Some(JsonRpcError {
                            code: -32600,
                            message: format!("Invalid Request: {e}"),
                        }),
                    })
                    .unwrap_or(Value::Null),
                );
            }
        };

        let id = req.id?;

        let response = match req.method.as_str() {
            "initialize" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {
                        "tools": {},
                        "resources": {},
                        "prompts": {}
                    },
                    "serverInfo": {
                        "name": "deming-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                })),
                error: None,
            },
            "ping" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({})),
                error: None,
            },
            "tools/list" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({
                    "tools": tool_definitions()
                })),
                error: None,
            },
            "resources/list" => {
                let resources = self.list_resources();
                JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({ "resources": resources })),
                    error: None,
                }
            }
            "resources/read" => {
                let uri = req
                    .params
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match self.read_resource(uri) {
                    Ok(contents) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(json!({ "contents": contents })),
                        error: None,
                    },
                    Err(err) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: None,
                        error: Some(JsonRpcError {
                            code: -32602,
                            message: format!("{err:#}"),
                        }),
                    },
                }
            }
            "prompts/list" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({
                    "prompts": prompt_definitions()
                })),
                error: None,
            },
            "prompts/get" => {
                let name = req
                    .params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let args = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match get_prompt(name, &args) {
                    Ok(prompt) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(prompt),
                        error: None,
                    },
                    Err(err) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: None,
                        error: Some(JsonRpcError {
                            code: -32602,
                            message: format!("{err:#}"),
                        }),
                    },
                }
            }
            "tools/call" => {
                let name = req
                    .params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let args = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                if name.is_empty() {
                    JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: None,
                        error: Some(JsonRpcError {
                            code: -32602,
                            message: "Missing tool 'name' in params".to_string(),
                        }),
                    }
                } else {
                    match self.call_tool(name, args).await {
                        Ok(ToolOutput::Json(payload)) => JsonRpcResponse {
                            jsonrpc: "2.0",
                            id,
                            result: Some(json!({
                                "content": [{
                                    "type": "text",
                                    "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
                                }],
                                "isError": false
                            })),
                            error: None,
                        },
                        Ok(ToolOutput::ImageAndJson {
                            mime_type,
                            base64_data,
                            metadata,
                        }) => JsonRpcResponse {
                            jsonrpc: "2.0",
                            id,
                            result: Some(json!({
                                "content": [
                                    {
                                        "type": "image",
                                        "data": base64_data,
                                        "mimeType": mime_type
                                    },
                                    {
                                        "type": "text",
                                        "text": serde_json::to_string_pretty(&metadata).unwrap_or_else(|_| metadata.to_string())
                                    }
                                ],
                                "isError": false
                            })),
                            error: None,
                        },
                        Err(err) => JsonRpcResponse {
                            jsonrpc: "2.0",
                            id,
                            result: Some(json!({
                                "content": [{
                                    "type": "text",
                                    "text": format!("{err:#}")
                                }],
                                "isError": true
                            })),
                            error: None,
                        },
                    }
                }
            }
            other => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: None,
                error: Some(JsonRpcError {
                    code: -32601,
                    message: format!("Method not found: {other}"),
                }),
            },
        };

        serde_json::to_value(response).ok()
    }

    fn list_resources(&self) -> Vec<Value> {
        let mut out = vec![
            json!({
                "uri": "deming://config",
                "name": "Deming Configuration",
                "description": "Global workspace, resource limits, retention, and theme settings.",
                "mimeType": "application/json"
            }),
            json!({
                "uri": "deming://runs",
                "name": "Archived Test Runs",
                "description": "Index of recent and archived Deming test runs.",
                "mimeType": "application/json"
            }),
        ];
        if let Ok(cfg) = DemingConfig::load_or_default(&self.config_path) {
            let reader = RunArchiveReader::new(cfg.runs_dir());
            if let Ok(runs) = reader.list_runs() {
                for r in runs.into_iter().take(10) {
                    let id = r
                        .id
                        .map(|u| u.to_string())
                        .unwrap_or_else(|| r.name.clone());
                    out.push(json!({
                        "uri": format!("deming://runs/{id}/manifest"),
                        "name": format!("Run {id} Manifest"),
                        "description": format!("Full RunManifest for {}", r.job_name.as_deref().unwrap_or(&r.name)),
                        "mimeType": "application/json"
                    }));
                    if let Ok(Some(_)) = reader.load_manhattan_report(&r.path) {
                        out.push(json!({
                            "uri": format!("deming://runs/{id}/report"),
                            "name": format!("Run {id} Manhattan Report"),
                            "description": format!("Structured Manhattan Rust bot report for {}", r.job_name.as_deref().unwrap_or(&r.name)),
                            "mimeType": "application/json"
                        }));
                    }
                }
            }
        }
        out
    }

    fn read_resource(&self, uri: &str) -> Result<Vec<Value>> {
        let cfg = DemingConfig::load_or_default(&self.config_path)?;
        if uri == "deming://config" {
            return Ok(vec![json!({
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string_pretty(&cfg)?
            })]);
        }
        let reader = RunArchiveReader::new(cfg.runs_dir());
        if uri == "deming://runs" {
            let runs = reader.list_runs()?;
            return Ok(vec![json!({
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string_pretty(&runs)?
            })]);
        }
        if let Some(rest) = uri.strip_prefix("deming://runs/") {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() == 2 && parts[1] == "manifest" {
                let run = reader.find_run(parts[0])?;
                let manifest = reader.load_manifest(&run.path)?;
                return Ok(vec![json!({
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string_pretty(&manifest)?
                })]);
            }
            if parts.len() == 2 && parts[1] == "report" {
                let run = reader.find_run(parts[0])?;
                let report = reader.load_manhattan_report(&run.path)?;
                return Ok(vec![json!({
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string_pretty(&report)?
                })]);
            }
            if parts.len() == 3 && parts[1] == "logs" {
                let run = reader.find_run(parts[0])?;
                let lines = reader.tail_logs(&run.path, parts[2], None, 500)?;
                return Ok(vec![json!({
                    "uri": uri,
                    "mimeType": "text/plain",
                    "text": lines.join("\n")
                })]);
            }
        }
        anyhow::bail!("unknown resource URI: {uri}");
    }
}

fn prompt_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "diagnose_crash",
            "description": "Analyze a failed Deming test run, classify the crash, inspect logs and screenshots, and propose a fix.",
            "arguments": [
                { "name": "run_id", "description": "Run ID to inspect", "required": true },
                { "name": "instance_id", "description": "Optional instance ID", "required": false }
            ]
        }),
        json!({
            "name": "matrix_test_mod",
            "description": "Run a bulk compatibility matrix for a local or Modrinth mod across multiple Minecraft versions and loaders.",
            "arguments": [
                { "name": "mod_path", "description": "Path to mod JAR or Modrinth slug", "required": true },
                { "name": "mc_versions", "description": "Comma-separated MC versions (e.g. 1.21.4,1.21.1)", "required": true }
            ]
        }),
        json!({
            "name": "bisect_modpack",
            "description": "Automatically binary-search a crashing mod set to isolate the culprit mod JAR.",
            "arguments": [
                { "name": "instance_dir", "description": "Sandboxed instance directory containing mods/", "required": true }
            ]
        }),
    ]
}

fn get_prompt(name: &str, args: &Value) -> Result<Value> {
    match name {
        "diagnose_crash" => {
            let run_id = args
                .get("run_id")
                .and_then(|v| v.as_str())
                .unwrap_or("<run_id>");
            let inst = args
                .get("instance_id")
                .and_then(|v| v.as_str())
                .unwrap_or("all failed instances");
            Ok(json!({
                "description": "Diagnose a failed Minecraft test run using Deming MCP tools.",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Inspect Deming run '{run_id}' (target: {inst}). Call get_run_status, analyze_crash_log (with run_id + instance_id), search_logs for ERROR/FATAL/Mixin, and capture_screenshot if visual evidence exists. Summarize the root cause category, implicated mods, and exact remediation."
                        )
                    }
                }]
            }))
        }
        "matrix_test_mod" => {
            let mod_path = args
                .get("mod_path")
                .and_then(|v| v.as_str())
                .unwrap_or("<mod.jar>");
            let versions = args
                .get("mc_versions")
                .and_then(|v| v.as_str())
                .unwrap_or("1.21.4,1.21.1");
            Ok(json!({
                "description": "Execute a non-blocking bulk matrix test across Minecraft versions and loaders.",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Build a TestJobSpec using the `matrix` field for mod '{mod_path}' across MC versions [{versions}] with cloak_windows=true and submit it via submit_test_run (wait=false). Then call wait_for_run and compare_runs / analyze_crash_log for any failed cells."
                        )
                    }
                }]
            }))
        }
        "bisect_modpack" => {
            let dir = args
                .get("instance_dir")
                .and_then(|v| v.as_str())
                .unwrap_or("<instance_dir>");
            Ok(json!({
                "description": "Binary-search a crashing modpack to isolate the culprit mod.",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Use bisect_mod_conflict on '{dir}' to isolate which mod JAR causes the crash, then summarize the culprit and verify the pack boots cleanly with that mod disabled."
                        )
                    }
                }]
            }))
        }
        other => anyhow::bail!("unknown prompt: {other}"),
    }
}

/// Runs the stdio JSON-RPC 2.0 MCP server loop concurrently until EOF.
///
/// Each request is dispatched on its own Tokio task so long-running or blocking tool calls
/// never stall status polling, log tailing, screenshot capture, or abort requests.
pub async fn run_stdio(config_path: PathBuf) -> Result<()> {
    let server = McpServer::new(config_path);
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(resp) = out_rx.recv().await {
            if let Ok(mut out) = serde_json::to_string(&resp) {
                out.push('\n');
                if stdout.write_all(out.as_bytes()).await.is_err() {
                    break;
                }
                let _ = stdout.flush().await;
            }
        }
    });

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => {
                let srv = server.clone();
                let tx = out_tx.clone();
                tokio::spawn(async move {
                    if let Some(resp) = srv.handle_request(val).await {
                        let _ = tx.send(resp);
                    }
                });
            }
            Err(e) => {
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {e}")
                    }
                }));
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}
