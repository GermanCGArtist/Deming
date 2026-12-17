//! JSON Schema tool definitions exposed by MCP `tools/list`, derived from `deming-core` via `schemars`.

use deming_core::TestJobSpec;
use schemars::schema_for;
use serde_json::{json, Value};

use super::handlers::BatchModOp;

/// Returns the JSON tool definitions exposed by `tools/list`.
pub fn tool_definitions() -> Vec<Value> {
    let job_schema = serde_json::to_value(schema_for!(TestJobSpec))
        .unwrap_or_else(|_| json!({ "type": "object" }));
    let batch_op_schema = serde_json::to_value(schema_for!(BatchModOp))
        .unwrap_or_else(|_| json!({ "type": "object" }));

    vec![
        json!({
            "name": "get_config",
            "description": "Get the current Deming configuration (workspace, resource limits, retention, theme, GitHub updater settings).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "set_config",
            "description": "Update Deming configuration fields and persist to disk.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace_dir": { "type": "string" },
                    "max_total_ram_mb": { "type": "integer", "minimum": 128 },
                    "max_concurrent_instances": { "type": "integer", "minimum": 1 },
                    "default_instance_ram_mb": { "type": "integer", "minimum": 128 },
                    "default_cpu_cores_per_instance": { "type": "integer", "minimum": 1 },
                    "process_priority": {
                        "type": "string",
                        "enum": ["below_normal", "normal", "above_normal", "high"]
                    },
                    "theme_preset": {
                        "type": "string",
                        "enum": ["synth_terminal", "gruvbox_pixel", "tokyo_night", "drafting_paper"]
                    },
                    "manhattan_engine_path": {
                        "type": "string",
                        "description": "Absolute path to the local Manhattan Rust `manhattan-engine` executable (empty string clears)."
                    }
                }
            }
        }),
        json!({
            "name": "list_accounts",
            "description": "List all stored offline and Microsoft accounts.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "add_offline_account",
            "description": "Create and store a deterministic offline/dev Minecraft account.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "username": { "type": "string", "minLength": 1, "maxLength": 16 }
                },
                "required": ["username"]
            }
        }),
        json!({
            "name": "submit_test_run",
            "description": "Submit a TestJobSpec (supporting `matrix` fan-out, cloaking, fail_fast, retries, server-only jobs). By default runs non-blocking (wait=false) and returns `run_id` immediately; pass `wait: true` to await completion.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "job": job_schema,
                    "dry_run": { "type": "boolean", "description": "Validate and preview expanded matrix without executing." },
                    "wait": { "type": "boolean", "description": "If true, block until the run completes (default: false for non-blocking AI control)." },
                    "wait_timeout_secs": { "type": "integer", "minimum": 1, "description": "Optional max seconds to wait when wait=true before returning in-progress status." }
                },
                "required": ["job"]
            }
        }),
        json!({
            "name": "wait_for_run",
            "description": "Wait for an active background run launched via submit_test_run to complete (or until timeout_secs elapses).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "timeout_secs": { "type": "integer", "minimum": 1, "default": 60 }
                },
                "required": ["run_id"]
            }
        }),
        json!({
            "name": "list_active_runs",
            "description": "List currently executing background test runs managed by this MCP server.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "send_server_command",
            "description": "Send a live console command (e.g. '/tps', '/gametest runall', '/op Bot_1') to the dedicated server stdin of an active run via IPC.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "command": { "type": "string", "minLength": 1 }
                },
                "required": ["run_id", "command"]
            }
        }),
        json!({
            "name": "search_mods",
            "description": "Search Modrinth or CurseForge for Minecraft mods matching a query, MC version, and loader.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 1 },
                    "mc_version": { "type": "string" },
                    "loader": { "type": "string", "enum": ["vanilla", "fabric", "neoforge", "forge", "quilt"] },
                    "source": { "type": "string", "enum": ["modrinth", "curseforge"], "default": "modrinth" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "apply_modpack",
            "description": "Sync a deming.toml or mods.json manifest into a sandboxed instance directory (supports dry_run).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "manifest_path": { "type": "string" },
                    "instance_dir": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                },
                "required": ["manifest_path", "instance_dir"]
            }
        }),
        json!({
            "name": "update_mod_state",
            "description": "Enable, disable, or remove a mod JAR inside a sandboxed instance directory (supports dry_run).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_dir": { "type": "string" },
                    "filename": { "type": "string" },
                    "state": { "type": "string", "enum": ["enable", "disable", "remove"] },
                    "dry_run": { "type": "boolean" }
                },
                "required": ["instance_dir", "filename", "state"]
            }
        }),
        json!({
            "name": "delete_instance",
            "description": "Delete a sandboxed instance directory inside the workspace (supports dry_run).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_dir": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                },
                "required": ["instance_dir"]
            }
        }),
        json!({
            "name": "analyze_crash_log",
            "description": "Classify and diagnose crashes (MixinConflict, ModDependency, OutOfMemory, JavaVersionMismatch, etc.) from a run_id+instance_id, a sandboxed instance_dir, or raw log_text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "Inspect archived logs for this run." },
                    "instance_id": { "type": "string", "description": "Target instance ID (or 'server') when using run_id." },
                    "instance_dir": { "type": "string" },
                    "log_text": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "batch_update_mods",
            "description": "Add, remove, enable, or disable multiple mods in a single call (supports dry_run).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instance_dir": { "type": "string" },
                    "manifest_path": { "type": "string" },
                    "mc_version": { "type": "string" },
                    "dry_run": { "type": "boolean" },
                    "operations": {
                        "type": "array",
                        "items": batch_op_schema
                    }
                },
                "required": ["instance_dir", "operations"]
            }
        }),
        json!({
            "name": "get_run_status",
            "description": "Get the full RunManifest (or live active status) for a specific run ID or archive name.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" }
                },
                "required": ["run_id"]
            }
        }),
        json!({
            "name": "get_run_report",
            "description": "Get the structured Manhattan Rust bot, Fleet benchmark, and Suite execution report (JSON and/or Markdown) for a completed run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "format": {
                        "type": "string",
                        "enum": ["json", "markdown"],
                        "default": "json"
                    }
                },
                "required": ["run_id"]
            }
        }),
        json!({
            "name": "list_runs",
            "description": "List archived and recent test runs.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "compare_runs",
            "description": "Diff two test runs (baseline_run_id vs target_run_id) showing pass/fail regressions, improvements, and startup duration deltas.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "baseline_run_id": { "type": "string" },
                    "target_run_id": { "type": "string" }
                },
                "required": ["baseline_run_id", "target_run_id"]
            }
        }),
        json!({
            "name": "tail_instance_logs",
            "description": "Tail recent log lines for an instance or server from a run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "instance_id": { "type": "string" },
                    "log_file": { "type": "string" },
                    "max_lines": { "type": "integer", "minimum": 1 }
                },
                "required": ["run_id"]
            }
        }),
        json!({
            "name": "search_logs",
            "description": "Search logs across all instances and the server in a run using a regular expression.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "regex": { "type": "string" },
                    "instance_id": { "type": "string" },
                    "case_sensitive": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "default": 200 }
                },
                "required": ["run_id", "regex"]
            }
        }),
        json!({
            "name": "capture_screenshot",
            "description": "Capture a live HWND screenshot via IPC (or load the latest archived screenshot) and return it as a multimodal image/png MCP content block alongside metadata.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "instance_id": { "type": "string" },
                    "include_image": { "type": "boolean", "default": true, "description": "Embed base64 image/png content block in MCP response." }
                },
                "required": ["run_id", "instance_id"]
            }
        }),
        json!({
            "name": "abort_run",
            "description": "Abort a specific active run or all active runs (both local MCP background runs and IPC runs).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "bisect_mod_conflict",
            "description": "Automatically binary-search a set of mod JARs to isolate which mod causes a failure/crash.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mc_version": { "type": "string" },
                    "loader": { "type": "string", "enum": ["vanilla", "fabric", "neoforge", "forge", "quilt"] },
                    "instance_dir": { "type": "string", "description": "Sandboxed instance directory whose mods/ folder contains the candidate JARs." },
                    "success_regex": { "type": "string", "default": "Sound engine started|Created: .* atlas|Done \\(" },
                    "failure_regex": { "type": "string", "default": "FATAL|Crash report|MixinApplyError|ModResolutionException" },
                    "timeout_secs": { "type": "integer", "minimum": 15, "default": 120 },
                    "cloak": { "type": "boolean", "default": true },
                    "dry_run": { "type": "boolean", "default": false }
                },
                "required": ["mc_version", "loader", "instance_dir"]
            }
        }),
    ]
}
