//! World sources: every server works on its own writable copy.

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use deming_core::{ServerSpec, WorldSource};
use deming_runner::machine::free_disk_bytes;
use sha2::{Digest, Sha256};

/// Never copied: the lock belongs to whoever has the source world open.
const NEVER: &str = "session.lock";

/// Disk space that a copy must leave free.
pub const DISK_RESERVE: u64 = 5 << 30;

/// Lowercase SHA-256 of a file.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    io::copy(&mut f, &mut h).with_context(|| format!("cannot read {}", path.display()))?;
    Ok(hex::encode(h.finalize()))
}

/// One file of a world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldFile {
    /// Relative to the world, with `/`.
    pub name: String,
    pub size: u64,
    pub modified_ms: u128,
}

/// The files a copy of `world` would have, sorted by name.
pub fn world_files(world: &Path, exclude: &[String]) -> Result<Vec<WorldFile>> {
    fn walk(root: &Path, dir: &Path, exclude: &[String], out: &mut Vec<WorldFile>) -> Result<()> {
        for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            // a link would let a server write outside its copy
            ensure!(!kind.is_symlink(), "{} is a link: worlds must hold real files", path.display());
            if kind.is_dir() {
                walk(root, &path, exclude, out)?;
                continue;
            }
            let file = entry.file_name().to_string_lossy().into_owned();
            if file == NEVER || exclude.iter().any(|p| file.starts_with(p.as_str())) {
                continue;
            }
            let meta = entry.metadata()?;
            out.push(WorldFile {
                name: path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/"),
                size: meta.len(),
                modified_ms: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis()),
            });
        }
        Ok(())
    }
    ensure!(world.join("level.dat").is_file(), "{} is not a world: it has no level.dat", world.display());
    let mut out = Vec::new();
    walk(world, world, exclude, &mut out)?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// A game or server that has the world open holds a lock on `session.lock`.
fn ensure_closed(world: &Path) -> Result<()> {
    if let Err(e) = std::fs::read(world.join(NEVER)) {
        if e.kind() != io::ErrorKind::NotFound {
            bail!("world {} is open in a running game or server ({e})", world.display());
        }
    }
    Ok(())
}

/// Cheap check that a source is unchanged: names, sizes and times.
pub fn world_fingerprint(files: &[WorldFile]) -> String {
    let mut h = Sha256::new();
    for f in files {
        h.update(format!("{}\0{}\0{}\n", f.name, f.size, f.modified_ms));
    }
    hex::encode(h.finalize())
}

/// SHA-256 over the names and contents of all files.
pub fn world_hash(world: &Path, files: &[WorldFile]) -> Result<String> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let hashes = std::sync::Mutex::new(vec![String::new(); files.len()]);
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| -> Result<()> {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(f) = files.get(i) else { return Ok(()) };
                        let sum = sha256_file(&world.join(&f.name))?;
                        if let Ok(mut g) = hashes.lock() {
                            g[i] = sum;
                        }
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().map_err(|_| anyhow::anyhow!("hashing thread panicked"))??;
        }
        anyhow::Ok(())
    })?;
    let mut h = Sha256::new();
    for (f, sum) in files.iter().zip(hashes.into_inner().unwrap_or_default()) {
        h.update(format!("{}\0{sum}\n", f.name));
    }
    Ok(hex::encode(h.finalize()))
}

/// Fails when writing `bytes` below `dir` would leave less than `reserve` free.
pub fn ensure_disk_space(dir: &Path, bytes: u64, reserve: u64) -> Result<()> {
    if let Some(free) = free_disk_bytes(dir) {
        ensure!(
            free >= bytes.saturating_add(reserve),
            "not enough disk space at {}: {:.1} GB are free, {:.1} GB are needed and {:.1} GB must stay free",
            dir.display(),
            free as f64 / 1e9,
            bytes as f64 / 1e9,
            reserve as f64 / 1e9
        );
    }
    Ok(())
}

/// Copies a world, byte by byte: region files are written in place, so a hardlink would reach the source.
pub fn copy_world(world: &Path, exclude: &[String], to: &Path) -> Result<u64> {
    ensure_closed(world)?;
    ensure!(!to.join("level.dat").exists(), "{} already holds a world", to.display());
    let files = world_files(world, exclude)?;
    let bytes = files.iter().map(|f| f.size).sum();
    ensure_disk_space(to, bytes, DISK_RESERVE)?;
    for f in &files {
        let target = to.join(&f.name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(world.join(&f.name), &target)
            .with_context(|| format!("cannot copy {} to {}", f.name, target.display()))?;
    }
    Ok(bytes)
}

/// Unpacks a zipped world into the cache, once per content, and returns the folder with `level.dat`.
pub fn unpack_snapshot(archive: &Path, expected: Option<&str>, cache: &Path) -> Result<PathBuf> {
    let sha = sha256_file(archive)?;
    if let Some(e) = expected {
        ensure!(e.eq_ignore_ascii_case(&sha), "{} has SHA-256 {sha}, expected {e}", archive.display());
    }
    let dir = cache.join("worlds").join(&sha);
    if !dir.is_dir() {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)
            .with_context(|| format!("{} is not a zip file", archive.display()))?;
        let mut bytes = 0;
        for i in 0..zip.len() {
            bytes += zip.by_index(i)?.size();
        }
        ensure_disk_space(cache, bytes, DISK_RESERVE)?;
        // another process may unpack the same world: whoever renames first wins
        let part = cache.join("worlds").join(format!("{}.{}.part", &sha[..16], std::process::id()));
        std::fs::create_dir_all(&part)?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.enclosed_name().with_context(|| format!("unsafe path '{}' in archive", entry.name()))?;
            let target = part.join(name);
            if entry.is_dir() {
                std::fs::create_dir_all(&target)?;
                continue;
            }
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)?;
            }
            io::copy(&mut entry, &mut std::fs::File::create(&target)?)?;
        }
        if std::fs::rename(&part, &dir).is_err() {
            let _ = std::fs::remove_dir_all(&part);
            ensure!(dir.is_dir(), "cannot create {}", dir.display());
        }
    }
    find_world(&dir).with_context(|| format!("{} holds no world (no level.dat)", archive.display()))
}

