//! Where zox keeps what it builds: one entry per project under a cache directory outside every
//! project, so build backends and linters that walk a project never walk its environments.

use crate::sys;
use anyhow::Context;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use unicode_width::UnicodeWidthStr;

/// The cache directory: `ZOX_CACHE_DIR` (relative to `cwd`) when set and not empty, else the
/// platform's `default` (`sys::default_cache`).
pub fn base_from(
    zox: Option<OsString>,
    default: Option<PathBuf>,
    cwd: &Path,
) -> anyhow::Result<PathBuf> {
    if let Some(z) = zox.filter(|v| !v.is_empty()) {
        return Ok(cwd.join(z));
    }
    default.ok_or_else(|| {
        anyhow::anyhow!(
            "cannot place zox's cache: set ZOX_CACHE_DIR or {}",
            sys::CACHE_VAR
        )
    })
}

/// `base_from` with this process's environment and current directory.
pub fn base() -> anyhow::Result<PathBuf> {
    base_from(
        std::env::var_os("ZOX_CACHE_DIR"),
        sys::default_cache(|k| std::env::var_os(k)),
        &std::env::current_dir()?,
    )
}

/// A project's entry: `<base>/projects/<root's name>-<hash of its canonical path>`, with no
/// leading dot, so that it isn't hidden.
pub fn entry(base: &Path, root: &Path) -> anyhow::Result<PathBuf> {
    let real = sys::real_path(root)
        .map_err(|e| anyhow::anyhow!("cannot resolve {}: {e}", root.display()))?;
    if cfg!(windows) && real.to_str().is_none() {
        anyhow::bail!(
            "cannot place zox's cache for {}: the path is not valid Unicode",
            real.display()
        );
    }
    let name: String = real
        .file_name()
        .map_or("root".into(), |n| n.to_string_lossy().into_owned())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(50)
        .collect::<String>()
        .trim_start_matches('.')
        .to_string();
    let hash = &crate::ir::sha256_hex(real.as_os_str().as_encoded_bytes())[..8];
    Ok(base.join("projects").join(format!("{name}-{hash}")))
}

/// Marks `entry` as `root`'s and in use: creates it, rewrites its `project` file (whose mtime
/// records the last use) and returns its `in-use.lock`, held shared until dropped, so that
/// `zox cache clean` leaves the entry alone meanwhile.
pub fn hold(entry: &Path, root: &Path) -> anyhow::Result<std::fs::File> {
    let real =
        sys::real_path(root).with_context(|| format!("cannot resolve {}", root.display()))?;
    std::fs::create_dir_all(entry).with_context(|| format!("cannot create {}", entry.display()))?;
    let path = entry.join("in-use.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let cleaning = || anyhow::anyhow!("zox cache clean is removing {}; run again", entry.display());
    match file.try_lock_shared() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(cleaning()),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("cannot lock {}", path.display()));
        }
    }
    // A clean that ended between the open and the lock removed this file: its lock guards nothing.
    if !sys::same_file(&path, &file)? {
        return Err(cleaning());
    }
    let project = entry.join("project");
    std::fs::write(&project, real.as_os_str().as_encoded_bytes())
        .with_context(|| format!("cannot write {}", project.display()))?;
    Ok(file)
}

/// One project's entry, as `zox cache list` shows it.
pub struct Listed {
    pub dir: PathBuf,
    /// The project's path, from the entry's `project` file; `None` if it has none.
    pub project: Option<PathBuf>,
    /// Disk space the entry uses, each file counted once.
    pub bytes: u64,
    /// When a run last used the entry: its `project` file's mtime.
    pub used: Option<SystemTime>,
}

/// Every entry directory under `base`, with the project path from its `project` file (`None` if
/// it has none), sorted by project path. Reads no sizes.
pub fn entries(base: &Path) -> anyhow::Result<Vec<(PathBuf, Option<PathBuf>)>> {
    let projects = base.join("projects");
    let read = match std::fs::read_dir(&projects) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        read => read.with_context(|| format!("cannot read {}", projects.display()))?,
    };
    let mut found = vec![];
    for e in read {
        let dir = e
            .with_context(|| format!("cannot read {}", projects.display()))?
            .path();
        if !dir.is_dir() {
            continue;
        }
        let project = std::fs::read(dir.join("project"))
            .ok()
            .and_then(sys::path_from_bytes);
        found.push((dir, project));
    }
    found.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    Ok(found)
}

/// Every entry under `base`, by project path, and the space they use together: hard links
/// within and across entries count once.
pub fn list(base: &Path) -> anyhow::Result<(Vec<Listed>, u64)> {
    let mut all = HashMap::new();
    let mut listed = vec![];
    for (dir, project) in entries(base)? {
        let used = std::fs::metadata(dir.join("project"))
            .and_then(|m| m.modified())
            .ok();
        let mut own = HashMap::new();
        usage(&dir, &mut own);
        let bytes = own.values().sum();
        all.extend(own);
        listed.push(Listed {
            dir,
            project,
            bytes,
            used,
        });
    }
    Ok((listed, all.values().sum()))
}

/// The disk space `dir` and everything under it use, each file counted once.
pub fn bytes(dir: &Path) -> u64 {
    let mut own = HashMap::new();
    usage(dir, &mut own);
    own.values().sum()
}

/// Records the disk usage of `path` and everything under it in `seen`, by inode, as `du` counts
/// it. Symbolic links are not followed, and what cannot be read is skipped.
fn usage(path: &Path, seen: &mut HashMap<(u64, u64), u64>) {
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return;
    };
    if let Some(key) = sys::usage_key(path, &m) {
        seen.insert(key, sys::disk_bytes(&m));
    }
    if m.is_dir() {
        for e in std::fs::read_dir(path).into_iter().flatten().flatten() {
            usage(&e.path(), seen);
        }
    }
}

