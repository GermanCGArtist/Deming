//! Structured crash log and stack trace classifier for Minecraft modded diagnostics.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};

/// High-level root-cause classification for modded Minecraft crashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrashCategory {
    MixinConflict,
    ModDependency,
    OutOfMemory,
    JavaVersionMismatch,
    OpenGlRender,
    TickingWorld,
    NetworkProtocol,
    Timeout,
    Unknown,
}

/// Structured summary extracted from Minecraft logs and crash reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashAnalysis {
    /// Classified root-cause category.
    pub category: CrashCategory,
    /// Primary exception or failure headline, if detected.
    pub summary: Option<String>,
    /// Filtered relevant error lines and top stack frames (noise stripped).
    pub key_lines: Vec<String>,
    /// Implicated mod IDs or `.jar` filenames mentioned in the crash.
    pub implicated_mods: Vec<String>,
    /// Mixin config JSON file if a mixin error was detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixin_config: Option<String>,
    /// Target class implicated in a mixin or class-loading failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_class: Option<String>,
    /// Missing or incompatible mod dependencies extracted from loader errors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_dependencies: Vec<String>,
    /// Actionable remediation suggestions for humans and AI agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommendations: Vec<String>,
    /// Crash report files inspected.
    pub crash_reports: Vec<String>,
}

/// Inspects `latest.log` (or `logs/latest.log`), `stderr.log`, and `crash-reports/*.txt` inside `dir`.
pub fn analyze_instance_crash(dir: &Path) -> Result<CrashAnalysis> {
    let mut combined = String::new();
    let mut crash_reports = Vec::new();

    for candidate in [
        dir.join("latest.log"),
        dir.join("logs").join("latest.log"),
        dir.join("stdout.log"),
        dir.join("stderr.log"),
    ] {
        if candidate.is_file() {
            if let Ok(text) = fs::read_to_string(&candidate) {
                combined.push_str(&text);
                combined.push('\n');
            }
        }
    }

    let crash_dir = dir.join("crash-reports");
    if crash_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&crash_dir) {
            let mut paths: Vec<_> = entries
                .filter_map(|e| e.ok().map(|entry| entry.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("txt"))
                .collect();
            paths.sort();
            for p in paths {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    crash_reports.push(name.to_string());
                }
                if let Ok(text) = fs::read_to_string(&p) {
                    combined.push_str(&text);
                    combined.push('\n');
                }
            }
        }
    }

    let mut analysis = analyze_crash_text(&combined);
    analysis.crash_reports = crash_reports;
    Ok(analysis)
}

