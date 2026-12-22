//! Pinned inputs: everything a cell runs is copied into Deming's cache once and named by its hash.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use deming_core::{DemingConfig, ModLoader, ModSource, WorldSource};
use deming_engine::world::{
    ensure_disk_space, sha256_file, unpack_snapshot, world_files, world_fingerprint, world_hash,
};
use deming_fetch::{
    ensure_java_runtime_with_progress, required_java_version, resolve_and_install_loader_with_progress,
    resolve_mods_with_progress, LoaderSide, ModrinthClient,
};
use deming_runner::JobHandle;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::plan::{Cell, Work};
use crate::spec::ExperimentSpec;

/// One pinned file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pinned {
    /// Where it came from.
    pub source: PathBuf,
    pub sha256: String,
    /// The copy that is used.
    pub path: PathBuf,
}

/// One pinned world: it is not copied into the cache, but checked before every use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedWorld {
    pub path: PathBuf,
    pub exclude: Vec<String>,
    /// Over the names and contents of all files.
    pub sha256: String,
    /// Over names, sizes and times: a cheap check that nothing changed.
    pub fingerprint: String,
    pub bytes: u64,
}

/// Every input of an experiment, by content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    pub engine_a: Pinned,
    pub engine_b: Pinned,
    pub java: Pinned,
    pub server_jar: Pinned,
    pub mods: Vec<Pinned>,
    /// Folder with the server's libraries, and its hash.
    pub server_files: PathBuf,
    pub server_files_sha256: String,
    /// By [`world_key`].
    pub worlds: BTreeMap<String, PinnedWorld>,
    /// Hash of every scenario's work, by `scenario|seed|bots`.
    pub scenarios: BTreeMap<String, String>,
    /// Project files of real jobs, by their original path.
    pub projects: BTreeMap<String, Pinned>,
}

impl Pins {
    /// Contents only: equal for two experiments that measure the same things, wherever the files are.
    pub fn digest(&self) -> String {
        let mut h = Sha256::new();
        for p in [&self.engine_a, &self.engine_b, &self.java, &self.server_jar].into_iter().chain(&self.mods) {
            h.update(&p.sha256);
        }
        h.update(&self.server_files_sha256);
        for (k, v) in &self.scenarios {
            h.update(format!("{k}={v}\n"));
        }
        for w in self.worlds.values() {
            h.update(&w.sha256);
        }
        hex::encode(h.finalize())
    }
}

/// Names a world source.
pub fn world_key(w: &WorldSource) -> String {
    serde_json::to_string(w).unwrap_or_default()
}

fn text_hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Copies a file into the cache under its hash. The copy is checked again each time: it is hardlinked into servers.
pub fn pin_file(cache: &Path, source: &Path) -> Result<Pinned> {
    let sha256 = sha256_file(source)?;
    let name = source.file_name().with_context(|| format!("{} is not a file", source.display()))?;
    let dir = cache.join("pinned").join(&sha256[..32]);
    let path = dir.join(name);
    if !path.is_file() || sha256_file(&path)? != sha256 {
        std::fs::create_dir_all(&dir)?;
        let part = dir.join(format!("{}.part", uuid::Uuid::new_v4()));
        std::fs::copy(source, &part)?;
        ensure!(sha256_file(&part)? == sha256, "{} changed while it was copied", source.display());
        // a running experiment may use the old copy, but then it was intact and we are not here
        if let Err(e) = std::fs::rename(&part, &path) {
            let _ = std::fs::remove_file(&part);
            return Err(e).with_context(|| format!("cannot write {}", path.display()));
        }
    }
    Ok(Pinned { source: source.to_path_buf(), sha256, path })
}

/// Folders of an installed server that never change while it runs.
const SERVER_FOLDERS: [&str; 3] = ["libraries", "versions", ".fabric/server"];

fn folder_files(root: &Path) -> Result<Vec<PathBuf>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for e in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
            let e = e?;
            if e.file_type()?.is_dir() {
                walk(root, &e.path(), out)?;
            } else {
                out.push(e.path().strip_prefix(root)?.to_path_buf());
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    for sub in SERVER_FOLDERS {
        if root.join(sub).is_dir() {
            walk(root, &root.join(sub), &mut out)?;
        }
    }
    out.sort();
    Ok(out)
}

fn hash_folder(root: &Path) -> Result<String> {
    let mut h = Sha256::new();
    for f in folder_files(root)? {
        h.update(format!("{}\0{}\n", f.to_string_lossy().replace('\\', "/"), sha256_file(&root.join(&f))?));
    }
    Ok(hex::encode(h.finalize()))
}

