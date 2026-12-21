![Deming Banner](assets/deming-banner.png)

# Deming

[![License: MIT](https://img.shields.io/badge/License-MIT-emerald.svg)](LICENSE)
[![Platform: Windows](https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011-blue.svg)]()
[![Rust: 2021](https://img.shields.io/badge/Rust-2021%20Edition-orange.svg)]()

> **High-Throughput Parallel Minecraft Java Edition Mod Testing & Orchestration Engine**  
> *Pure Rust desktop app, JSON CLI, and Model Context Protocol (MCP) server for automated, deterministic mod testing across Vanilla, Fabric, NeoForge, Forge, and Quilt.*

---

## Overview

**Deming** is a high-performance orchestration and test-automation platform tailored specifically for Minecraft Java Edition mod developers, modpack authors, CI/CD pipelines, and AI coding agents.

Named in honor of W. Edwards Deming and the continuous improvement philosophy (PDCA), Deming transforms manual mod debugging, dependency updates, and compatibility matrices into deterministic, repeatable, and automated execution jobs. Deming lets you launch, coordinate, evaluate, and snapshot multiple Minecraft client and server instances concurrently on a single machine—all backed by strict OS-level resource isolation and failure safety.

---

## Key Features

- 🤖 **Non-Blocking Multimodal AI / MCP Server (`deming mcp`)**  
  Built from the ground up for agentic workflows. Concurrent stdio JSON-RPC 2.0 MCP server with auto-generated `schemars` tool schemas, non-blocking background runs (`submit_test_run` + `wait_for_run` + `list_active_runs`), multimodal `image/png` screenshots, live server stdin commands (`send_server_command`), run regression diffs (`compare_runs`), cross-instance log search, MCP Resources (`deming://`), and MCP Prompts.

- 🔀 **Bulk Matrix Fan-Out & Automated Mod Bisector**  
  Declaratively expand `mc_versions × loaders × mod_sets × replicas` via `matrix` in `TestJobSpec`, backed by a two-phase prepare → execute pipeline, Windows `DWMWA_CLOAK` window cloaking (`--cloak`), flake retries, `fail_fast`, server-only jobs, and automated `O(log N)` parallel mod-conflict bisection (`deming bisect` / `bisect_mod_conflict`).

- 🔄 **Built-In GitHub Self-Updater (Releases + Fetch & Build)**  
  Check for new GitHub releases or branch commits (`deming update check`), install prebuilt releases (`deming update install`), or fetch the latest source from GitHub and run `cargo build --workspace --release` with Windows-safe atomic binary swap (`deming update build` or one-click in the GUI).

- 📦 **Manifest-Driven Package Management (`deming.toml` & `deming.lock`)**  
  Declaratively define mod dependencies with `deming.toml` and pin exact mod versions, download URLs, and SHA-256 hashes via `deming.lock`. Perform Modrinth searches (`deming search`), add dependencies (`deming add`), and run syncs with dry-run verification (`deming sync --dry-run`).

- 🎒 **Modpack Ingestion (.mrpack & CurseForge)**  
  Direct support for importing Modrinth modpack archives (`.mrpack`) and CurseForge modpacks, extracting manifests, resolving required client/server dependencies, and running test matrices automatically.

- ⚡ **Multi-Loader Matrix Testing**  
  First-class support across the entire modern Minecraft Java ecosystem:
  - **Vanilla**
  - **Fabric**
  - **NeoForge**
  - **Forge**
  - **Quilt**  
  Resolves loader meta manifests, Maven library dependencies, server runtimes, and local or Modrinth mod sources seamlessly.

- 🔒 **OS-Enforced Limits & Windows Job Objects**  
  Uses native Windows Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) to guarantee zero orphaned `javaw.exe` instances. Fine-grained CPU core affinity, process priority controls (`Normal`, `BelowNormal`, `Idle`), RAM caps, and instant sub-millisecond **Stop / Abort All** job termination.

- 🌐 **Orchestrated Dedicated Server + Multi-Client Auto-Connect**  
  Automate complex multiplayer scenarios. Deming launches a temporary local dedicated server, waits for the world ready indicator, and spins up multiple client instances configured to automatically connect (`--quickPlayMultiplayer` or legacy parameters).

- 🔑 **Multi-Account Management**  
  Manage offline development accounts (with deterministic UUID v3 generation) for fast local iteration, side-by-side with Microsoft Authentication (MSA) via OAuth 2.0 Device-Code flow (Xbox Live, XSTS, and Minecraft session tokens) for online compatibility testing.

- 📸 **Native Window Screenshot Capture & Window Cloaking**  
  Captures native OS window buffers (`PrintWindow` / `BitBlt`) directly via HWND discovery and PID matching to generate visual artifacts of main menus, in-game states, or crash HUDs without requiring in-game mods. Optional `--cloak` mode runs instances without cluttering your desktop or taskbar while preserving full capture capabilities.

- 📊 **Crash Log Analysis & Diagnostic Tools**  
  Specialized diagnostic parsing analyzes crash reports, stack traces, and mod conflicts to pinpoint culprits and recommend remediation steps.

- 🗃️ **Structured Run Archiving & Retention**  
  Every test run is isolated into a structured directory with `manifest.json`, stdout/stderr logs, screenshots, JUnit/GameTest XML reports, and rule evaluation outcomes. Automatic retention policies handle pruning and `.zip` archiving.

- 🖥️ **ModsUndBots / Liskov Terminal GUI (4 Theme Presets)**  
  Sharp 0px-radius terminal desktop interface built with `eframe`/`egui` featuring 4 live-switchable presets (**Synth Terminal**, **Gruvbox Pixel**, **Tokyo Night**, **Drafting Paper**), 16×16 dot-grid backdrop, pixel-segmented slot/RAM bars, `Ctrl+P` Command Palette, AI / MCP Hub, emergency **ABORT ALL** kill switch, and built-in GitHub self-updater.

---

## Workspace Crates Architecture

Deming is engineered as a clean, modular Rust workspace:

```
crates/
├── deming-core      # Domain models, config schemas, lockfiles, mod manifests, job specs & events
├── deming-fetch     # Mojang metadata, loader resolvers, Adoptium Java JRE manager, Modrinth client
├── deming-auth      # Microsoft Device-Code OAuth, Xbox Live/XSTS, offline UUID accounts & keystore
├── deming-runner    # Windows Job Objects, process scheduler, server/client runners, HWND capture
├── deming-archive   # Run storage, buffered log writers, manifest serialization, zip compression & pruning
├── deming-ipc       # Inter-process communication protocol & server for GUI/CLI/MCP live sync
├── deming-engine    # Shared test job orchestrator, streaming Manhattan bot supervision & live events
├── deming-cli       # Unified CLI tool and stdio MCP server for terminal & AI agent automation
└── deming-gui       # Native desktop application (egui/eframe) with live dashboard & test builder
```

---

## Quickstart

### Prerequisites

- **Rust** 1.78+ (stable toolchain recommended)
- **Windows 10 / 11** (for native Windows Job Object isolation and HWND screen capture)
- **Git**

### Building from Source

Build the entire workspace in release mode:

```bash
cargo build --workspace --release
```

Compiled binaries will be available in `target/release/`:
- `deming.exe` (or `deming-cli.exe` / `deming-gui.exe`)

---

## Usage

### Unified Binary Entrypoint

The main binary `deming` serves as an intelligent entrypoint:
- Running `deming` without arguments launches the **GUI** desktop interface.
- Running `deming <subcommand>` (e.g. `deming run`, `deming mcp`, `deming search`) executes the **CLI / MCP** commands.

---

### 1. Launching the GUI

Start the graphical desktop application:

```bash
deming
# or directly:
cargo run -p deming-gui --release
```

The GUI connects to the local Deming IPC bus to monitor runs submitted via the CLI or MCP in real time, configure accounts, and build test suites interactively.

---

### 2. Mod & Dependency Management

Deming provides declarative mod management powered by `deming.toml` and deterministic `deming.lock` files.

#### Search for Mods
Search Modrinth for mods matching your target loader and Minecraft version:
```bash
deming search "sodium" --mc-version 1.20.4 --loader fabric
```

#### Add Mods to `deming.toml`
Add a mod by slug or project ID:
```bash
deming add sodium
```

#### Sync & Lockfile Verification
Synchronize local mod files according to `deming.toml` and update `deming.lock`:
```bash
# Preview changes without modifying files or downloading
deming sync --dry-run

# Synchronize mods
deming sync
```

---

### 3. Using the CLI for Test Runs

#### Manage Configuration
```bash
# View current global configuration
deming config get

# Set resource limits
deming config set --max-ram-mb 16384 --max-concurrent-instances 4
```

#### Manage Accounts
```bash
# List all configured accounts
deming account list

# Add an offline development account
deming account add-offline --username DevPlayer1

# Start Microsoft Device-Code login
deming account login-msa
```

#### Submit a Test Run
Submit a test specification file (`job.json`):

```bash
deming run submit job.json

# Run in cloaked mode (no visible windows, captures still functional)
deming run submit job.json --cloak
```

Example `job.json`:
```json
{
  "name": "fabric-1.21.4-smoke-test",
  "timeout_secs": 180,
  "cloak_windows": true,
  "fail_fast": false,
  "instances": [
    {
      "id": "client-1",
      "mc_version": "1.21.4",
      "loader": "fabric",
      "loader_version": null,
      "ram_mb": 4096,
      "cpu_cores": 4,
      "account": { "offline": { "username": "DevTester" } },
      "mods": [
        { "local_path": "./build/libs/my-mod-1.0.0.jar" }
      ],
      "test_rule": {
        "log_pattern": {
          "success_regex": "Sound engine started",
          "failure_regex": "FATAL|MixinApplyError"
        }
      }
    }
  ]
}
```

#### Self-Update from GitHub
```bash
# Check latest GitHub release & main branch commit
deming update check

# Download & atomically swap latest prebuilt GitHub release
deming update install

# Fetch latest source from GitHub, build --release, and swap binaries
deming update build --git-ref main
```

#### Query Run Status & Inspect Logs
```bash
# List previous test runs
deming run list

# Check status of a specific run
deming run status <RUN_ID>

# Tail logs of an instance
deming run logs <RUN_ID> client-1 --tail 100
```

---

### 4. Model Context Protocol (MCP) Server

Deming includes a built-in MCP server for integration with Claude Desktop, Cursor, Gemini, or any MCP-compatible AI agent harness:

```bash
deming mcp
```

#### Config Example (`claude_desktop_config.json`):
```json
{
  "mcpServers": {
    "deming": {
      "command": "F:\\workflow\\Deming\\target\\release\\deming.exe",
      "args": ["mcp"]
    }
  }
}
```

**Exposed MCP Tools:**
- `get_config`: Retrieve current Deming settings and resource limits.
- `set_config`: Update workspace directory, memory ceilings, or concurrency parameters.
- `list_accounts`: List stored offline and Microsoft accounts.
- `add_offline_account`: Register a new offline player username.
- `submit_test_run`: Schedule and execute a parallel test job matrix.
- `get_run_status`: Poll execution progress, instance states, and test pass/fail metrics.
- `get_run_report`: Fetch structured Manhattan Rust bot, Fleet benchmark, and Suite reports (`json` or `markdown`).
- `list_runs`: Review historical test runs and archive metadata.
- `tail_instance_logs`: Fetch stdout/stderr logs from running or completed instances.
- `capture_screenshot`: Take an immediate native window capture of an active client instance.
- `abort_run`: Instantly terminate a test run and clean up all child processes.
- `analyze_crash_log`: Parse and diagnose crash reports, stack traces, and mod conflict root causes.
- `batch_update_mods`: Check and apply updates across mod dependencies against target MC/loader versions.

---

### 5. Manhattan Rust Bots (`manhattan-engine`)

Deming natively supervises, runs, and reports local loopback-only **Manhattan Rust bots** (`manhattan-engine`) across CLI, MCP, and GUI.

#### Configure `manhattan-engine`
Resolution order: per-engine `binary_path` / `--engine-bin` → `MANHATTAN_ENGINE` env var → `manhattan_engine_path` in `config.json` (configurable via GUI Settings, MCP `set_config`, or CLI):

```bash
deming config set --manhattan-engine "C:\path\to\manhattan-engine.exe"
deming bots check
```

#### Direct CLI Execution & Suite Runner
```bash
# Run 4 autonomous worker bots across 2 engine processes on a 26.3 Fleet server
deming bots run --mode worker --workers Rust01,Rust02,Rust03,Rust04 --groups 2 \
  --fleet-jar path/to/manhattan-fleet-server-1.0.0.jar \
  --bench-jar path/to/manhattan-fleet-benchbridge-1.0.0.jar \
  --scenario rust_clear_4 --report-md report.md

# Run Manhattan suite batches and emit results.jsonl, summary.json, and report.md
deming bots suite --cases path/to/cases --families clear_box,clear_wet --out tmp/rust-suite-out

# Submit a TestJobSpec containing an `engines` array
deming run submit tests/deming/bench-rust-clear-4.json --report-md clear-report.md

# Render or export the Manhattan report for any archived run
deming run report <RUN_ID> --format markdown --out report.md
```

#### `TestJobSpec` `engines` Schema
Supported modes are `join-probe`, `fleet-probe`, `lease-probe`, and `worker`. Each engine reserves `ram_mb` (default `256` MiB), connects to an auto-provisioned offline `127.0.0.1` MC `26.3` server on a dynamic port, stream-parses JSON events inline in `O(workers)` memory via `EngineOutputAccumulator`, persists logs through `BufferedRunLogWriter`, and writes structured `manhattan-report.json` + `manhattan-report.md` (also exposed via MCP `get_run_report` and resource `deming://runs/<id>/report`).

---

### 6. High-Scale & LLM-Cheap Foundations

Deming is being evolved to coordinate **thousands of simultaneous Rust clients** across **macOS, Linux, and Windows** with minimal SSD and LLM token overhead. See [docs/scale-architecture.md](docs/scale-architecture.md) for the full design and roadmap.

**Already landed in this branch:**
- **Buffered persistent log I/O (`deming_archive::BufferedRunLogWriter`):** Keeps `events.jsonl`, `server/latest.log`, and per-instance log handles open with 64 KiB buffers (flushed on state events, every 250 ms, and on shutdown) instead of reopening files on every line.
- **Streaming engine output parsing (`deming_core::EngineOutputAccumulator`):** Processes `manhattan-engine` JSON events incrementally without retaining raw stdout in memory until exit.
- **Tier 0–1 log clustering & compact digests (`deming_core::triage`):** Normalizes volatile tokens (`<TS>`, `<UUID>`, `<HEX>`, `<MS>`, `<NUM>`, `<WORKER>`), collapses duplicate lines by FNV-1a `sig_id`, caps retained samples, and renders compact markdown digests for low-token agent inspection.

---

## License

This project is licensed under the [MIT License](LICENSE).
