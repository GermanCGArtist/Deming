//! Job, instance, server, mod, account, and completion-rule specifications.

use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::ProcessPriority;

/// Supported Minecraft mod loaders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModLoader {
    Vanilla,
    Fabric,
    NeoForge,
    Forge,
    Quilt,
}

impl ModLoader {
    /// Short 2-letter monogram for compact terminal badges (`Vn`, `Fb`, `Nf`, `Fg`, `Qt`).
    pub const fn monogram(self) -> &'static str {
        match self {
            Self::Vanilla => "Vn",
            Self::Fabric => "Fb",
            Self::NeoForge => "Nf",
            Self::Forge => "Fg",
            Self::Quilt => "Qt",
        }
    }

    /// Lowercase slug identifier.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::Fabric => "fabric",
            Self::NeoForge => "neoforge",
            Self::Forge => "forge",
            Self::Quilt => "quilt",
        }
    }
}

/// Source from which a mod artifact is resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModSource {
    /// Local `.jar` file on disk.
    LocalPath(PathBuf),
    /// Mod hosted on Modrinth.
    Modrinth {
        project_id_or_slug: String,
        version_id: Option<String>,
    },
}

/// Account reference used to launch a Minecraft client instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountRef {
    /// Offline/development account with an arbitrary username.
    Offline { username: String },
    /// Authenticated Microsoft account.
    Microsoft { uuid: String, username: String },
}

/// Rule describing how an instance's test outcome is evaluated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TestCompletionRule {
    /// Passes if the process exits with code `0`.
    ExitCodeZero,
    /// Evaluates log output against success and optional failure regular expressions.
    LogPattern {
        success_regex: String,
        failure_regex: Option<String>,
    },
    /// Evaluates GameTest XML/JSON report files matching a glob pattern.
    GameTestReport { report_path_glob: String },
    /// Requires all nested completion rules to pass.
    Composite(Vec<TestCompletionRule>),
}

/// Specification for a single Minecraft client instance in a test job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstanceSpec {
    /// Unique identifier for this instance within the job.
    pub id: String,
    /// Target Minecraft version (e.g., `"1.21.4"`).
    pub mc_version: String,
    /// Mod loader to install and launch.
    pub loader: ModLoader,
    /// Optional specific mod loader version; uses latest compatible if `None`.
    pub loader_version: Option<String>,
    /// Mods to provision into this instance.
    #[serde(default)]
    pub mods: Vec<ModSource>,
    /// Account used to launch the client.
    pub account: AccountRef,
    /// Optional RAM limit in MiB; falls back to global default if `None`.
    pub ram_mb: Option<u64>,
    /// Optional CPU core limit; falls back to global default if `None`.
    pub cpu_cores: Option<usize>,
    /// Use this directory as the instance's game directory (`--gameDir`) instead of the
    /// per-run directory under the workspace. It is created if missing and is neither cleaned
    /// nor deleted by Deming, so callers can pre-populate it (options.txt, config, worlds, mods)
    /// and read results back from it (reports matched by `GameTestReport`) after the run.
    #[serde(default)]
    pub game_dir: Option<PathBuf>,
    /// Additional JVM arguments.
    #[serde(default)]
    pub jvm_args: Vec<String>,
    /// Additional Minecraft game arguments.
    #[serde(default)]
    pub game_args: Vec<String>,
    /// Rule used to determine whether this instance passed or failed.
    pub test_rule: TestCompletionRule,
    /// Cloak/hide the Minecraft window on Windows while preserving `PrintWindow` capture.
    #[serde(default)]
    pub cloak: bool,
    /// Number of automatic retry attempts on failure/flake (`0` = no retries).
    #[serde(default)]
    pub retries: u32,
    /// Automatically capture an HWND screenshot if the instance fails or times out.
    #[serde(default)]
    pub screenshot_on_failure: bool,
    /// Automatically capture an HWND screenshot when the completion rule matches.
    #[serde(default)]
    pub screenshot_on_ready: bool,
}

