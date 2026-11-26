//! Dual-mode GitHub self-updater for Deming:
//! 1. Fast prebuilt GitHub Release download & atomic Windows binary swap.
//! 2. Fetch latest source from GitHub (`git fetch` / `git clone`) + `cargo build --workspace --release` + atomic swap & relaunch.

use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use deming_core::{DemingError, Result};
use reqwest::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use zip::ZipArchive;

use crate::{report_progress, ProgressCallback};

pub const GITHUB_OWNER: &str = "GermanCGArtist";
pub const GITHUB_REPO: &str = "Deming";
pub const GITHUB_REPO_URL: &str = "https://github.com/GermanCGArtist/Deming.git";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Summary of available GitHub release and branch commit updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_release_version: Option<String>,
    pub tag_name: Option<String>,
    pub release_name: Option<String>,
    pub release_notes: Option<String>,
    pub html_url: String,
    pub published_at: Option<String>,
    pub release_update_available: bool,
    pub asset_name: Option<String>,
    pub asset_api_url: Option<String>,
    pub asset_download_url: Option<String>,
    pub asset_size: Option<u64>,
    pub branch: String,
    pub latest_commit_sha: Option<String>,
    pub latest_commit_message: Option<String>,
}

/// Outcome of installing a release or building an update from GitHub source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledUpdateResult {
    pub mode: String,
    pub new_version: String,
    pub updated_binaries: Vec<PathBuf>,
    pub source_dir: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    html_url: String,
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    url: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Debug, Deserialize)]
struct GhCommit {
    sha: String,
    commit: GhCommitInner,
}

#[derive(Debug, Deserialize)]
struct GhCommitInner {
    message: String,
}

/// Parses a version string like `"v0.2.0"` or `"0.2.0-beta.1"` into `(major, minor, patch, pre)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let (core, is_pre) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, is_pre))
}

/// Returns `true` when `latest` is strictly newer than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some((c_maj, c_min, c_pat, c_pre)) = parse_semver(current) else {
        return false;
    };
    let Some((l_maj, l_min, l_pat, l_pre)) = parse_semver(latest) else {
        return false;
    };
    if (l_maj, l_min, l_pat) != (c_maj, c_min, c_pat) {
        return (l_maj, l_min, l_pat) > (c_maj, c_min, c_pat);
    }
    c_pre && !l_pre
}

fn build_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| DemingError::Other(format!("failed to initialize HTTP client: {e}")))
}

fn preferred_asset_names() -> Vec<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => vec!["deming-windows-x86_64.zip", "deming.exe"],
        ("windows", "aarch64") => vec!["deming-windows-arm64.zip", "deming-windows-x86_64.zip"],
        ("macos", "aarch64") => vec!["deming-macos-arm64.tar.gz"],
        ("macos", "x86_64") => vec!["deming-macos-x86_64.tar.gz"],
        ("linux", "x86_64") => vec!["deming-linux-x86_64.tar.gz"],
        _ => vec![],
    }
}

/// Checks GitHub for both the latest Release and the latest commit on `branch` (default `"main"`).
pub async fn check_for_updates(
    github_token: Option<&str>,
    branch: Option<&str>,
) -> Result<UpdateCheckResult> {
    let client = build_client()?;
    let branch_name = branch.unwrap_or("main").to_string();
    let token = github_token.map(str::trim).filter(|t| !t.is_empty());

    let apply_headers = |req: reqwest::RequestBuilder| {
        let req = req
            .header(USER_AGENT, format!("Deming/{CURRENT_VERSION}"))
            .header(ACCEPT, "application/vnd.github+json");
        if let Some(tok) = token {
            req.header(AUTHORIZATION, format!("Bearer {tok}"))
        } else {
            req
        }
    };

    // 1. Check latest release (non-fatal if no releases published yet)
    let rel_url = format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest");
    let rel_resp = apply_headers(client.get(&rel_url)).send().await;
    let release: Option<GhRelease> = match rel_resp {
        Ok(r) if r.status().is_success() => r.json().await.ok(),
        _ => None,
    };

    // 2. Check latest commit on target branch
    let commit_url = format!(
        "https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/commits/{branch_name}"
    );
    let commit_resp = apply_headers(client.get(&commit_url)).send().await;
    let commit: Option<GhCommit> = match commit_resp {
        Ok(r) if r.status().is_success() => r.json().await.ok(),
        _ => None,
    };

    let (
        latest_release_version,
        tag_name,
        release_name,
        release_notes,
        html_url,
        published_at,
        release_update_available,
        asset_name,
        asset_api_url,
        asset_download_url,
        asset_size,
    ) = if let Some(rel) = release {
        let ver = rel.tag_name.trim_start_matches(['v', 'V']).to_string();
        let newer = is_newer_version(CURRENT_VERSION, &rel.tag_name);
        let chosen = preferred_asset_names()
            .into_iter()
            .find_map(|cand| rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case(cand)));
        (
            Some(ver),
            Some(rel.tag_name),
            rel.name,
            rel.body,
            rel.html_url,
            rel.published_at,
            newer,
            chosen.map(|a| a.name.clone()),
            chosen.map(|a| a.url.clone()),
            chosen.map(|a| a.browser_download_url.clone()),
            chosen.map(|a| a.size),
        )
    } else {
        (
            None,
            None,
            None,
            None,
            format!("https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}"),
            None,
            false,
            None,
            None,
            None,
            None,
        )
    };

    let (latest_commit_sha, latest_commit_message) = match commit {
        Some(c) => (
            Some(c.sha.chars().take(12).collect()),
            c.commit.message.lines().next().map(String::from),
        ),
        None => (None, None),
    };

    Ok(UpdateCheckResult {
        current_version: CURRENT_VERSION.to_string(),
        latest_release_version,
        tag_name,
        release_name,
        release_notes,
        html_url,
        published_at,
        release_update_available,
        asset_name,
        asset_api_url,
        asset_download_url,
        asset_size,
        branch: branch_name,
        latest_commit_sha,
        latest_commit_message,
    })
}