fn find_world(dir: &Path) -> Option<PathBuf> {
    if dir.join("level.dat").is_file() {
        return Some(dir.to_path_buf());
    }
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        p.is_dir().then(|| find_world(&p)).flatten()
    })
}

/// Puts the world of `spec` into `server_dir`. Blocking: copies can be large.
pub fn prepare_world(spec: &mut ServerSpec, server_dir: &Path, cache: &Path) -> Result<()> {
    let level = spec.server_properties.get("level-name").cloned().unwrap_or_else(|| "world".to_string());
    ensure!(
        !level.is_empty() && Path::new(&level).components().all(|c| matches!(c, std::path::Component::Normal(_))),
        "level-name '{level}' must be a folder in the server directory"
    );
    match spec.world.clone() {
        None => {}
        Some(WorldSource::Generated { seed, level_type }) => {
            spec.server_properties.insert("level-seed".to_string(), seed);
            if let Some(t) = level_type {
                spec.server_properties.insert("level-type".to_string(), t);
            }
        }
        Some(WorldSource::Folder { path, exclude }) => {
            copy_world(&path, &exclude, &server_dir.join(level))?;
        }
        Some(WorldSource::Snapshot { archive, sha256, exclude }) => {
            let world = unpack_snapshot(&archive, sha256.as_deref(), cache)?;
            copy_world(&world, &exclude, &server_dir.join(level))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("deming-world-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(d.join("src/region")).unwrap();
        std::fs::write(d.join("src/level.dat"), "level").unwrap();
        std::fs::write(d.join("src/region/r.0.0.mca"), "region").unwrap();
        std::fs::write(d.join("src/session.lock"), "x").unwrap();
        std::fs::write(d.join("src/manhattan-fleet.json"), "old job").unwrap();
        d
    }

    #[test]
    fn copies_are_independent_of_the_source() {
        let d = dir();
        let exclude = vec!["manhattan-fleet".to_string()];
        copy_world(&d.join("src"), &exclude, &d.join("copy")).unwrap();
        std::fs::OpenOptions::new().append(true).open(d.join("copy/region/r.0.0.mca")).unwrap().write_all(b"!").unwrap();
        assert_eq!(std::fs::read_to_string(d.join("src/region/r.0.0.mca")).unwrap(), "region");
        assert!(!d.join("copy/session.lock").exists() && !d.join("copy/manhattan-fleet.json").exists());
        // never over an existing world
        assert!(copy_world(&d.join("src"), &[], &d.join("copy")).is_err());

        let files = world_files(&d.join("src"), &exclude).unwrap();
        let same = world_files(&d.join("copy"), &exclude).unwrap();
        assert_ne!(world_hash(&d.join("src"), &files).unwrap(), world_hash(&d.join("copy"), &same).unwrap());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_snapshot_is_unpacked_once_and_checked() {
        let d = dir();
        let archive = d.join("w.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("my world/level.dat", o).unwrap();
        z.write_all(b"level").unwrap();
        z.finish().unwrap();
        let w = unpack_snapshot(&archive, None, &d.join("cache")).unwrap();
        assert!(w.ends_with("my world"));
        assert_eq!(unpack_snapshot(&archive, None, &d.join("cache")).unwrap(), w);
        assert!(unpack_snapshot(&archive, Some("00"), &d.join("cache")).is_err());

        let mut spec = ServerSpec {
            world: Some(WorldSource::Snapshot { archive, sha256: None, exclude: vec![] }),
            ..ServerSpec::default()
        };
        prepare_world(&mut spec, &d.join("server"), &d.join("cache")).unwrap();
        assert!(d.join("server/world/level.dat").is_file());
        spec.server_properties.insert("level-name".into(), "../out".into());
        assert!(prepare_world(&mut spec, &d.join("server"), &d.join("cache")).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_full_disk_is_refused_before_anything_is_written() {
        let d = dir();
        let result = ensure_disk_space(&d, u64::MAX / 2, 0);
        if cfg!(windows) {
            assert!(result.unwrap_err().to_string().contains("not enough disk space"));
        }
        let _ = std::fs::remove_dir_all(d);
    }
}