/// Declarative bulk matrix specification that expands into concrete [`InstanceSpec`] entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MatrixSpec {
    /// Minecraft versions to test (Cartesian product with `loaders` and `mod_sets`).
    pub mc_versions: Vec<String>,
    /// Mod loaders to test.
    pub loaders: Vec<ModLoader>,
    /// Optional list of mod sets; if empty, a single empty mod set is used.
    #[serde(default)]
    pub mod_sets: Vec<Vec<ModSource>>,
    /// Number of replica clients per matrix cell (defaults to `1`).
    #[serde(default = "default_replicas")]
    pub replicas: usize,
    /// Username template for generated offline accounts; `{index}` is replaced with 1-based index.
    #[serde(default)]
    pub username_template: Option<String>,
    /// Optional RAM limit per generated instance.
    #[serde(default)]
    pub ram_mb: Option<u64>,
    /// Optional CPU core limit per generated instance.
    #[serde(default)]
    pub cpu_cores: Option<usize>,
    /// Additional JVM arguments applied to every generated instance.
    #[serde(default)]
    pub jvm_args: Vec<String>,
    /// Additional game arguments applied to every generated instance.
    #[serde(default)]
    pub game_args: Vec<String>,
    /// Completion rule applied to every generated instance.
    pub test_rule: TestCompletionRule,
    /// Cloak generated instance windows on Windows.
    #[serde(default)]
    pub cloak: bool,
    /// Retry attempts per generated instance.
    #[serde(default)]
    pub retries: u32,
    /// Capture screenshot on failure for generated instances.
    #[serde(default)]
    pub screenshot_on_failure: bool,
    /// Capture screenshot on rule match for generated instances.
    #[serde(default)]
    pub screenshot_on_ready: bool,
}

fn default_replicas() -> usize {
    1
}

/// Specification for an optional dedicated server launched alongside client instances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServerSpec {
    /// Target Minecraft version.
    pub mc_version: String,
    /// Mod loader to install and launch.
    pub loader: ModLoader,
    /// Optional specific mod loader version.
    pub loader_version: Option<String>,
    /// Mods to provision onto the server.
    #[serde(default)]
    pub mods: Vec<ModSource>,
    /// Whether `online-mode` is enabled in `server.properties`.
    pub online_mode: bool,
    /// Optional TCP port override; chooses an available port if `None`.
    pub port: Option<u16>,
    /// Extra `server.properties` key-value overrides.
    #[serde(default)]
    pub server_properties: BTreeMap<String, String>,
    /// Regex pattern in server stdout indicating the server is ready for client connections.
    pub ready_pattern: String,
    /// Whether client instances should automatically connect to this server on launch.
    pub auto_connect_clients: bool,
    /// Optional RAM limit in MiB for the server JVM.
    pub ram_mb: Option<u64>,
    /// Console commands automatically sent to server stdin once `ready_pattern` matches.
    #[serde(default)]
    pub on_ready_commands: Vec<String>,
    /// Optional completion rule evaluated against server logs (enables server-only test jobs).
    #[serde(default)]
    pub test_rule: Option<TestCompletionRule>,
    /// Extra JVM arguments, after Deming's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jvm_args: Vec<String>,
    /// Extra environment variables of the server process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Temp directory of the server. Keep it short: the JDK's loopback pipe fails under long paths on Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_dir: Option<PathBuf>,
    /// Where the world comes from (`None`: the server generates one from `server_properties`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<WorldSource>,
    /// Optional CPU count for the server; falls back to the global default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<usize>,
    /// Optional process priority; falls back to the global one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<ProcessPriority>,
}

impl Default for ServerSpec {
    /// An offline vanilla server on a free port.
    fn default() -> Self {
        Self {
            mc_version: String::new(),
            loader: ModLoader::Vanilla,
            loader_version: None,
            mods: Vec::new(),
            online_mode: false,
            port: None,
            server_properties: BTreeMap::new(),
            ready_pattern: r"Done \(".to_string(),
            auto_connect_clients: true,
            ram_mb: None,
            on_ready_commands: Vec::new(),
            test_rule: None,
            jvm_args: Vec::new(),
            env: BTreeMap::new(),
            temp_dir: None,
            world: None,
            cpu_cores: None,
            priority: None,
        }
    }
}

/// Where a server's world comes from. The server always works on its own writable copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorldSource {
    /// The server generates the world from a seed.
    Generated {
        seed: String,
        /// `level-type`, e.g. `minecraft:normal` or `minecraft:flat`.
        #[serde(default)]
        level_type: Option<String>,
    },
    /// A world folder (the one that holds `level.dat`). It must not change while an experiment runs.
    Folder {
        path: PathBuf,
        /// File name prefixes to leave out of the copy.
        #[serde(default)]
        exclude: Vec<String>,
    },
    /// A zipped world, unpacked once into the cache and never written there.
    Snapshot {
        archive: PathBuf,
        /// Expected SHA-256 of the archive.
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        exclude: Vec<String>,
    },
}

