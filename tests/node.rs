//! Node tasks: pnpm installs Node and each task's pinned tools into zox's cache, and the
//! commands run with them first on `PATH`. These need pnpm 12.30 or later on `PATH`.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

mod common;

use common::{command, lone};

const IS7: &str = r#""is-number@7.0.0""#;
const NODE_VERSION: &str = r#"[["node", "--version"]]"#;

/// A Node task `name` on Node 24.24.0 with `npm` (TOML list items) and `commands` (a TOML list).
fn node_task(name: &str, npm: &str, commands: &str) -> String {
    format!(
        "[tasks.{name}]\nruntime = \"node\"\nnode = \"24.24.0\"\nnpm = [{npm}]\ncommands = {commands}\n"
    )
}

fn zox(dir: &Path, args: &[&str]) -> Command {
    let mut c = command(env!("CARGO_BIN_EXE_zox"));
    c.args(args).current_dir(dir);
    c
}

fn code(o: &Output) -> Option<i32> {
    if o.status.code() != Some(0) {
        eprintln!("stdout: {}", String::from_utf8_lossy(&o.stdout));
        eprintln!("stderr: {}", String::from_utf8_lossy(&o.stderr));
    }
    o.status.code()
}

/// Runs zox in `dir` with `envs`, and returns its exit code and report, clearing the logs so the
/// next run's report is the only one.
fn run(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (Option<i32>, Value) {
    let o = zox(dir, args).envs(envs.iter().copied()).output().unwrap();
    let r = common::report(dir);
    std::fs::remove_dir_all(dir.join(".zox/logs")).unwrap();
    (code(&o), r)
}

fn entry<'a>(r: &'a Value, id: &str) -> &'a Value {
    r["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("{id} not in {r:#}"))
}

fn env_id(r: &Value, id: &str) -> String {
    entry(r, id)["env_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no env_id: {r:#}"))
        .to_string()
}

/// Task `id`'s environment in `dir`'s cache entry.
fn env_dir(dir: &Path, id: &str) -> PathBuf {
    common::cache_entry(dir)
        .join("envs")
        .join(zox::ir::slug(id))
}