/// Copies an installed server's libraries into the cache, so that no hardlink ever points outside of it.
fn pin_server_files(cache: &Path, from: &Path) -> Result<(PathBuf, String)> {
    ensure!(from.join("libraries").is_dir(), "{} has no 'libraries': it is not an installed server", from.display());
    let sha = hash_folder(from)?;
    let dir = cache.join("server-files").join(&sha[..32]);
    if dir.is_dir() {
        ensure!(hash_folder(&dir)? == sha, "{} was changed: delete it and try again", dir.display());
        return Ok((dir, sha));
    }
    let part = cache.join("server-files").join(format!("{}.part", uuid::Uuid::new_v4()));
    for f in folder_files(from)? {
        let to = part.join(&f);
        std::fs::create_dir_all(to.parent().unwrap_or(&part))?;
        std::fs::copy(from.join(&f), &to)?;
    }
    if std::fs::rename(&part, &dir).is_err() {
        let _ = std::fs::remove_dir_all(&part);
        ensure!(dir.is_dir(), "cannot create {}", dir.display());
    }
    Ok((dir, sha))
}

/// Lets the launcher download and unpack the server once. Without an accepted EULA it stops right after that.
async fn install_server_files(cache: &Path, java: &Path, jar: &Pinned) -> Result<PathBuf> {
    let dir = cache.join("server-installs").join(&jar.sha256[..32]);
    if dir.join("installed").is_file() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)?;
    let mut child = tokio::process::Command::new(java)
        .arg("-jar")
        .arg(&jar.path)
        .arg("nogui")
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot start {}", java.display()))?;
    let job = JobHandle::new()?;
    let _ = job.assign_tokio_child(&child);
    let done = tokio::time::timeout(Duration::from_secs(600), child.wait()).await;
    let _ = job.terminate_all();
    done.context("installing the server took more than 10 minutes")??;
    ensure!(dir.join("libraries").is_dir(), "the server launcher installed nothing in {}", dir.display());
    std::fs::write(dir.join("installed"), "")?;
    Ok(dir)
}

fn pin_world(source: &WorldSource, cache: &Path) -> Result<Option<PinnedWorld>> {
    let (path, exclude) = match source {
        WorldSource::Generated { .. } => return Ok(None),
        WorldSource::Folder { path, exclude } => (path.clone(), exclude.clone()),
        WorldSource::Snapshot { archive, sha256, exclude } => {
            (unpack_snapshot(archive, sha256.as_deref(), cache)?, exclude.clone())
        }
    };
    let files = world_files(&path, &exclude)?;
    Ok(Some(PinnedWorld {
        sha256: world_hash(&path, &files)?,
        fingerprint: world_fingerprint(&files),
        bytes: files.iter().map(|f| f.size).sum(),
        path,
        exclude,
    }))
}

/// Fails when a world changed since it was pinned.
pub fn check_world(w: &PinnedWorld) -> Result<()> {
    ensure!(
        world_fingerprint(&world_files(&w.path, &w.exclude)?) == w.fingerprint,
        "world {} changed since the experiment began",
        w.path.display()
    );
    Ok(())
}

