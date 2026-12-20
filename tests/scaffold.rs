//! `zox init` and `zox add`: the tasks they write, and the files they leave alone.

mod common;

use common::command;
use std::path::Path;
use std::process::Output;
use tempfile::TempDir;

/// What `uv python list --only-downloads --output-format json` prints, cut down.
#[allow(dead_code)] // Only the Unix tests fake uv.
const UV_PYTHONS: &str = include_str!("fixtures/uv-pythons.json");

const SAMPLE: &str = r#"[project]
name = "demo"
version = "1.0"
requires-python = ">=3.12"

[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"

[dependency-groups]
lint = ["ruff"]
dev = [{include-group = "lint"}, "mypy", "pytest"]
"#;

/// What `zox init` adds to SAMPLE's pyproject.toml.
#[allow(dead_code)]
const WRITTEN: &str = r#"
[tool.zox.tasks.lint]
groups = ["lint"]
commands = [["ruff", "check", "."]]

[tool.zox.tasks.type]
package = "editable"
groups = ["dev"]
commands = [["mypy", "."]]

[tool.zox.tasks.test]
package = "wheel"
groups = ["dev"]
matrix = { python = ["3.12", "3.13", "3.14"] }
commands = [["pytest", "{posargs}"]]
"#;

fn zox(dir: &Path, args: &[&str], uv: Option<&Path>) -> Output {
    let mut c = command(env!("CARGO_BIN_EXE_zox"));
    c.args(args).current_dir(dir);
    if let Some(uv) = uv {
        c.env("ZOX_UV_BIN", uv);
    }
    c.output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap()
}

/// A uv that prints `json` for any command, in `dir`.
#[cfg(unix)]
fn fake_uv(dir: &Path, json: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let list = dir.join("pythons.json");
    std::fs::write(&list, json).unwrap();
    let uv = dir.join("uv");
    std::fs::write(&uv, format!("#!/bin/sh\ncat '{}'\n", list.display())).unwrap();
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
    uv
}

/// A project with `pyproject` and an empty uv.lock, which is all `zox graph` reads of it.
fn locked(pyproject: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("pyproject.toml"), pyproject).unwrap();
    std::fs::write(dir.path().join("uv.lock"), "").unwrap();
    dir
}

/// SAMPLE, with a `src/` layout.
fn sample() -> TempDir {
    let dir = locked(SAMPLE);
    std::fs::create_dir_all(dir.path().join("src/demo")).unwrap();
    std::fs::write(dir.path().join("src/demo/__init__.py"), "").unwrap();
    dir
}

/// The table `zox init` wrote for `task`, as text.
#[allow(dead_code)]
fn table(text: &str, task: &str) -> String {
    let header = format!("[tool.zox.tasks.{task}]");
    let found = text
        .split("\n\n")
        .find(|t| t.trim_start().starts_with(&header));
    found
        .unwrap_or_else(|| panic!("no {header} in {text}"))
        .to_string()
}

/// Runs `zox init` with the fake uv in `dir` and returns pyproject.toml.
#[cfg(unix)]
fn init(dir: &Path) -> String {
    let bin = TempDir::new().unwrap();
    let o = zox(dir, &["init"], Some(&fake_uv(bin.path(), UV_PYTHONS)));
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    read(dir, "pyproject.toml")
}

#[cfg(unix)]
#[test]
fn init_writes_tasks_for_the_tools_in_dependency_groups() {
    let dir = sample();
    let text = init(dir.path());
    assert_eq!(text, format!("{SAMPLE}{WRITTEN}"));
    toml10::from_str::<toml10::Table>(&text).unwrap();
    let o = zox(dir.path(), &["graph"], None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

#[cfg(unix)]
#[test]
fn init_zox_toml_writes_a_zox_toml() {
    let dir = sample();
    let bin = TempDir::new().unwrap();
    let uv = fake_uv(bin.path(), UV_PYTHONS);
    let o = zox(dir.path(), &["init", "--zox-toml"], Some(&uv));
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), SAMPLE);
    let written = read(dir.path(), "zox.toml");
    assert_eq!(written, WRITTEN[1..].replace("[tool.zox.", "["));
    toml10::from_str::<toml10::Table>(&written).unwrap();
    assert!(stdout(&o).contains("zox.toml"), "{}", stdout(&o));
}