/// Parses raw Minecraft log / crash report text, classifying the root cause and stripping noise.
pub fn analyze_crash_text(raw: &str) -> CrashAnalysis {
    let mut summary: Option<String> = None;
    let mut key_lines: Vec<String> = Vec::new();
    let mut implicated: BTreeSet<String> = BTreeSet::new();
    let mut missing_deps: BTreeSet<String> = BTreeSet::new();
    let mut mixin_config: Option<String> = None;
    let mut target_class: Option<String> = None;
    let mut consecutive_frames = 0usize;

    let mixin_json_re = Regex::new(r"([a-zA-Z0-9_.-]+\.mixins?\.json)").ok();
    let target_class_re =
        Regex::new(r"(?:target(?:ing)?\s+class\s+|for\s+class\s+|in\s+)([a-zA-Z0-9_$/\.]+)").ok();
    let requires_dep_re = Regex::new(
        r"(?i)(?:requires|needs|depends on)\s+(?:version\s+[^\s]+\s+of\s+)?'?([a-zA-Z0-9_-]+)'?",
    )
    .ok();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        extract_implicated_mods(trimmed, &mut implicated);

        if mixin_config.is_none() {
            if let Some(re) = &mixin_json_re {
                if let Some(cap) = re.captures(trimmed) {
                    mixin_config = Some(cap[1].to_string());
                }
            }
        }
        if target_class.is_none() && (trimmed.contains("Mixin") || trimmed.contains("mixin")) {
            if let Some(re) = &target_class_re {
                if let Some(cap) = re.captures(trimmed) {
                    let cls = cap[1].trim_matches(|c: char| c == '\'' || c == '"' || c == '.');
                    if cls.contains('.') || cls.contains('/') {
                        target_class = Some(cls.to_string());
                    }
                }
            }
        }
        if let Some(re) = &requires_dep_re {
            if trimmed.contains("ModResolution")
                || trimmed.contains("Incompatible mod set")
                || trimmed.contains("Missing or unsupported")
                || trimmed.contains("requires")
            {
                if let Some(cap) = re.captures(trimmed) {
                    let dep = cap[1].to_string();
                    if !matches!(dep.as_str(), "java" | "minecraft" | "the" | "a" | "any") {
                        missing_deps.insert(dep);
                    }
                }
            }
        }

        let is_stack_frame = trimmed.starts_with("at ") || trimmed.starts_with("... ");
        let is_noisy_frame = is_stack_frame
            && (trimmed.contains("java.base/")
                || trimmed.contains("jdk.internal.")
                || trimmed.contains("sun.reflect.")
                || trimmed.contains("org.lwjgl.")
                || trimmed.starts_with("... "));

        if is_stack_frame {
            consecutive_frames += 1;
            if is_noisy_frame || consecutive_frames > 5 {
                continue;
            }
            if key_lines.len() < 80 {
                key_lines.push(trimmed.to_string());
            }
            continue;
        }

        consecutive_frames = 0;

        let is_error_headline = trimmed.contains("Exception")
            || trimmed.contains("Error:")
            || trimmed.contains("OutOfMemoryError")
            || trimmed.starts_with("Caused by:")
            || trimmed.contains("FATAL")
            || trimmed.contains("ERROR]")
            || trimmed.contains("Mixin apply")
            || trimmed.contains("MixinApplyError")
            || trimmed.contains("InvalidInjectionException")
            || trimmed.contains("ModResolutionException")
            || trimmed.contains("Incompatible mod set")
            || trimmed.contains("UnsupportedClassVersionError")
            || trimmed.contains("Description:");

        if is_error_headline {
            if summary.is_none()
                && (trimmed.contains("Exception")
                    || trimmed.contains("Error")
                    || trimmed.starts_with("Caused by:")
                    || trimmed.contains("Incompatible mod set")
                    || trimmed.contains("Description:"))
            {
                summary = Some(trimmed.to_string());
            }
            if key_lines.len() < 80 {
                key_lines.push(trimmed.to_string());
            }
        }
    }

    if summary.is_none() {
        summary = key_lines.first().cloned();
    }

    let category = classify_crash(raw, mixin_config.is_some(), !missing_deps.is_empty());
    let recommendations = build_recommendations(
        category,
        &implicated,
        &missing_deps,
        mixin_config.as_deref(),
    );

    CrashAnalysis {
        category,
        summary,
        key_lines,
        implicated_mods: implicated.into_iter().collect(),
        mixin_config,
        target_class,
        missing_dependencies: missing_deps.into_iter().collect(),
        recommendations,
        crash_reports: Vec::new(),
    }
}

fn classify_crash(raw: &str, has_mixin_cfg: bool, has_missing_deps: bool) -> CrashCategory {
    if raw.contains("OutOfMemoryError") || raw.contains("Java heap space") || raw.contains("GC overhead limit") {
        return CrashCategory::OutOfMemory;
    }
    if raw.contains("UnsupportedClassVersionError") || raw.contains("compiled by a more recent version of the Java Runtime") {
        return CrashCategory::JavaVersionMismatch;
    }
    if raw.contains("ModResolutionException")
        || raw.contains("Incompatible mod set")
        || raw.contains("Missing or unsupported mandatory dependencies")
        || has_missing_deps
    {
        return CrashCategory::ModDependency;
    }
    if has_mixin_cfg
        || raw.contains("MixinApplyError")
        || raw.contains("InvalidInjectionException")
        || raw.contains("MixinTransformerError")
        || raw.contains("Mixin apply")
    {
        return CrashCategory::MixinConflict;
    }
    if raw.contains("GLFW") || raw.contains("GL_INVALID") || raw.contains("OpenGL") || raw.contains("WGL:") {
        return CrashCategory::OpenGlRender;
    }
    if raw.contains("Ticking entity") || raw.contains("Ticking block entity") || raw.contains("Ticking world") {
        return CrashCategory::TickingWorld;
    }
    if raw.contains("DecoderException") || raw.contains("EncoderException") || raw.contains("Internal Exception: io.netty") {
        return CrashCategory::NetworkProtocol;
    }
    if raw.contains("timed out") || raw.contains("Watchdog") {
        return CrashCategory::Timeout;
    }
    CrashCategory::Unknown
}