/// Execution mode for a local Manhattan Rust bot engine group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum EngineMode {
    JoinProbe,
    FleetProbe,
    LeaseProbe,
    Worker,
}

impl EngineMode {
    /// All supported engine modes.
    pub const ALL: [EngineMode; 4] = [
        Self::JoinProbe,
        Self::FleetProbe,
        Self::LeaseProbe,
        Self::Worker,
    ];

    /// CLI subcommand argument passed to `manhattan-engine`.
    pub const fn as_cli_arg(self) -> &'static str {
        match self {
            Self::JoinProbe => "join-probe",
            Self::FleetProbe => "fleet-probe",
            Self::LeaseProbe => "lease-probe",
            Self::Worker => "worker",
        }
    }

    /// Human-readable label for UI display and reports.
    pub const fn label(self) -> &'static str {
        match self {
            Self::JoinProbe => "Join Probe",
            Self::FleetProbe => "Fleet Probe",
            Self::LeaseProbe => "Lease Probe",
            Self::Worker => "Worker",
        }
    }
}

/// A local Manhattan Rust bot process managing one offline Minecraft connection per worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EngineSpec {
    /// Unique identifier for this engine group within the job (1-16 ASCII alphanumeric or `_`).
    pub id: String,
    /// Offline worker identities managed by this engine process.
    pub workers: Vec<String>,
    /// Require a compatible Fleet v5 `welcome` handshake.
    #[serde(default)]
    pub require_fleet: bool,
    /// Require acquiring a Fleet work lease during the probe.
    #[serde(default)]
    pub require_lease: bool,
    /// Explicit execution mode (`join-probe`, `fleet-probe`, `lease-probe`, or `worker`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<EngineMode>,
    /// Optional per-engine override path to the `manhattan-engine` executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    /// Optional RAM reservation in MiB for scheduler accounting (defaults to `256`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_mb: Option<u64>,
    /// Optional worker timeout override passed via `MANHATTAN_WORKER_TIMEOUT_SECS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_timeout_secs: Option<u64>,
    /// Optional extra environment variables passed to the engine process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// How often a dead Engine is started again while the server still has work.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub restarts: u32,
    /// Optional CPU count for the process; falls back to the global default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<usize>,
    /// Optional process priority; falls back to the global one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<ProcessPriority>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Default for EngineSpec {
    /// A join probe without workers.
    fn default() -> Self {
        Self {
            id: String::new(),
            workers: Vec::new(),
            require_fleet: false,
            require_lease: false,
            mode: None,
            binary_path: None,
            ram_mb: None,
            worker_timeout_secs: None,
            env: BTreeMap::new(),
            restarts: 0,
            cpu_cores: None,
            priority: None,
        }
    }
}

impl EngineSpec {
    /// Resolves the effective [`EngineMode`] from `mode`, `require_lease`, and `require_fleet`.
    pub fn resolved_mode(&self) -> EngineMode {
        if let Some(mode) = self.mode {
            mode
        } else if self.require_lease {
            EngineMode::LeaseProbe
        } else if self.require_fleet {
            EngineMode::FleetProbe
        } else {
            EngineMode::JoinProbe
        }
    }

    /// Returns `true` when Fleet v5 handshake verification is required.
    pub fn effective_require_fleet(&self) -> bool {
        self.require_fleet
            || matches!(
                self.resolved_mode(),
                EngineMode::FleetProbe | EngineMode::LeaseProbe | EngineMode::Worker
            )
    }

    /// Returns `true` when Fleet work-lease verification is required.
    pub fn effective_require_lease(&self) -> bool {
        self.require_lease || matches!(self.resolved_mode(), EngineMode::LeaseProbe)
    }

    /// Effective scheduler RAM reservation in MiB (defaults to 256 MiB).
    pub fn effective_ram_mb(&self) -> u64 {
        self.ram_mb.unwrap_or(256)
    }
}

/// Top-level specification for a multi-instance (and optional server) test job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TestJobSpec {
    /// Human-readable name of the test job.
    pub name: String,
    /// Client instances to run as part of this job.
    #[serde(default)]
    pub instances: Vec<InstanceSpec>,
    /// Local Manhattan Rust bot engine groups to run against the dedicated server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<EngineSpec>,
    /// Optional declarative matrix that expands into additional client instances.
    #[serde(default)]
    pub matrix: Option<MatrixSpec>,
    /// Optional dedicated server to start before connecting clients.
    #[serde(default)]
    pub server: Option<ServerSpec>,
    /// Overall job timeout in seconds.
    pub timeout_secs: u64,
    /// If `true`, abort remaining instances as soon as any instance fails.
    #[serde(default)]
    pub fail_fast: bool,
    /// If `true`, cloak all client windows on Windows during execution.
    #[serde(default)]
    pub cloak_windows: bool,
}