#[cfg(unix)]
#[test]
fn init_uses_uv_run_groups_for_type_and_test() {
    let groups = "[project]\nname = \"demo\"\nversion = \"1.0\"\n\n[dependency-groups]\n\
                  type = [\"mypy\"]\ntest = [\"pytest\", {include-group = \"type\"}]\n\
                  docs = [\"mkdocs\"]\n\n[tool.uv]\n";
    let dir = locked(&format!("{groups}default-groups = [\"test\", \"type\"]\n"));
    let text = init(dir.path());
    for task in ["type", "test"] {
        let t = table(&text, task);
        assert!(t.contains("\ngroups = [\"test\", \"type\"]\n"), "{t}");
    }
    let dir = locked(&format!("{groups}default-groups = \"all\"\n"));
    let text = init(dir.path());
    for task in ["type", "test"] {
        let t = table(&text, task);
        assert!(
            t.contains("\ngroups = [\"type\", \"test\", \"docs\"]\n"),
            "{t}"
        );
    }
}

#[cfg(unix)]
#[test]
fn init_writes_bare_mypy_when_files_is_set() {
    let dir = locked(&format!("{SAMPLE}\n[tool.mypy]\nfiles = [\"src\"]\n"));
    let t = table(&init(dir.path()), "type");
    assert!(t.ends_with("\ncommands = [[\"mypy\"]]"), "{t}");
}

#[cfg(unix)]
#[test]
fn init_test_package_follows_layout_and_build_system() {
    let package = |dir: &TempDir| {
        let t = table(&init(dir.path()), "test");
        t.lines()
            .find(|l| l.starts_with("package"))
            .unwrap()
            .to_string()
    };
    let no_build = SAMPLE.replace(
        "[build-system]\nrequires = [\"hatchling\"]\nbuild-backend = \"hatchling.build\"\n\n",
        "",
    );
    let dir = locked(&no_build);
    std::fs::create_dir(dir.path().join("src")).unwrap();
    assert_eq!(package(&dir), "package = \"editable\"");
    assert_eq!(package(&locked(SAMPLE)), "package = \"editable\"");
    assert_eq!(package(&sample()), "package = \"wheel\"");
}

#[cfg(unix)]
#[test]
fn init_reads_legacy_dev_dependencies() {
    let dir = locked(
        "[project]\nname = \"demo\"\nversion = \"1.0\"\n\n[tool.uv]\ndev-dependencies = [\"pytest\"]\n",
    );
    let t = table(&init(dir.path()), "test");
    assert!(t.contains("\ngroups = [\"dev\"]\n"), "{t}");
}

#[cfg(unix)]
#[test]
fn init_writes_one_python_without_a_matrix() {
    let dir = locked(&SAMPLE.replace(">=3.12", ">=3.14"));
    let t = table(&init(dir.path()), "test");
    assert!(
        t.contains("\npython = \"3.14\"\n") && !t.contains("matrix"),
        "{t}"
    );
}

#[test]
fn init_survives_a_failing_uv() {
    let bin = TempDir::new().unwrap();
    #[cfg_attr(windows, allow(unused_mut))]
    let mut uvs = vec![bin.path().join("no-such-uv")];
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let failing = bin.path().join("uv");
        std::fs::write(&failing, "#!/bin/sh\necho broken >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
        uvs.push(failing);
    }
    for uv in uvs {
        let dir = sample();
        let o = zox(dir.path(), &["init"], Some(&uv));
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        let t = table(&read(dir.path(), "pyproject.toml"), "test");
        assert!(!t.contains("python"), "{t}");
        assert!(stdout(&o).contains("no Python setting"), "{}", stdout(&o));
    }
}