fn manifest(dir: &Path, id: &str) -> Value {
    let file = env_dir(dir, id).join("zox-manifest.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[test]
fn node_task_installs_and_runs() {
    let dir = lone(&node_task(
        "md",
        r#""markdownlint-cli2@0.25.0""#,
        r#"[["markdownlint-cli2", "README.md"]]"#,
    ));
    std::fs::write(dir.path().join("README.md"), "# Title\n").unwrap();
    let (code, r) = run(dir.path(), &["run", "md"], &[]);
    assert_eq!(code, Some(0), "{r:#}");
    let t = entry(&r, "md");
    assert_eq!(t["runtime"], "node", "{r:#}");
    assert!(
        t["env_id"].is_string() && t["provision_seconds"].is_number(),
        "{r:#}"
    );
    let m = manifest(dir.path(), "md");
    let inventory = m["inventory"].as_array().unwrap();
    assert!(
        inventory.iter().any(|p| p == "markdownlint-cli2@0.25.0"),
        "{m:#}"
    );
}

#[test]
fn node_env_is_reused_offline() {
    let dir = lone(&node_task("n", IS7, NODE_VERSION));
    let (first, a) = run(dir.path(), &["run", "n"], &[]);
    assert_eq!(first, Some(0), "{a:#}");
    let (second, b) = run(
        dir.path(),
        &["run", "n"],
        &[("pnpm_config_offline", "true")],
    );
    assert_eq!(second, Some(0), "{b:#}");
    assert_eq!(env_id(&a, "n"), env_id(&b, "n"));
}

#[test]
fn pin_change_rebuilds_and_revert_restores_env_id() {
    let dir = lone("");
    let mut ids = vec![];
    for v in ["7.0.0", "6.0.0", "7.0.0"] {
        let toml = node_task("n", &format!("\"is-number@{v}\""), NODE_VERSION);
        std::fs::write(dir.path().join("zox.toml"), toml).unwrap();
        let (code, r) = run(dir.path(), &["run", "n"], &[("CI", "true")]);
        assert_eq!(code, Some(0), "{v}: {r:#}");
        ids.push(env_id(&r, "n"));
    }
    assert_ne!(ids[0], ids[1]);
    assert_eq!(ids[0], ids[2]);
}

#[cfg(unix)]
#[test]
fn cancelled_first_install_is_rebuilt() {
    use std::os::unix::process::ExitStatusExt;
    use std::time::{Duration, Instant};
    // An empty store makes pnpm download Node, so the install is still going when zox is stopped.
    let (dir, store) = (
        lone(&node_task("n", IS7, NODE_VERSION)),
        TempDir::new().unwrap(),
    );
    let store = store.path().to_str().unwrap();
    let mut child = zox(dir.path(), &["run", "n"])
        .env("pnpm_config_store_dir", store)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let package = || {
        std::fs::read_dir(dir.path().join(common::CACHE).join("projects"))
            .ok()?
            .next()?
            .ok()
            .map(|e| {
                e.path()
                    .join("envs")
                    .join(zox::ir::slug("n"))
                    .join("package.json")
            })
            .filter(|p| p.is_file())
    };
    while package().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "no install began"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    common::kill(child.id() as i32, libc::SIGINT);
    let status = common::wait(&mut child, zox::proc::GRACE + Duration::from_secs(10));
    assert_eq!(status.signal(), Some(libc::SIGINT));
    assert!(
        !env_dir(dir.path(), "n").join("zox-manifest.json").exists(),
        "the install finished before the stop"
    );
    std::fs::remove_dir_all(dir.path().join(".zox/logs")).unwrap();
    let (code, r) = run(
        dir.path(),
        &["run", "n"],
        &[("pnpm_config_store_dir", store)],
    );
    assert_eq!(code, Some(0), "{r:#}");
}

#[test]
fn overrides_do_not_change_install() {
    let toml = node_task("lc", r#""markdown-link-check@3.15.0""#, NODE_VERSION);
    let (a, b) = (lone(&toml), lone(&toml));
    let (code, plain) = run(a.path(), &["run", "lc"], &[]);
    assert_eq!(code, Some(0), "{plain:#}");
    let overrides = [
        ("pnpm_config_resolution_mode", "highest"),
        ("PNPM_CONFIG_RUNTIME", "false"),
        ("NODE_ENV", "production"),
        ("pnpm_config_node_linker", "hoisted"),
        ("pnpm_config_lockfile", "false"),
        ("npm_config_production", "true"),
        ("pnpm_config_enable_global_virtual_store", "true"),
        ("pnpm_config_virtual_store_dir", "vstore"),
        ("PNPM_CONFIG_MODULES_DIR", "mods"),
        ("pnpm_config_virtual_store_type", "global"),
        ("pnpm_config_virtual_store_only", "true"),
        ("pnpm_config_enable_modules_dir", "false"),
    ];
    let (code, overridden) = run(b.path(), &["run", "lc"], &overrides);
    assert_eq!(code, Some(0), "{overridden:#}");
    assert_eq!(env_id(&plain, "lc"), env_id(&overridden, "lc"));
    // pnpm's global config.yaml, which the workspace file must outrank.
    let (c, home) = (lone(&toml), TempDir::new().unwrap());
    std::fs::write(
        home.path().join("config.yaml"),
        "enableGlobalVirtualStore: true\nvirtualStoreType: global\nvirtualStoreDir: vstore\n",
    )
    .unwrap();
    let home = home.path().to_str().unwrap();
    let (code, global) = run(c.path(), &["run", "lc"], &[("PNPM_CONFIG_HOME", home)]);
    assert_eq!(code, Some(0), "{global:#}");
    assert_eq!(env_id(&plain, "lc"), env_id(&global, "lc"));
}

#[test]
fn node_only_selection_needs_no_uv() {
    let dir = lone(&node_task("n", IS7, NODE_VERSION));
    let (code, r) = run(
        dir.path(),
        &["run", "n"],
        &[("ZOX_UV_BIN", "zox-test-no-such-uv")],
    );
    assert_eq!(code, Some(0), "{r:#}");
    env_id(&r, "n");
}

#[test]
fn missing_pnpm_is_exit_2() {
    let dir = lone(&node_task("n", IS7, NODE_VERSION));
    let o = zox(dir.path(), &["run", "n"])
        .env("ZOX_PNPM_BIN", "zox-test-no-such-pnpm")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("pnpm not found"), "{err}");
}

#[test]
fn mixed_graph_runs_in_order() {
    let node = node_task(
        "n",
        IS7,
        r#"[["node", "-e", "require('fs').appendFileSync('order.txt', 'node' + String.fromCharCode(10))"]]"#,
    );
    let dir = lone(&format!(
        "{node}\
         [tasks.py]\ndepends_on = [\"n\"]\n\
         commands = [[\"python\", \"-c\", \"open('order.txt', 'ab').write(b'python' + bytes([10]))\"]]\n\
         [tasks.h]\nruntime = \"host\"\ndepends_on = [\"py\"]\n\
         commands = [[\"uv\", \"run\", \"--no-project\", \"--\", \"python\", \"-c\", \
         \"open('order.txt', 'ab').write(b'host' + bytes([10]))\"]]\n"
    ));
    let (code, r) = run(dir.path(), &["run", "h"], &[]);
    assert_eq!(code, Some(0), "{r:#}");
    let order = std::fs::read_to_string(dir.path().join("order.txt")).unwrap();
    assert_eq!(order, "node\npython\nhost\n");
    env_id(&r, "n");
}

#[test]
fn two_node_tasks_share_a_cold_store() {
    let store = TempDir::new().unwrap();
    let dir = lone(&format!(
        "{}{}",
        node_task("a", IS7, NODE_VERSION),
        node_task("b", IS7, NODE_VERSION)
    ));
    let (code, r) = run(
        dir.path(),
        &["run", "--parallel", "2", "a", "b"],
        &[("pnpm_config_store_dir", store.path().to_str().unwrap())],
    );
    assert_eq!(code, Some(0), "{r:#}");
    assert_eq!(env_id(&r, "a"), env_id(&r, "b"));
}

#[cfg(unix)]
#[test]
fn pnpm_installs_take_turns() {
    // Two pnpm installs at once can collide in pnpm's store (on Windows, linking the Node
    // binary both use), so a run installs one task at a time. This fake fails if they overlap.
    use std::os::unix::fs::PermissionsExt;
    let fake = TempDir::new().unwrap();
    let bin = fake.path().join("pnpm");
    let script = r#"#!/bin/sh
[ "$1" = --version ] && { echo 12.30.1; exit 0; }
mkdir "$ZOX_TEST_BUSY" || { echo "another install is running"; exit 1; }
sleep 1
mkdir -p node_modules/.pnpm/x@1.0.0 node_modules/.bin
rmdir "$ZOX_TEST_BUSY"
"#;
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let commands = r#"[["sh", "-c", "true"]]"#;
    let dir = lone(&format!(
        "{}{}",
        node_task("a", IS7, commands),
        node_task("b", IS7, commands)
    ));
    let busy = fake.path().join("busy");
    let (code, r) = run(
        dir.path(),
        &["run", "--parallel", "2", "a", "b"],
        &[
            ("ZOX_PNPM_BIN", bin.to_str().unwrap()),
            ("ZOX_TEST_BUSY", busy.to_str().unwrap()),
        ],
    );
    assert_eq!(code, Some(0), "{r:#}");
}

#[test]
fn node_matrix_builds_one_env_per_version() {
    let toml = node_task("m", IS7, NODE_VERSION).replace(
        "node = \"24.24.0\"",
        "node = \"{matrix.node}\"\nmatrix = { node = [\"22.21.0\", \"24.24.0\"] }",
    );
    let dir = lone(&toml);
    let o = zox(dir.path(), &["run", "m"]).output().unwrap();
    assert_eq!(code(&o), Some(0));
    let r = common::report(dir.path());
    let mut ids = vec![];
    for v in ["22.21.0", "24.24.0"] {
        let id = format!("m[node={v}]");
        ids.push(env_id(&r, &id));
        // The task's own Node ran, not the host's.
        let log = std::fs::read_to_string(entry(&r, &id)["log"].as_str().unwrap()).unwrap();
        assert!(log.contains(&format!("v{v}")), "{id}: {log}");
    }
    assert_ne!(ids[0], ids[1]);
    let o = zox(
        dir.path(),
        &["graph", "--format", "json", "-m", "node=22.21.0"],
    )
    .output()
    .unwrap();
    assert_eq!(code(&o), Some(0));
    let g: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(g["tasks"].as_object().unwrap().len(), 1, "{g:#}");
}

#[test]
fn node_task_in_cache_path_with_space() {
    // A tool's bin, a shim (a .cmd file on Windows) under the spaced path, not only `node`.
    let (dir, cache) = (
        lone(&node_task(
            "n",
            r#""markdownlint-cli2@0.25.0""#,
            r#"[["markdownlint-cli2", "README.md"]]"#,
        )),
        TempDir::new().unwrap(),
    );
    std::fs::write(dir.path().join("README.md"), "# T\n").unwrap();
    let spaced = cache.path().join("cache with space");
    let (code, r) = run(
        dir.path(),
        &["run", "n"],
        &[("ZOX_CACHE_DIR", spaced.to_str().unwrap())],
    );
    assert_eq!(code, Some(0), "{r:#}");
    env_id(&r, "n");
}

#[test]
fn failed_install_reports_and_recovers() {
    let dir = lone(&node_task("n", r#""is-number@999.0.0""#, NODE_VERSION));
    let o = zox(dir.path(), &["run", "n"]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    let r = common::report(dir.path());
    let t = entry(&r, "n");
    assert!(t["exit_code"].is_i64(), "{r:#}");
    let log = std::fs::read_to_string(t["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("is-number"), "{log}");
    std::fs::remove_dir_all(dir.path().join(".zox/logs")).unwrap();
    let toml = node_task("n", IS7, NODE_VERSION);
    std::fs::write(dir.path().join("zox.toml"), toml).unwrap();
    let (code, r) = run(dir.path(), &["run", "n"], &[]);
    assert_eq!(code, Some(0), "{r:#}");
}

#[test]
fn runtime_change_rebuilds_env() {
    let python = "[tasks.t]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n";
    let dir = lone(python);
    for (toml, runtime) in [
        (python, "python"),
        (&node_task("t", IS7, NODE_VERSION), "node"),
        (python, "python"),
    ] {
        std::fs::write(dir.path().join("zox.toml"), toml).unwrap();
        let (code, r) = run(dir.path(), &["run", "t"], &[]);
        assert_eq!(code, Some(0), "{toml}: {r:#}");
        env_id(&r, "t");
        let m = manifest(dir.path(), "t");
        // uv's manifest records no runtime.
        assert_eq!(m.get("runtime").is_some(), runtime == "node", "{m:#}");
    }
}
