# High-Scale Distributed Architecture (1,000–10,000+ Rust Clients)

This document captures Deming's target architecture for running **thousands of simultaneous `manhattan-engine` Rust clients** across one or multiple machines (**macOS, Linux, Windows**) while keeping **SSD usage** and **LLM token costs** minimal.

---

## Implementation Status

| Component | Status | Notes |
|---|---|---|
| `BufferedRunLogWriter` (persistent 64 KiB `BufWriter<File>` handles, 250 ms flush) | **Implemented** | `deming-archive` + `deming-engine` `event_task` |
| `EngineOutputAccumulator` (streaming O(workers) JSON-line parser) | **Implemented** | `deming-core` + `deming-engine/src/orchestrator/engines.rs` |
| Tier 0–1 Log Normalizer & Compact Digest (`LogClusterer`, `CompactLogDigest`) | **Implemented** | `deming-core::triage` (FNV-1a `sig_id`, bounded samples) |
| `get_run_digest` & `get_cluster_samples` MCP tools | Planned (Phase 2) | Exposes compact ~200–500 token digests to AI agents |
| `deming-proto` + cross-platform `deming-node` (macOS/Linux/Windows) | Planned (Phase 3) | Pooled `manhattan-engine` workers, barrier sync, `deming-node doctor` |
| Multi-server sharding + Copy-on-Write (CoW) world templates | Planned (Phase 3) | APFS `clonefile` / btrfs reflink / `overlayfs` / ReFS + hardlinks |
| Opt-in Tier 3 cached HTTP triage (e.g. Claude Haiku) | Planned (Phase 4) | Advisory only, only for novel unseen clusters in unattended CI |

---

## Target Distributed Topology

```mermaid
flowchart TD
    User["CLI / GUI / MCP Agent"] -->|"Compact Digest & Control"| Coord["deming-coordinator\n(Planner, Barrier Sync, Aggregator, CAS)"]
    Coord -->|"mTLS / Token Framed RPC"| N1["deming-node (macOS/Linux/Win)\nShard 0"]
    Coord -->|"mTLS / Token Framed RPC"| N2["deming-node (macOS/Linux/Win)\nShard 1"]
    Coord -->|"mTLS / Token Framed RPC"| N3["deming-node (macOS/Linux/Win)\nShard N"]

    N1 -->|"Process Pool (K bots/proc)"| E1["manhattan-engine x M"]
    N2 -->|"Process Pool (K bots/proc)"| E2["manhattan-engine x M"]
    N3 -->|"Process Pool (K bots/proc)"| E3["manhattan-engine x M"]

    E1 -->|"Minecraft Protocol"| S1["MC Server 1\n(CoW World Overlay)"]
    E2 -->|"Minecraft Protocol"| S2["MC Server 2\n(CoW World Overlay)"]
    E3 -->|"Minecraft Protocol"| S3["MC Server N\n(CoW World Overlay)"]

    BaseWorld["Read-Only World Template\n(Shared across all servers)"] -.->|"APFS clonefile / reflink /\noverlayfs (0 extra bytes)"| S1
    BaseWorld -.-> S2
    BaseWorld -.-> S3

    N1 -.->|"1s Rollup Snapshots +\nSampled Error Clusters"| Coord
    N2 -.->|"1s Rollup Snapshots +\nSampled Error Clusters"| Coord
    N3 -.->|"1s Rollup Snapshots +\nSampled Error Clusters"| Coord

    Coord --> Store["Run Store\n(Compact Metrics + zstd Segments)"]
    Store --> Triage["Tier 0–2 Deterministic Digest\n(+ Optional Tier 3 LLM Triage)"]
```

---

## Core Design Principles

### 1. Pooled Workers & Density Probing
Avoid spawning one OS process per bot. Run `M` `manhattan-engine` processes per node, each hosting `K` workers, with a configurable `workers_per_process` knob validated via a density benchmark (`K = 1, 8, 32, 100, 250`) measuring RSS/bot, CPU/bot, and join latency.

### 2. Multi-Server Sharding & Copy-on-Write World Storage
Because a single Minecraft server has a practical player cap, thousands of bots are sharded across a **pool of servers**. To prevent duplicating multi-GB worlds across dozens of servers:
- Store **one read-only base world template** per version (content-addressed by SHA-256).
- Clone thin **Copy-on-Write overlays** per server:
  - **macOS (APFS):** `clonefile(2)` / `cp -c` (O(1), 0 extra bytes for unchanged files).
  - **Linux (btrfs / XFS / overlayfs):** `cp --reflink=auto` or `overlayfs`.
  - **Windows (ReFS / NTFS fallback):** ReFS block cloning where supported, otherwise share immutable jars/libs/mods/assets via hardlinks/symlinks.
- Auto-delete server world deltas after passing runs (keep only on failure or when explicitly requested).
- Provide an optional RAM-disk / `tmpfs` scratch mode for small ephemeral test worlds.

### 3. Cross-Platform Node Agent (`deming-node`)
A lightweight headless binary with no GUI, Java, or Windows-only dependencies:
- **macOS & Linux:** POSIX process groups (`setpgid` / `killpg`), cgroups v2 on Linux.
- **Windows:** Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
- **Pre-flight checks (`deming-node doctor`):** Verifies `ulimit -n` (especially macOS's low default of 256), ephemeral port range, `somaxconn`, and free disk space before accepting shards.

### 4. High-Throughput Telemetry Pipeline
- Persistent buffered log writers (already implemented via `BufferedRunLogWriter`) — zero per-line `open()` syscalls.
- Streaming inline JSON-line event parsing (already implemented via `EngineOutputAccumulator`) — `O(workers)` memory.
- Future phases stream `1s` aggregated counters and mergeable `HdrHistogram` latency snapshots to the coordinator/GUI instead of raw log lines.

### 5. LLM-Cheap 4-Tier Triage Pyramid
```
Tier 0: Deterministic Assertions & Rollups      (0 tokens)   ~100% of passing runs
Tier 1: Log Normalization & Error Clustering    (0 tokens)   ~95% of failing runs
Tier 2: Compact MCP Digest + Drill-Down Tools   (~200-500t)  Agent reads summary only
Tier 3: Optional Cached LLM Triage              (opt-in)     Only novel unseen clusters
```

Calling heavy agentic CLIs (`agy`, `codex`, `claude`) inside every test run is **not** recommended due to system-prompt overhead, slow startup, auth/flake risk, and double-paying when an agent already drives Deming over MCP. If unattended CI needs automated explanations, use an **opt-in**, signature-cached, budget-capped direct HTTP call (e.g., Claude Haiku) strictly as an advisory annotation outside the pass/fail gate.