/// Resolves, copies and hashes every input. `say` hears what takes time.
pub async fn provision(
    config: &DemingConfig,
    spec: &ExperimentSpec,
    cells: &[Cell],
    say: &(dyn Fn(&str) + Send + Sync),
) -> Result<Pins> {
    let cache = config.cache_dir();
    std::fs::create_dir_all(&cache)?;
    let srv = &spec.server;

    let java = match &srv.java {
        Some(j) => j.clone(),
        None => {
            say("getting Java");
            let v = required_java_version(&srv.mc_version);
            ensure_java_runtime_with_progress(&cache, v, None).await.context("cannot get Java")?.executable
        }
    };
    // Java stays where it is: it is a folder, not a file
    let java = Pinned { sha256: sha256_file(&java)?, source: java.clone(), path: java };

    let staging = cache.join("staging").join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&staging)?;
    let result = async {
        let jar = match &srv.jar {
            Some(j) => j.clone(),
            None => {
                say("getting the Fabric server launcher");
                resolve_and_install_loader_with_progress(
                    config, &srv.mc_version, ModLoader::Fabric, Some(&srv.loader_version), LoaderSide::Server,
                    &staging, Some(&java.path), None,
                )
                .await
                .context("cannot get the Fabric server launcher")?
                .server_jar
                .context("the loader has no server jar")?
            }
        };
        let server_jar = pin_file(&cache, &jar)?;

        let installed = match &srv.files {
            Some(f) => f.clone(),
            None => {
                say("installing the server's libraries (once)");
                install_server_files(&cache, &java.path, &server_jar).await?
            }
        };
        let (server_files, server_files_sha256) = pin_server_files(&cache, &installed)?;

        let mut mods = Vec::new();
        let mut remote = Vec::new();
        for m in &srv.mods {
            match m {
                ModSource::LocalPath(p) => mods.push(pin_file(&cache, p)?),
                m @ ModSource::Modrinth { .. } => remote.push(m.clone()),
            }
        }
        if !remote.is_empty() {
            say("getting mods from Modrinth");
            let dir = staging.join("mods");
            let client = ModrinthClient::new()?;
            resolve_mods_with_progress(&client, &remote, &srv.mc_version, ModLoader::Fabric, &cache, &dir, None)
                .await
                .context("cannot get mods")?;
            let mut jars: Vec<PathBuf> = std::fs::read_dir(&dir)?.filter_map(|e| Some(e.ok()?.path())).collect();
            jars.sort();
            for j in jars {
                mods.push(pin_file(&cache, &j)?);
            }
        }
        let mut names = std::collections::HashSet::new();
        for m in &mods {
            ensure!(names.insert(m.path.file_name()), "two mods are called {:?}", m.path.file_name());
        }
        anyhow::Ok((server_jar, server_files, server_files_sha256, mods))
    }
    .await;
    let _ = std::fs::remove_dir_all(&staging);
    let (server_jar, server_files, server_files_sha256, mods) = result?;

    let mut worlds = BTreeMap::new();
    let mut scenarios = BTreeMap::new();
    let mut projects = BTreeMap::new();
    for c in cells.iter().filter(|c| c.repeat == 1 && c.side == crate::plan::Side::A) {
        let key = format!("{}|{}|{}", c.scenario, c.seed.as_deref().unwrap_or("-"), c.bots);
        let hash = match &*c.work {
            Work::Suite { batch, .. } => text_hash(&serde_json::to_string(batch)?),
            Work::Real { project, world, start, minutes, properties } => {
                let name = project.to_string_lossy().into_owned();
                if !projects.contains_key(&name) {
                    projects.insert(name.clone(), pin_file(&cache, project)?);
                }
                let wk = world_key(world);
                if !worlds.contains_key(&wk) {
                    say("hashing a world");
                    let (w, cache) = (world.clone(), cache.clone());
                    if let Some(p) = tokio::task::spawn_blocking(move || pin_world(&w, &cache)).await?? {
                        worlds.insert(wk.clone(), p);
                    }
                }
                let world_id = worlds.get(&wk).map_or(wk, |w: &PinnedWorld| w.sha256.clone());
                text_hash(&format!("{}|{world_id}|{start}|{minutes}|{properties:?}", projects[&name].sha256))
            }
        };
        scenarios.insert(key, hash);
    }

    // the kept worlds and one copy per running cell must fit
    let largest = worlds.values().map(|w: &PinnedWorld| w.bytes).max().unwrap_or(0);
    ensure_disk_space(&config.workspace_dir, largest * spec.parallel as u64, spec.limits.free_disk_mb << 20)?;

    Ok(Pins {
        engine_a: pin_file(&cache, &spec.a.engine)?,
        engine_b: pin_file(&cache, &spec.b.engine)?,
        java,
        server_jar,
        mods,
        server_files,
        server_files_sha256,
        worlds,
        scenarios,
        projects,
    })
}

fn link_or_copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(p) = to.parent() {
        std::fs::create_dir_all(p)?;
    }
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).with_context(|| format!("cannot copy {} to {}", from.display(), to.display()))?;
    }
    Ok(())
}

/// Fills a new server directory. Only jars from Deming's cache are hardlinked; everything else is copied.
pub fn build_server_dir(pins: &Pins, dir: &Path) -> Result<()> {
    if dir.exists() {
        bail!("{} exists already", dir.display());
    }
    std::fs::create_dir_all(dir.join("mods"))?;
    for f in folder_files(&pins.server_files)? {
        let (from, to) = (pins.server_files.join(&f), dir.join(&f));
        if f.extension().is_some_and(|e| e == "jar") {
            link_or_copy(&from, &to)?;
        } else {
            std::fs::create_dir_all(to.parent().unwrap_or(dir))?;
            std::fs::copy(&from, &to)?;
        }
    }
    for m in &pins.mods {
        link_or_copy(&m.path, &dir.join("mods").join(m.path.file_name().unwrap_or_default()))?;
    }
    link_or_copy(&pins.server_jar.path, &dir.join("server.jar"))
}