impl TestJobSpec {
    /// Returns a cloned [`TestJobSpec`] with `matrix` expanded into `instances`
    /// and job-level `cloak_windows` propagated to all instances.
    pub fn expanded(&self) -> Self {
        let mut out = self.clone();
        if let Some(ref matrix) = self.matrix {
            let mod_sets: Vec<Vec<ModSource>> = if matrix.mod_sets.is_empty() {
                vec![Vec::new()]
            } else {
                matrix.mod_sets.clone()
            };
            let replicas = matrix.replicas.max(1);
            let tmpl = matrix
                .username_template
                .as_deref()
                .unwrap_or("Bot_{index}");
            let mut global_idx = out.instances.len();
            for mc_ver in &matrix.mc_versions {
                let ver_tag = mc_ver.replace('.', "");
                for &loader in &matrix.loaders {
                    for (set_idx, mods) in mod_sets.iter().enumerate() {
                        for rep in 1..=replicas {
                            global_idx += 1;
                            let id = if mod_sets.len() > 1 {
                                format!("{}-{}-m{}-c{}", loader.monogram().to_ascii_lowercase(), ver_tag, set_idx + 1, rep)
                            } else {
                                format!("{}-{}-c{}", loader.monogram().to_ascii_lowercase(), ver_tag, rep)
                            };
                            let raw_user = tmpl.replace("{index}", &global_idx.to_string());
                            let username: String = raw_user
                                .chars()
                                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                                .take(16)
                                .collect();
                            let username = if username.is_empty() {
                                format!("Bot_{global_idx}")
                            } else {
                                username
                            };
                            out.instances.push(InstanceSpec {
                                id,
                                mc_version: mc_ver.clone(),
                                loader,
                                loader_version: None,
                                mods: mods.clone(),
                                account: AccountRef::Offline { username },
                                ram_mb: matrix.ram_mb,
                                cpu_cores: matrix.cpu_cores,
                                game_dir: None,
                                jvm_args: matrix.jvm_args.clone(),
                                game_args: matrix.game_args.clone(),
                                test_rule: matrix.test_rule.clone(),
                                cloak: matrix.cloak || self.cloak_windows,
                                retries: matrix.retries,
                                screenshot_on_failure: matrix.screenshot_on_failure,
                                screenshot_on_ready: matrix.screenshot_on_ready,
                            });
                        }
                    }
                }
            }
        }
        if self.cloak_windows {
            for inst in &mut out.instances {
                inst.cloak = true;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_job_spec_json_round_trip() {
        let mut server_props = BTreeMap::new();
        server_props.insert("gamemode".to_string(), "creative".to_string());
        server_props.insert("difficulty".to_string(), "peaceful".to_string());

        let spec = TestJobSpec {
            name: "fabric-multiplayer-smoke".to_string(),
            engines: Vec::new(),
            instances: vec![
                InstanceSpec {
                    id: "client-1".to_string(),
                    mc_version: "1.21.4".to_string(),
                    loader: ModLoader::Fabric,
                    loader_version: Some("0.16.10".to_string()),
                    mods: vec![
                        ModSource::LocalPath(PathBuf::from("mods/example-mod.jar")),
                        ModSource::Modrinth {
                            project_id_or_slug: "fabric-api".to_string(),
                            version_id: Some("0.115.0+1.21.4".to_string()),
                        },
                    ],
                    account: AccountRef::Offline {
                        username: "TesterOne".to_string(),
                    },
                    ram_mb: Some(2048),
                    cpu_cores: Some(2),
                    jvm_args: vec!["-XX:+UseG1GC".to_string()],
                game_dir: None,
                    game_args: vec!["--width".to_string(), "1280".to_string()],
                    test_rule: TestCompletionRule::Composite(vec![
                        TestCompletionRule::ExitCodeZero,
                        TestCompletionRule::LogPattern {
                            success_regex: r"All tests passed".to_string(),
                            failure_regex: Some(r"FATAL|AssertionError".to_string()),
                        },
                        TestCompletionRule::GameTestReport {
                            report_path_glob: "reports/*.xml".to_string(),
                        },
                    ]),
                    cloak: true,
                    retries: 1,
                    screenshot_on_failure: true,
                    screenshot_on_ready: false,
                },
                InstanceSpec {
                    id: "client-2".to_string(),
                    mc_version: "1.21.4".to_string(),
                    loader: ModLoader::NeoForge,
                    loader_version: None,
                    mods: vec![],
                    account: AccountRef::Microsoft {
                        uuid: "00000000-0000-0000-0000-000000000001".to_string(),
                        username: "TesterTwo".to_string(),
                    },
                    ram_mb: None,
                    cpu_cores: None,
                    jvm_args: vec![],
                    game_dir: None,
                    game_args: vec![],
                    test_rule: TestCompletionRule::ExitCodeZero,
                    cloak: false,
                    retries: 0,
                    screenshot_on_failure: false,
                    screenshot_on_ready: false,
                },
            ],
            matrix: None,
            server: Some(ServerSpec {
                mc_version: "1.21.4".to_string(),
                loader: ModLoader::Fabric,
                loader_version: Some("0.16.10".to_string()),
                mods: vec![ModSource::LocalPath(PathBuf::from("mods/example-mod.jar"))],
                online_mode: false,
                port: Some(25565),
                server_properties: server_props,
                ready_pattern: r"Done \([0-9.]+s\)! For help, type".to_string(),
                auto_connect_clients: true,
                ram_mb: Some(4096),
                on_ready_commands: vec!["/tps".to_string()],
                test_rule: None,
                ..ServerSpec::default()
            }),
            timeout_secs: 300,
            fail_fast: false,
            cloak_windows: false,
        };

        let json = serde_json::to_string_pretty(&spec).unwrap();
        let parsed: TestJobSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, spec);
    }

    #[test]
    fn matrix_expansion_generates_cartesian_instances() {
        let spec = TestJobSpec {
            name: "bulk-matrix".to_string(),
            engines: Vec::new(),
            instances: vec![],
            matrix: Some(MatrixSpec {
                mc_versions: vec!["1.21.4".to_string(), "1.21.1".to_string()],
                loaders: vec![ModLoader::Fabric, ModLoader::NeoForge],
                mod_sets: vec![],
                replicas: 2,
                username_template: Some("Bot_{index}".to_string()),
                ram_mb: Some(2048),
                cpu_cores: Some(2),
                jvm_args: vec![],
                game_args: vec![],
                test_rule: TestCompletionRule::ExitCodeZero,
                cloak: true,
                retries: 1,
                screenshot_on_failure: true,
                screenshot_on_ready: false,
            }),
            server: None,
            timeout_secs: 180,
            fail_fast: true,
            cloak_windows: true,
        };

        let expanded = spec.expanded();
        assert_eq!(expanded.instances.len(), 8);
        assert!(expanded.instances.iter().all(|i| i.cloak && i.retries == 1));
        assert_eq!(expanded.instances[0].id, "fb-1214-c1");
        assert_eq!(
            expanded.instances[0].account,
            AccountRef::Offline {
                username: "Bot_1".to_string()
            }
        );
    }

    #[test]
    fn engine_spec_parses_all_manhattan_modes_and_round_trips() {
        let raw = r#"{
            "name": "manhattan-modes",
            "engines": [
                { "id": "join_a", "workers": ["Rust01"] },
                { "id": "fleet_a", "workers": ["Rust02"], "require_fleet": true },
                { "id": "lease_a", "workers": ["Rust03"], "require_fleet": true, "require_lease": true },
                { "id": "worker_a", "workers": ["Rust04", "Rust05"], "require_fleet": true, "mode": "worker", "ram_mb": 384, "worker_timeout_secs": 600 }
            ],
            "timeout_secs": 120
        }"#;

        let parsed: TestJobSpec = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.engines.len(), 4);
        assert_eq!(parsed.engines[0].resolved_mode(), EngineMode::JoinProbe);
        assert!(!parsed.engines[0].effective_require_fleet());
        assert_eq!(parsed.engines[1].resolved_mode(), EngineMode::FleetProbe);
        assert!(parsed.engines[1].effective_require_fleet());
        assert_eq!(parsed.engines[2].resolved_mode(), EngineMode::LeaseProbe);
        assert!(parsed.engines[2].effective_require_lease());
        assert_eq!(parsed.engines[3].resolved_mode(), EngineMode::Worker);
        assert_eq!(parsed.engines[3].effective_ram_mb(), 384);
        assert_eq!(parsed.engines[3].worker_timeout_secs, Some(600));

        let serialized = serde_json::to_string(&parsed).unwrap();
        let round_tripped: TestJobSpec = serde_json::from_str(&serialized).unwrap();
        assert_eq!(round_tripped, parsed);
    }
}