fn build_recommendations(
    category: CrashCategory,
    implicated: &BTreeSet<String>,
    missing_deps: &BTreeSet<String>,
    mixin_cfg: Option<&str>,
) -> Vec<String> {
    let mut recs = Vec::new();
    match category {
        CrashCategory::MixinConflict => {
            if let Some(cfg) = mixin_cfg {
                recs.push(format!("Inspect mixin config '{cfg}' for incompatible MC version or conflicting mod target."));
            }
            recs.push("Run `bisect_mod_conflict` to isolate which pair of mods conflicts on the target class.".to_string());
        }
        CrashCategory::ModDependency => {
            if !missing_deps.is_empty() {
                let list = missing_deps.iter().cloned().collect::<Vec<_>>().join(", ");
                recs.push(format!("Install or update missing/incompatible dependencies: {list}."));
            }
            recs.push("Use `search_mods` + `batch_update_mods` to align mod versions with the target MC version and loader.".to_string());
        }
        CrashCategory::OutOfMemory => {
            recs.push("Increase `ram_mb` on the InstanceSpec/ServerSpec or reduce `max_concurrent_instances`.".to_string());
        }
        CrashCategory::JavaVersionMismatch => {
            recs.push("Ensure the Java runtime matches the Minecraft version (Java 21 for MC 1.20.5+, Java 17 for 1.18–1.20.4).".to_string());
        }
        CrashCategory::OpenGlRender => {
            recs.push("Check GPU driver / headless display support or test with rendering optimization mods disabled.".to_string());
        }
        CrashCategory::TickingWorld => {
            recs.push("Check world/entity state or implicated mod tick handlers in the stack trace.".to_string());
        }
        CrashCategory::NetworkProtocol => {
            recs.push("Verify client and server have identical mod versions and compatible loader versions.".to_string());
        }
        CrashCategory::Timeout => {
            recs.push("Increase `timeout_secs` or inspect `tail_instance_logs` to see where startup stalled.".to_string());
        }
        CrashCategory::Unknown => {}
    }
    if !implicated.is_empty() && matches!(category, CrashCategory::MixinConflict | CrashCategory::Unknown) {
        let mods = implicated.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        recs.push(format!("Implicated artifacts/mods to check first: {mods}."));
    }
    recs
}

fn extract_implicated_mods(line: &str, out: &mut BTreeSet<String>) {
    for token in line.split(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '\'' | '"' | ',' | ';' | ':')
    }) {
        if token.ends_with(".jar") && token.len() > 4 {
            let fname = token.rsplit(['/', '\\']).next().unwrap_or(token);
            out.insert(fname.to_string());
        }
    }

    let lower = line.to_ascii_lowercase();
    for marker in ["mod id: '", "mod '", "from mod "] {
        if let Some(pos) = lower.find(marker) {
            let rest = &line[pos + marker.len()..];
            let mod_id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !mod_id.is_empty() && mod_id != "minecraft" && mod_id != "java" {
                out.insert(mod_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_mixin_conflict_and_extracts_metadata() {
        let log = r#"
[23:14:18] [main/FATAL]: Mixin apply for mod sodium-extra failed sodium-extra.mixins.json:MixinLevelRenderer in net.minecraft.client.renderer.LevelRenderer
org.spongepowered.asm.mixin.injection.throwables.InvalidInjectionException: Critical injection failure
    at me.flashyreese.mods.sodiumextra.mixin.MixinLevelRenderer (sodium-extra-0.6.1.jar)
"#;
        let analysis = analyze_crash_text(log);
        assert_eq!(analysis.category, CrashCategory::MixinConflict);
        assert_eq!(
            analysis.mixin_config.as_deref(),
            Some("sodium-extra.mixins.json")
        );
        assert!(analysis.implicated_mods.contains(&"sodium-extra-0.6.1.jar".to_string()));
        assert!(!analysis.recommendations.is_empty());
    }

    #[test]
    fn classifies_oom_and_java_mismatch() {
        let oom = analyze_crash_text("java.lang.OutOfMemoryError: Java heap space");
        assert_eq!(oom.category, CrashCategory::OutOfMemory);

        let jv = analyze_crash_text("java.lang.UnsupportedClassVersionError: compiled by a more recent version of the Java Runtime");
        assert_eq!(jv.category, CrashCategory::JavaVersionMismatch);
    }
}
