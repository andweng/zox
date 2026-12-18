//! `zox cache list` and `zox cache clean`, against projects that real runs put in the cache.

#[allow(dead_code)]
mod common;

use common::{command, entry_in, project};
use std::path::{Path, PathBuf};
use std::process::Output;
use tempfile::TempDir;

/// `zox args` in `cwd`, with `cache` as its cache directory.
fn zox(cwd: &Path, cache: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_zox"))
        .args(args)
        .current_dir(cwd)
        .env("ZOX_CACHE_DIR", cache)
        .output()
        .unwrap()
}

/// A project whose one task has run once, with `cache` as its cache directory.
fn ran(cache: &Path) -> TempDir {
    let dir = project(
        "[tool.zox.tasks.t]\nenv_mode = \"resolved\"\ncommands = [[\"python\", \"-c\", \"pass\"]]\n",
    );
    let o = zox(dir.path(), cache, &["run", "t"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    dir
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn real(p: &Path) -> PathBuf {
    zox::sys::real_path(p).unwrap()
}

/// The projects that have an entry in `cache`.
fn cached(cache: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(cache.join("projects"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path().join("project")).unwrap())
        .collect();
    found.sort();
    found
}

#[test]
fn cache_list_shows_projects_sizes_and_missing() {
    let cache = TempDir::new().unwrap();
    let (a, b) = (ran(cache.path()), ran(cache.path()));
    let (a_path, b_path) = (real(a.path()), real(b.path()));
    drop(b);
    // With HOME at the temp dirs' parent, paths under it are shown from `~`. Both are resolved:
    // macOS's temp dir is behind a symlink, and zox shows the cache dir as it was given.
    let home = a_path.parent().unwrap();
    let o = command(env!("CARGO_BIN_EXE_zox"))
        .args(["cache", "list"])
        .current_dir(cache.path())
        .env("ZOX_CACHE_DIR", real(cache.path()))
        .env("HOME", home)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let out = String::from_utf8(o.stdout).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    // Windows has no `~`: zox shows the whole path there.
    let shown = |p: &Path| match cfg!(windows) {
        true => p.display().to_string(),
        false => format!("~/{}", p.file_name().unwrap().to_str().unwrap()),
    };
    let a_line = lines
        .iter()
        .find(|l| l.starts_with(&shown(&a_path)))
        .expect(&out);
    assert!(!a_line.contains("(missing)"), "{out}");
    // A size in binary units, then the last use.
    assert!(a_line.ends_with("iB  just now"), "{out}");
    let b_line = lines
        .iter()
        .find(|l| l.starts_with(&shown(&b_path)))
        .expect(&out);
    assert!(b_line.contains("(missing)"), "{out}");
    let total = lines[2];
    assert!(total.starts_with("2 projects use "), "{out}");
    assert!(
        total.ends_with(&format!(" in {}", shown(&real(cache.path())))),
        "{out}"
    );
}

#[test]
fn cache_list_with_nothing_cached() {
    let cache = TempDir::new().unwrap();
    let o = zox(cache.path(), &cache.path().join("none"), &["cache", "list"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).starts_with("nothing cached in "), "{}", text(&o));
}

#[test]
fn cache_clean_removes_the_current_project() {
    let cache = TempDir::new().unwrap();
    let a = ran(cache.path());
    let o = zox(&a.path().join("src"), cache.path(), &["cache", "clean"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).starts_with("removed "), "{}", text(&o));
    assert!(cached(cache.path()).is_empty());
    assert!(a.path().join(".zox/logs").is_dir());
    // Nothing cached is not an error for the current project.
    let o = zox(a.path(), cache.path(), &["cache", "clean"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
}

#[test]
fn cache_clean_names_another_project() {
    let cache = TempDir::new().unwrap();
    let (a, b, c) = (ran(cache.path()), ran(cache.path()), ran(cache.path()));
    let (a_path, c_path) = (real(a.path()), real(c.path()));
    drop(c);
    // From outside every project; a project that no longer exists can still be named.
    let o = zox(
        cache.path(),
        cache.path(),
        &[
            "cache",
            "clean",
            a_path.to_str().unwrap(),
            c_path.to_str().unwrap(),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(cached(cache.path()), [real(b.path()).to_str().unwrap()]);
}

#[test]
fn cache_clean_refuses_an_entry_in_use() {
    let cache = TempDir::new().unwrap();
    let a = ran(cache.path());
    let entry = entry_in(cache.path());
    let lock = std::fs::File::open(entry.join("in-use.lock")).unwrap();
    lock.lock_shared().unwrap();
    let o = zox(a.path(), cache.path(), &["cache", "clean"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("in use"), "{}", text(&o));
    assert!(entry.join("envs").is_dir());
}

#[test]
fn cache_clean_unknown_project_is_an_error() {
    let cache = TempDir::new().unwrap();
    let a = ran(cache.path());
    let a_path = real(a.path());
    // Every name is checked before anything is removed.
    let o = zox(
        cache.path(),
        cache.path(),
        &[
            "cache",
            "clean",
            a_path.to_str().unwrap(),
            "/no/such/project",
        ],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("/no/such/project"), "{}", text(&o));
    assert_eq!(cached(cache.path()), [a_path.to_str().unwrap()]);
}