#[test]
fn init_refuses_a_configured_project() {
    let configured = format!("{SAMPLE}\n[tool.zox.tasks.x]\ncommands = [[\"x\"]]\n");
    let dir = locked(&configured);
    let o = zox(dir.path(), &["init"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("zox add"), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), configured);

    let dir = sample();
    std::fs::write(dir.path().join("zox.toml"), "").unwrap();
    let o = zox(dir.path(), &["init"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("zox.toml"), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), SAMPLE);
    assert_eq!(read(dir.path(), "zox.toml"), "");
}

#[test]
fn init_refuses_under_a_nearer_zox_toml() {
    let dir = sample();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("zox.toml"), "").unwrap();
    let o = zox(&sub, &["init"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("zox.toml"), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), SAMPLE);
    assert_eq!(read(&sub, "zox.toml"), "");
}

#[test]
fn init_refuses_with_no_known_tools() {
    let text = "[project]\nname = \"demo\"\nversion = \"1.0\"\n\n[dependency-groups]\ndev = [\"requests\"]\n";
    let dir = locked(text);
    let o = zox(dir.path(), &["init"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("zox add"), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), text);
}

#[test]
fn init_needs_a_pyproject() {
    let dir = TempDir::new().unwrap();
    let o = zox(dir.path(), &["init"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("uv init"), "{}", stderr(&o));
}

#[cfg(unix)]
#[test]
fn init_without_uv_lock_says_to_lock() {
    let bin = TempDir::new().unwrap();
    let uv = fake_uv(bin.path(), UV_PYTHONS);
    let dir = sample();
    let o = zox(dir.path(), &["init"], Some(&uv));
    assert!(!stdout(&o).contains("uv lock"), "{}", stdout(&o));
    let dir = sample();
    std::fs::remove_file(dir.path().join("uv.lock")).unwrap();
    let o = zox(dir.path(), &["init"], Some(&uv));
    assert!(stdout(&o).contains("run `uv lock`"), "{}", stdout(&o));
}

#[test]
fn no_config_error_suggests_init() {
    let dir = locked(SAMPLE);
    let o = zox(dir.path(), &["list"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("zox init"), "{}", stderr(&o));
    let dir = TempDir::new().unwrap();
    let o = zox(dir.path(), &["list"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(!stderr(&o).contains("zox init"), "{}", stderr(&o));
}

#[test]
fn families_named_init_still_run_with_zox_run() {
    let dir = common::lone(
        "[tasks.init]\nruntime = \"host\"\ncommands = [[\"x\"]]\n\n\
         [tasks.add]\nruntime = \"host\"\ncommands = [[\"y\"]]\n",
    );
    for name in ["init", "add"] {
        let o = zox(dir.path(), &["graph", name], None);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        assert!(
            stdout(&o).contains(&format!("\"{name}\"")),
            "{}",
            stdout(&o)
        );
    }
}

/// Provisions and runs what init wrote, with the real uv: the groups and install it chose must
/// give mypy and pytest the project's dependencies.
#[test]
fn init_output_runs_with_uv() {
    let dir = locked(
        r#"[project]
name = "demo"
version = "1.0"
requires-python = ">=3.12,<3.13"
dependencies = ["typing-extensions"]

[dependency-groups]
dev = ["pytest", "mypy"]

[tool.mypy]
files = ["tests"]

[tool.pytest.ini_options]
testpaths = ["tests"]
"#,
    );
    std::fs::create_dir(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("tests/test_x.py"),
        "import typing_extensions\n\n\ndef test_x() -> None:\n    assert typing_extensions\n",
    )
    .unwrap();
    std::fs::remove_file(dir.path().join("uv.lock")).unwrap();
    let lock = std::process::Command::new("uv")
        .arg("lock")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(lock.status.success(), "{}", stderr(&lock));
    let o = zox(dir.path(), &["init"], None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let t = table(&read(dir.path(), "pyproject.toml"), "test");
    assert!(t.contains("\npython = \"3.12\"\n"), "{t}");
    let o = zox(dir.path(), &["run", "type", "test"], None);
    assert_eq!(o.status.code(), Some(0), "{}{}", stdout(&o), stderr(&o));
    let r = common::report(dir.path());
    for id in ["type", "test"] {
        let t = r["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id);
        assert_eq!(t.unwrap()["outcome"], "passed", "{r:#}");
    }
}