/// Removes `entry`, or returns `false` and leaves it if a run holds its `in-use.lock`.
pub fn remove(entry: &Path) -> anyhow::Result<bool> {
    let path = entry.join("in-use.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("cannot lock {}", path.display()));
        }
    }
    sys::remove_dir_all(entry)
        .with_context(|| format!("cannot remove {}{}", entry.display(), sys::BUSY_HINT))?;
    Ok(true)
}

/// `zox cache list`'s output: a line per entry, then the total.
pub fn listing(base: &Path) -> anyhow::Result<String> {
    let (listed, total) = list(base)?;
    if listed.is_empty() {
        return Ok(format!("nothing cached in {}\n", shown(base)));
    }
    let rows: Vec<[String; 3]> = listed
        .iter()
        .map(|l| {
            let name = match &l.project {
                Some(p) if p.exists() => shown(p),
                Some(p) => format!("{} (missing)", shown(p)),
                None => format!("{} (unknown project)", shown(&l.dir)),
            };
            [name, size(l.bytes), ago(l.used)]
        })
        .collect();
    let width = |i: usize| rows.iter().map(|r| r[i].width()).max().unwrap_or(0);
    let (w0, w1) = (width(0), width(1));
    let mut out = String::new();
    for [name, bytes, used] in &rows {
        let pad = w0 - name.width();
        out.push_str(&format!("{name}{:pad$}  {bytes:>w1$}  {used}\n", ""));
    }
    let n = listed.len();
    let (noun, verb) = if n == 1 {
        ("project", "uses")
    } else {
        ("projects", "use")
    };
    out.push_str(&format!(
        "{n} {noun} {verb} {} in {}\n",
        size(total),
        shown(base)
    ));
    Ok(out)
}

/// `path`, with `~` for the home directory.
pub fn shown(path: &Path) -> String {
    let home = sys::home();
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// `bytes` in binary units, such as `45.2 MiB`.
pub fn size(bytes: u64) -> String {
    let mut v = bytes as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB"] {
        v /= 1024.0;
        if v < 1024.0 || unit == "TiB" {
            return format!("{v:.1} {unit}");
        }
    }
    unreachable!()
}

/// How long ago `t` was, such as `3 days ago`.
fn ago(t: Option<SystemTime>) -> String {
    let Some(s) = t.and_then(|t| t.elapsed().ok()).map(|d| d.as_secs()) else {
        return "unknown".into();
    };
    let (n, unit) = match s {
        0..60 => return "just now".into(),
        60..3600 => (s / 60, "minute"),
        3600..86400 => (s / 3600, "hour"),
        _ => (s / 86400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(s: &str) -> Option<OsString> {
        Some(s.into())
    }

    #[test]
    fn base_prefers_zox_cache_dir_then_the_default() {
        let cwd = Path::new("/work");
        let default = || Some(PathBuf::from("/d/zox"));
        let base = |z, d| base_from(z, d, cwd).unwrap();
        assert_eq!(base(some("/z"), default()), Path::new("/z"));
        assert_eq!(base(some("rel"), None), Path::new("/work/rel"));
        assert_eq!(base(some(""), default()), Path::new("/d/zox"));
        assert_eq!(base(None, default()), Path::new("/d/zox"));
        assert!(base_from(None, None, cwd).is_err());
        assert!(base_from(some(""), None, cwd).is_err());
    }

    #[test]
    fn a_hard_link_counts_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let a = dir.path().join("a");
        std::fs::write(&a, vec![1u8; 100_000]).unwrap();
        let alone = bytes(dir.path());
        std::fs::hard_link(&a, dir.path().join("b")).unwrap();
        assert!(alone >= 100_000, "{alone}");
        assert_eq!(bytes(dir.path()), alone);
    }

    #[test]
    fn sizes_and_ages_read_naturally() {
        assert_eq!(size(512), "0.5 KiB");
        assert_eq!(size((45 << 20) + (200 << 10)), "45.2 MiB");
        assert_eq!(size(5 << 50), "5120.0 TiB");
        let back = |s| Some(SystemTime::now() - std::time::Duration::from_secs(s));
        assert_eq!(ago(back(5)), "just now");
        assert_eq!(ago(back(60)), "1 minute ago");
        assert_eq!(ago(back(7200)), "2 hours ago");
        assert_eq!(ago(back(86400 * 12)), "12 days ago");
        assert_eq!(ago(None), "unknown");
    }

    #[test]
    fn entry_is_per_canonical_root() {
        let dir = tempfile::TempDir::new().unwrap();
        let (a, b) = (dir.path().join("my app"), dir.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let base = Path::new("/c");
        let ea = entry(base, &a).unwrap();
        assert_eq!(ea, entry(base, &a).unwrap());
        assert_ne!(ea, entry(base, &b).unwrap());
        assert_eq!(ea.parent().unwrap(), Path::new("/c/projects"));
        let name = ea.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("my-app-") && name.len() == "my-app-".len() + 8,
            "{name}"
        );
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&a, &link).unwrap();
            assert_eq!(entry(base, &link).unwrap(), ea);
        }
        assert_eq!(entry(base, &a.join("..").join("my app")).unwrap(), ea);
        // A leading dot would hide the entry from `ls`.
        let hidden = dir.path().join(".hidden");
        std::fs::create_dir_all(&hidden).unwrap();
        let name = entry(base, &hidden).unwrap();
        assert!(
            name.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("hidden-"),
            "{name:?}"
        );
    }
}