/// Downloads a prebuilt GitHub Release asset and atomically swaps it over the current executable.
pub async fn download_and_install_release(
    check: &UpdateCheckResult,
    github_token: Option<&str>,
    progress: Option<&ProgressCallback>,
) -> Result<InstalledUpdateResult> {
    let asset_url = check
        .asset_api_url
        .as_deref()
        .or(check.asset_download_url.as_deref())
        .ok_or_else(|| {
            DemingError::Other(
                "no compatible prebuilt release asset found; try `deming update build` to fetch & build from source".to_string(),
            )
        })?;
    let asset_name = check.asset_name.as_deref().unwrap_or("deming.exe");

    report_progress(progress, 0, 100, &format!("Downloading {asset_name}..."));

    let client = build_client()?;
    let mut req = client
        .get(asset_url)
        .header(USER_AGENT, format!("Deming/{CURRENT_VERSION}"))
        .header(ACCEPT, "application/octet-stream");
    if let Some(tok) = github_token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.header(AUTHORIZATION, format!("Bearer {tok}"));
    }

    let resp = req
        .send()
        .await
        .map_err(|e| DemingError::Other(format!("download failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(DemingError::Other(format!(
            "asset download returned HTTP {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| DemingError::Other(format!("failed reading asset bytes: {e}")))?;

    report_progress(progress, 60, 100, "Extracting and swapping binaries...");

    let current_exe = std::env::current_exe()?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| DemingError::Other("cannot determine executable directory".to_string()))?;

    let mut updated = Vec::new();
    if asset_name.ends_with(".zip") {
        let mut archive = ZipArchive::new(Cursor::new(&bytes))
            .map_err(|e| DemingError::Other(format!("invalid release zip: {e}")))?;
        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| DemingError::Other(format!("zip entry error: {e}")))?;
            let fname = Path::new(file.name())
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if fname.eq_ignore_ascii_case("deming.exe")
                || fname.eq_ignore_ascii_case("deming-gui.exe")
                || fname.eq_ignore_ascii_case("deming")
            {
                let mut buf = Vec::new();
                file.read_to_end(&mut buf)?;
                let target = exe_dir.join(&fname);
                atomic_swap_binary(&target, &buf)?;
                updated.push(target);
            }
        }
    } else {
        atomic_swap_binary(&current_exe, &bytes)?;
        updated.push(current_exe);
    }

    report_progress(progress, 100, 100, "Release update installed.");

    Ok(InstalledUpdateResult {
        mode: "release".to_string(),
        new_version: check
            .latest_release_version
            .clone()
            .unwrap_or_else(|| CURRENT_VERSION.to_string()),
        updated_binaries: updated,
        source_dir: None,
    })
}

