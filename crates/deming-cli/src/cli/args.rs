//! Clap CLI argument and subcommand definitions for `deming`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use deming_core::{ModLoader, ProcessPriority};

use crate::pack_ops::SearchSource;

/// Deming: Pure Rust Minecraft Java Edition mod test orchestrator.
#[derive(Debug, Parser)]
#[command(name = "deming", version, about = "Minecraft Java Edition automated mod test runner")]
pub struct Cli {
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,

    /// Path to the Deming config JSON file.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Inspect or update global Deming configuration.
    Config(ConfigCommand),
    /// Manage offline and Microsoft accounts.
    Account(AccountCommand),
    /// Submit, inspect, or abort test runs.
    Run(RunCommand),
    /// Search Modrinth or CurseForge for mods.
    Search(SearchArgs),
    /// Add a mod to a `deming.toml` or `mods.json` manifest.
    Add(AddArgs),
    /// Synchronize an instance's `mods/` directory and `deming.lock` with a manifest.
    Sync(SyncArgs),
    /// Binary-search a crashing mods/ directory to isolate the culprit mod JAR.
    Bisect(BisectArgs),
    /// Check, run, and run suite batches for Manhattan Rust bots.
    Bots(BotsCommand),
    /// Check for, download, or fetch-and-build Deming updates from GitHub.
    Update(UpdateCommand),
    /// Launch the stdio JSON-RPC 2.0 MCP server.
    Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LoaderArg {
    Vanilla,
    Fabric,
    #[value(name = "neoforge")]
    NeoForge,
    Forge,
    Quilt,
}

impl From<LoaderArg> for ModLoader {
    fn from(value: LoaderArg) -> Self {
        match value {
            LoaderArg::Vanilla => ModLoader::Vanilla,
            LoaderArg::Fabric => ModLoader::Fabric,
            LoaderArg::NeoForge => ModLoader::NeoForge,
            LoaderArg::Forge => ModLoader::Forge,
            LoaderArg::Quilt => ModLoader::Quilt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SourceArg {
    Modrinth,
    #[value(name = "curseforge")]
    CurseForge,
}

impl From<SourceArg> for SearchSource {
    fn from(value: SourceArg) -> Self {
        match value {
            SourceArg::Modrinth => SearchSource::Modrinth,
            SourceArg::CurseForge => SearchSource::CurseForge,
        }
    }
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Search query string.
    pub query: String,
    /// Filter by Minecraft version (e.g. `1.21.4`).
    #[arg(long)]
    pub mc_version: Option<String>,
    /// Filter by mod loader.
    #[arg(long, value_enum)]
    pub loader: Option<LoaderArg>,
    /// Mod source provider.
    #[arg(long, value_enum, default_value_t = SourceArg::Modrinth)]
    pub source: SourceArg,
    /// Maximum number of results to return.
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct AddArgs {
    /// Modrinth project slug or ID to add.
    pub slug: String,
    /// Path to `deming.toml` or `mods.json`.
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    /// Target Minecraft version (used if creating or updating manifest).
    #[arg(long)]
    pub mc_version: Option<String>,
    /// Target mod loader (used if creating or updating manifest).
    #[arg(long, value_enum)]
    pub loader: Option<LoaderArg>,
    /// Optional pinned Modrinth version ID.
    #[arg(long)]
    pub version_id: Option<String>,
}

#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Path to `deming.toml` or `mods.json`.
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    /// Target instance directory containing `mods/` and `deming.lock`.
    #[arg(long)]
    pub instance: Option<PathBuf>,
    /// Preview diff and lockfile without modifying disk.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct ConfigCommand {
    #[command(subcommand)]
    pub action: ConfigAction,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Print the current configuration.
    Get,
    /// Update configuration fields and persist to disk.
    Set(ConfigSetArgs),
}

#[derive(Debug, Args, Default)]
pub struct ConfigSetArgs {
    /// Root workspace directory for caches, instances, servers, runs, and accounts.
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    /// Maximum combined RAM in MiB across concurrent instances.
    #[arg(long)]
    pub max_ram_mb: Option<u64>,
    /// Maximum number of concurrent instances.
    #[arg(long)]
    pub max_concurrent: Option<usize>,
    /// Default CPU cores per instance.
    #[arg(long)]
    pub cpu_cores: Option<usize>,
    /// Default RAM in MiB per instance.
    #[arg(long)]
    pub default_ram_mb: Option<u64>,
    /// OS process priority for launched JVMs.
    #[arg(long, value_enum)]
    pub priority: Option<PriorityArg>,
    /// Absolute path to the local Manhattan Rust `manhattan-engine` executable.
    #[arg(long, value_name = "PATH")]
    pub manhattan_engine: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PriorityArg {
    #[value(name = "below-normal")]
    BelowNormal,
    #[value(name = "normal")]
    Normal,
    #[value(name = "above-normal")]
    AboveNormal,
    #[value(name = "high")]
    High,
}

impl From<PriorityArg> for ProcessPriority {
    fn from(value: PriorityArg) -> Self {
        match value {
            PriorityArg::BelowNormal => ProcessPriority::BelowNormal,
            PriorityArg::Normal => ProcessPriority::Normal,
            PriorityArg::AboveNormal => ProcessPriority::AboveNormal,
            PriorityArg::High => ProcessPriority::High,
        }
    }
}

#[derive(Debug, Args)]
pub struct AccountCommand {
    #[command(subcommand)]
    pub action: AccountAction,
}

#[derive(Debug, Subcommand)]
pub enum AccountAction {
    /// List all stored accounts.
    List,
    /// Create and store a deterministic offline/dev account.
    AddOffline {
        /// Minecraft username (1-16 ASCII alphanumeric or underscore).
        username: String,
    },
    /// Authenticate a Microsoft account via OAuth Device-Code flow.
    LoginMsa {
        /// Optional Azure/Xbox OAuth client ID override.
        #[arg(long)]
        client_id: Option<String>,
    },
    /// Remove a stored account by UUID.
    Remove {
        /// Account UUID to remove.
        uuid: String,
    },
}

#[derive(Debug, Args)]
pub struct RunCommand {
    #[command(subcommand)]
    pub action: RunAction,
}

#[derive(Debug, Subcommand)]
pub enum RunAction {
    /// Submit and execute a test job from a JSON specification file.
    Submit {
        /// Path to the TestJobSpec JSON file.
        job_file: PathBuf,
        /// Use this UUID as the run id instead of a random one (lets the caller know the id
        /// while the run is still going, e.g. for `run abort`).
        #[arg(long)]
        run_id: Option<uuid::Uuid>,
        /// Cloak all client windows on Windows during execution while keeping screenshots functional.
        #[arg(long)]
        cloak: bool,
        /// Override path to the `manhattan-engine` executable for engines in this job.
        #[arg(long, value_name = "PATH")]
        engine_bin: Option<PathBuf>,
        /// Optional output path to write a Markdown Manhattan bot report after the run finishes.
        #[arg(long, value_name = "PATH")]
        report_md: Option<PathBuf>,
        /// Optional output path to write a JSON Manhattan bot report after the run finishes.
        #[arg(long, value_name = "PATH")]
        report_json: Option<PathBuf>,
    },
    /// Render or export a Manhattan Rust bot report (or run summary) for a completed run.
    Report {
        /// Run UUID or run folder/archive name.
        run_id: String,
        /// Output format (`text`, `markdown`, or `json`).
        #[arg(long, value_enum, default_value_t = ReportFormatArg::Text)]
        format: ReportFormatArg,
        /// Optional output file path instead of stdout.
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// Capture the main window of a running process (any PID) into a PNG file.
    Capture {
        /// OS process id whose largest visible window is captured.
        pid: u32,
        /// Output PNG path.
        out: PathBuf,
    },
    /// Show the manifest/status of a run.
    Status {
        /// Run UUID or run folder/archive name.
        run_id: String,
    },
    /// Search or view logs from a run.
    Logs {
        /// Run UUID or run folder/archive name.
        run_id: String,
        /// Filter logs to a specific instance ID (or "server").
        #[arg(long)]
        instance: Option<String>,
        /// Filter log lines using a regular expression.
        #[arg(long)]
        grep: Option<String>,
    },
    /// Capture or inspect screenshots for an instance in a run.
    Screenshot {
        /// Run UUID or run folder/archive name.
        run_id: String,
        /// Target instance ID.
        instance_id: String,
    },
    /// Request abort of a specific run or all active runs via IPC.
    Abort {
        /// Optional run ID; aborts all runs if omitted.
        run_id: Option<String>,
    },
    /// List archived and recent test runs.
    List,
}

#[derive(Debug, Args)]
pub struct BisectArgs {
    /// Target Minecraft version (e.g. `1.21.4`).
    #[arg(long)]
    pub mc_version: String,
    /// Target mod loader.
    #[arg(long, value_enum)]
    pub loader: LoaderArg,
    /// Path to the instance directory or `mods/` directory containing candidate JARs.
    #[arg(long)]
    pub mods_dir: PathBuf,
    /// Regex matching a healthy startup/test pass.
    #[arg(long, default_value = r"Sound engine started|Created: .* atlas|Done \(")]
    pub success_regex: String,
    /// Regex matching a crash or fatal error.
    #[arg(long, default_value = r"FATAL|Crash report|MixinApplyError|ModResolutionException")]
    pub failure_regex: String,
    /// Timeout per bisection step in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout_secs: u64,
    /// Cloak client windows on Windows during bisection.
    #[arg(long, default_value_t = true)]
    pub cloak: bool,
    /// Preview candidate count and step estimate without running Minecraft.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct UpdateCommand {
    #[command(subcommand)]
    pub action: UpdateAction,
}

#[derive(Debug, Subcommand)]
pub enum UpdateAction {
    /// Check GitHub for newer Releases and branch commits.
    Check {
        /// Branch to check for source commits (default: `main`).
        #[arg(long, default_value = "main")]
        branch: String,
    },
    /// Download and install the latest prebuilt GitHub Release binary.
    Install,
    /// Fetch latest source from GitHub, run `cargo build --workspace --release`, and swap binaries.
    Build {
        /// Git branch, tag, or commit to fetch and build (default: `main`).
        #[arg(long, default_value = "main")]
        git_ref: String,
        /// Optional local repository path (defaults to config `source_repo_dir` or `<workspace>/src/deming`).
        #[arg(long)]
        repo_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReportFormatArg {
    Text,
    Markdown,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BotsModeArg {
    #[value(name = "join-probe")]
    JoinProbe,
    #[value(name = "fleet-probe")]
    FleetProbe,
    #[value(name = "lease-probe")]
    LeaseProbe,
    Worker,
}

impl From<BotsModeArg> for deming_core::EngineMode {
    fn from(value: BotsModeArg) -> Self {
        match value {
            BotsModeArg::JoinProbe => Self::JoinProbe,
            BotsModeArg::FleetProbe => Self::FleetProbe,
            BotsModeArg::LeaseProbe => Self::LeaseProbe,
            BotsModeArg::Worker => Self::Worker,
        }
    }
}

#[derive(Debug, Args)]
pub struct BotsCommand {
    #[command(subcommand)]
    pub action: BotsAction,
}

#[derive(Debug, Subcommand)]
pub enum BotsAction {
    /// Verify the configured `manhattan-engine` binary path.
    Check {
        /// Optional explicit path override to `manhattan-engine`.
        #[arg(long, value_name = "PATH")]
        engine_bin: Option<PathBuf>,
    },
    /// Run Manhattan Rust bots against an auto-provisioned local 26.3 server.
    Run(Box<BotsRunArgs>),
    /// Execute a Manhattan suite directory in batches and emit results.jsonl, summary.json, and report.md.
    Suite(Box<BotsSuiteArgs>),
}

#[derive(Debug, Args)]
pub struct BotsRunArgs {
    /// Job name for the run manifest.
    #[arg(long, default_value = "manhattan-bots")]
    pub name: String,
    /// Execution mode (`join-probe`, `fleet-probe`, `lease-probe`, or `worker`).
    #[arg(long, value_enum, default_value_t = BotsModeArg::Worker)]
    pub mode: BotsModeArg,
    /// Comma-separated list of offline worker usernames (e.g. `Rust01,Rust02,Rust03,Rust04`).
    #[arg(long, default_value = "Rust01,Rust02")]
    pub workers: String,
    /// Number of `manhattan-engine` processes to split workers across.
    #[arg(long, default_value_t = 1)]
    pub groups: usize,
    /// Target Minecraft version.
    #[arg(long, default_value = "26.3")]
    pub mc_version: String,
    /// Server mod loader (defaults to `vanilla` for `join-probe`, `fabric` otherwise).
    #[arg(long, value_enum)]
    pub loader: Option<LoaderArg>,
    /// Server mod loader version (defaults to `0.20.1` when loader is `fabric`).
    #[arg(long)]
    pub loader_version: Option<String>,
    /// Path to `manhattan-fleet-server-*.jar`.
    #[arg(long, value_name = "PATH")]
    pub fleet_jar: Option<PathBuf>,
    /// Path to `manhattan-fleet-benchbridge-*.jar`.
    #[arg(long, value_name = "PATH")]
    pub bench_jar: Option<PathBuf>,
    /// Additional server mod JARs to provision.
    #[arg(long = "extra-mod", value_name = "PATH")]
    pub extra_mods: Vec<PathBuf>,
    /// Optional `manhattan-fleet-bench` scenario name (e.g. `rust_clear_4`, `rust_leases_4`).
    #[arg(long)]
    pub scenario: Option<String>,
    /// Optional path to a `manhattan-suite-manifest` JSON file.
    #[arg(long, value_name = "PATH")]
    pub suite_manifest: Option<PathBuf>,
    /// Optional `manhattan-suite-batch` file (many cases per server); its bots replace `--workers`.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["suite_manifest", "scenario", "real_project"])]
    pub suite_batch: Option<PathBuf>,
    /// Optional project file for one real Fleet job (`manhattan-real-project`).
    #[arg(long, value_name = "PATH", conflicts_with_all = ["suite_manifest", "scenario"])]
    pub real_project: Option<PathBuf>,
    /// Extra `server.properties` entry, e.g. `manhattan-real-timeout=1800` (repeatable; wins over the defaults).
    #[arg(long = "server-prop", value_name = "KEY=VALUE")]
    pub server_props: Vec<String>,
    /// How often a dead Engine is started again.
    #[arg(long, default_value_t = 0)]
    pub engine_restarts: u32,
    /// Dedicated server RAM allocation in MiB.
    #[arg(long, default_value_t = 2048)]
    pub server_ram_mb: u64,
    /// Override path to the `manhattan-engine` executable.
    #[arg(long, value_name = "PATH")]
    pub engine_bin: Option<PathBuf>,
    /// Overall job timeout in seconds.
    #[arg(long, default_value_t = 300)]
    pub timeout: u64,
    /// Optional output path for Markdown report.
    #[arg(long, value_name = "PATH")]
    pub report_md: Option<PathBuf>,
    /// Optional output path for JSON report.
    #[arg(long, value_name = "PATH")]
    pub report_json: Option<PathBuf>,
    /// Print the generated TestJobSpec without executing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct BotsSuiteArgs {
    /// Directory containing generated Manhattan suite case JSON files.
    #[arg(long, value_name = "DIR")]
    pub cases: PathBuf,
    /// Comma-separated family filter.
    #[arg(long, default_value = "")]
    pub families: String,
    /// Optional area filter.
    #[arg(long)]
    pub area: Option<String>,
    /// Optional maximum number of cases to run.
    #[arg(long)]
    pub limit: Option<usize>,
    /// Number of cases per Deming server batch.
    #[arg(long, default_value_t = 20)]
    pub batch_size: usize,
    /// Comma-separated worker identities for the suite engine.
    #[arg(long, default_value = "Rust01")]
    pub workers: String,
    /// Path to `manhattan-fleet-server-*.jar`.
    #[arg(long, value_name = "PATH")]
    pub fleet_jar: Option<PathBuf>,
    /// Path to `manhattan-fleet-benchbridge-*.jar`.
    #[arg(long, value_name = "PATH")]
    pub bench_jar: Option<PathBuf>,
    /// Fabric loader version for the 26.3 server.
    #[arg(long, default_value = "0.20.1")]
    pub loader_version: String,
    /// Dedicated server RAM allocation in MiB.
    #[arg(long, default_value_t = 2048)]
    pub server_ram_mb: u64,
    /// Override path to the `manhattan-engine` executable.
    #[arg(long, value_name = "PATH")]
    pub engine_bin: Option<PathBuf>,
    /// Extra timeout padding in seconds added per batch.
    #[arg(long, default_value_t = 120)]
    pub timeout_pad: u64,
    /// Output directory for `results.jsonl`, `summary.json`, and `report.md`.
    #[arg(long, default_value = "tmp/rust-suite-out", value_name = "DIR")]
    pub out: PathBuf,
    /// Preview discovered cases and batch plan without executing.
    #[arg(long)]
    pub dry_run: bool,
}
