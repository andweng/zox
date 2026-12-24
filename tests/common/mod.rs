//! Helpers shared by the integration tests.

use serde_json::Value;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// `program`, inheriting no variable that changes the colors of `zox` or its tools, so a test
/// sees the same output under any caller's environment, nor the summary file of a GitHub job, so
/// the tests' runs add no tables to it.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new(program);
    for v in [
        "NO_COLOR",
        "FORCE_COLOR",
        "CLICOLOR_FORCE",
        "PY_COLORS",
        "COLUMNS",
        "GITHUB_STEP_SUMMARY",
    ] {
        c.env_remove(v);
    }
    // Relative to the test's current directory, inside its temp dir: never the real cache.
    c.env("ZOX_CACHE_DIR", CACHE);
    c
}

/// `.zox/logs/` as zox shows it, with the platform's separator.
#[allow(dead_code)] // The Unix-only `tui` tests spell it out.
pub const LOGS: &str = if cfg!(windows) {
    ".zox\\logs\\"
} else {
    ".zox/logs/"
};

/// `dir` as zox sees it when run there: resolved where the OS resolves the current directory
/// (macOS's temp dir is behind a symlink), and as given on Windows, which keeps 8.3 short names
/// such as `RUNNER~1`.
#[allow(dead_code)] // Not every test binary uses it.
pub fn as_cwd(dir: &Path) -> std::path::PathBuf {
    match cfg!(windows) {
        true => dir.to_path_buf(),
        false => zox::sys::real_path(dir).unwrap(),
    }
}

/// The cache directory every test's zox uses, relative to its current directory.
pub const CACHE: &str = "zox-cache";

/// The one project entry in `dir`'s cache.
#[allow(dead_code)] // Not every test binary uses it.
pub fn cache_entry(dir: &Path) -> std::path::PathBuf {
    entry_in(&dir.join(CACHE))
}

/// The one project entry in the cache directory `cache`.
#[allow(dead_code)]
pub fn entry_in(cache: &Path) -> std::path::PathBuf {
    let entries: Vec<_> = std::fs::read_dir(cache.join("projects"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    entries.into_iter().next().unwrap()
}

#[allow(dead_code)] // Not every test binary uses it.
pub const PYPROJECT: &str = r#"[project]
name = "demo"
version = "1.0"
requires-python = ">=3.10"

[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"
"#;

/// A `src/`-layout project named `demo` with `tasks` appended as TOML.
#[allow(dead_code)]
pub fn project(tasks: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src/demo")).unwrap();
    std::fs::write(dir.path().join("src/demo/__init__.py"), "").unwrap();
    std::fs::write(
        dir.path().join("pyproject.toml"),
        format!("{PYPROJECT}\n{tasks}"),
    )
    .unwrap();
    dir
}

/// A project with only a `zox.toml`, holding `tasks`.
#[allow(dead_code)] // Not every test binary uses it.
pub fn lone(tasks: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("zox.toml"), tasks).unwrap();
    dir
}

/// The only run's `report.json`.
#[allow(dead_code)] // Not every test binary uses it.
pub fn report(dir: &Path) -> Value {
    let runs = reports(dir);
    assert_eq!(runs.len(), 1, "{runs:#?}");
    runs.into_iter().next().unwrap()
}

/// Every run's `report.json`, in no particular order.
#[allow(dead_code)]
pub fn reports(dir: &Path) -> Vec<Value> {
    std::fs::read_dir(dir.join(".zox/logs"))
        .unwrap()
        .map(|e| {
            let file = e.unwrap().path().join("report.json");
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
        })
        .collect()
}

/// Whether a process with `pid` is still running.
#[allow(dead_code)]
#[cfg(unix)]
pub fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Whether a process with `pid` is still running.
#[allow(dead_code)]
#[cfg(windows)]
pub fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain calls on a handle opened and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code = 0;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok && code == STILL_ACTIVE as u32
    }
}

/// A project with only a `zox.toml`, holding `tasks` and an npm cache of its own, and `tool`, a
/// local npm package: its `tool` command writes its arguments to `argv.json` and its pid to
/// `pid`, then, given `--spin`, runs until stopped.
#[allow(dead_code)]
pub fn npx_project(tasks: &str) -> TempDir {
    let dir = lone(&format!(
        "[env]\nnpm_config_cache = \"{{root}}/npm-cache\"\n\n{tasks}"
    ));
    let tool = dir.path().join("tool");
    std::fs::create_dir(&tool).unwrap();
    std::fs::write(
        tool.join("package.json"),
        r#"{"name": "tool", "version": "1.0.0", "bin": {"tool": "tool.js"}}"#,
    )
    .unwrap();
    std::fs::write(
        tool.join("tool.js"),
        "#!/usr/bin/env node
const fs = require(\"fs\");
fs.writeFileSync(\"argv.json\", JSON.stringify(process.argv.slice(2)));
fs.writeFileSync(\"pid\", String(process.pid));
if (process.argv.includes(\"--spin\")) setInterval(() => {}, 1000);
",
    )
    .unwrap();
    dir
}