/// Fetches the latest source from GitHub (`GermanCGArtist/Deming`), builds `--workspace --release`
/// with Cargo, and atomically swaps the compiled binaries over the currently running executable.
pub async fn fetch_and_build_from_github(
    repo_dir: &Path,
    git_ref: Option<&str>,
    github_token: Option<&str>,
    progress: Option<&ProgressCallback>,
) -> Result<InstalledUpdateResult> {
    let target_ref = git_ref.unwrap_or("main");
    let clone_url = match github_token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => format!("https://x-access-token:{tok}@github.com/{GITHUB_OWNER}/{GITHUB_REPO}.git"),
        None => GITHUB_REPO_URL.to_string(),
    };

    if repo_dir.join(".git").exists() {
        report_progress(
            progress,
            10,
            100,
            &format!("Fetching updates in {}...", repo_dir.display()),
        );
        run_step(repo_dir, "git", &["fetch", "--all", "--tags"], progress).await?;
        let checkout_target = if target_ref.starts_with("origin/") || target_ref.starts_with('v') {
            target_ref.to_string()
        } else {
            format!("origin/{target_ref}")
        };
        run_step(repo_dir, "git", &["checkout", "--detach", &checkout_target], progress).await?;
    } else {
        if let Some(parent) = repo_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        report_progress(
            progress,
            10,
            100,
            &format!("Cloning {GITHUB_OWNER}/{GITHUB_REPO} into {}...", repo_dir.display()),
        );
        run_step(
            repo_dir.parent().unwrap_or_else(|| Path::new(".")),
            "git",
            &[
                "clone",
                "--depth",
                "1",
                "--branch",
                target_ref,
                &clone_url,
                &repo_dir.to_string_lossy(),
            ],
            progress,
        )
        .await?;
    }

    report_progress(
        progress,
        35,
        100,
        "Running `cargo build --workspace --release`...",
    );
    run_step(
        repo_dir,
        "cargo",
        &["build", "--workspace", "--release"],
        progress,
    )
    .await?;

    report_progress(progress, 85, 100, "Swapping compiled release binaries...");

    let current_exe = std::env::current_exe()?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| DemingError::Other("cannot determine executable directory".to_string()))?;
    let release_dir = repo_dir.join("target").join("release");

    let mut updated = Vec::new();
    let bin_names: &[&str] = if cfg!(windows) {
        &["deming.exe", "deming-gui.exe"]
    } else {
        &["deming", "deming-gui"]
    };

    for bin in bin_names {
        let built = release_dir.join(bin);
        if built.is_file() {
            let bytes = fs::read(&built)?;
            let dest = exe_dir.join(bin);
            if dest != built {
                atomic_swap_binary(&dest, &bytes)?;
            }
            updated.push(dest);
        }
    }

    if updated.is_empty() {
        return Err(DemingError::Other(format!(
            "cargo build succeeded but no Deming binaries were found in {}",
            release_dir.display()
        )));
    }

    let head_sha = get_git_head_short(repo_dir).await.unwrap_or_else(|| target_ref.to_string());
    report_progress(
        progress,
        100,
        100,
        &format!("Built and installed Deming ({head_sha})."),
    );

    Ok(InstalledUpdateResult {
        mode: "source_build".to_string(),
        new_version: format!("{CURRENT_VERSION}+{head_sha}"),
        updated_binaries: updated,
        source_dir: Some(repo_dir.to_path_buf()),
    })
}

async fn get_git_head_short(repo_dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(repo_dir)
        .output()
        .await
        .ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

async fn run_step(
    cwd: &Path,
    program: &str,
    args: &[&str],
    progress: Option<&ProgressCallback>,
) -> Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| DemingError::Process(format!("failed to spawn `{program}`: {e}")))?;

    let stderr = child.stderr.take();
    let prog_clone = progress.cloned();
    let stderr_task = tokio::spawn(async move {
        let mut last_lines = Vec::new();
        if let Some(stream) = stderr {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(cb) = &prog_clone {
                    cb(50, 100, &line);
                }
                if last_lines.len() >= 20 {
                    last_lines.remove(0);
                }
                last_lines.push(line);
            }
        }
        last_lines
    });

    let status = child
        .wait()
        .await
        .map_err(|e| DemingError::Process(format!("failed waiting on `{program}`: {e}")))?;
    let tail = stderr_task.await.unwrap_or_default();

    if !status.success() {
        return Err(DemingError::Process(format!(
            "`{program} {}` exited with {status}:\n{}",
            args.join(" "),
            tail.join("\n")
        )));
    }
    Ok(())
}

/// Windows-safe atomic binary swap: writes `target.new`, renames running `target` → `target.old`,
/// then renames `target.new` → `target`.
pub fn atomic_swap_binary(target: &Path, bytes: &[u8]) -> Result<()> {
    let staged = target.with_extension("exe.new");
    let backup = target.with_extension("exe.old");

    if backup.exists() {
        let _ = fs::remove_file(&backup);
    }
    {
        let mut f = File::create(&staged)?;
        f.write_all(bytes)?;
        f.flush()?;
    }

    if target.exists() {
        fs::rename(target, &backup)?;
    }
    if let Err(e) = fs::rename(&staged, target) {
        if backup.exists() {
            let _ = fs::rename(&backup, target);
        }
        return Err(DemingError::Io(e));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(target, fs::Permissions::from_mode(0o755));
    }

    Ok(())
}

/// Removes leftover `*.old` and `*.new` updater files next to the running binary on startup.
pub fn cleanup_old_update_files() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if name.ends_with(".old") || name.ends_with(".new") {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
}

/// Spawns a fresh instance of the current executable so an installed update takes effect immediately.
pub fn spawn_updated_relaunch() -> Result<()> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe)
        .spawn()
        .map_err(|e| DemingError::Process(format!("failed to relaunch Deming: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_tags_and_prereleases() {
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.2.0-beta.1", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
    }

    #[test]
    fn atomic_swap_replaces_file_and_creates_backup() {
        let dir = std::env::temp_dir().join(format!("deming-upd-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("deming.exe");
        fs::write(&target, b"old-binary").unwrap();

        atomic_swap_binary(&target, b"new-binary").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-binary");
        assert!(dir.join("deming.exe.old").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
