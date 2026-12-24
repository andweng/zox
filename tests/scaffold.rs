//! `zox init` and `zox add`: the tasks they write, and the files they leave alone.

mod common;

use common::command;
use std::path::Path;
use std::process::Output;
use tempfile::TempDir;

/// What `uv python list --only-downloads --output-format json` prints, cut down.
#[allow(dead_code)] // Only the Unix tests fake uv.
const UV_PYTHONS: &str = include_str!("fixtures/uv-pythons.json");

/// The how-to's sample project.
const SAMPLE: &str = include_str!("../docs/examples/other/init/pyproject.toml");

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
        .trim()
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
fn families_named_like_a_command_still_run_with_zox_run() {
    let dir = common::lone(
        "[tasks.init]\nruntime = \"host\"\ncommands = [[\"x\"]]\n\n\
         [tasks.add]\nruntime = \"host\"\ncommands = [[\"y\"]]\n\n\
         [tasks.ci]\nruntime = \"host\"\ncommands = [[\"z\"]]\n",
    );
    for name in ["init", "add", "ci"] {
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

/// `zox add ARGS` in `dir`, with `PATH` set to `path` when given.
fn add(dir: &Path, args: &[&str], path: Option<&Path>) -> Output {
    let mut c = command(env!("CARGO_BIN_EXE_zox"));
    c.arg("add").args(args).current_dir(dir);
    if let Some(path) = path {
        c.env("PATH", path);
    }
    c.output().unwrap()
}

/// `common::PYPROJECT` with `groups` as its `[dependency-groups]`.
fn grouped(groups: &str) -> String {
    format!("{}\n[dependency-groups]\n{groups}", common::PYPROJECT)
}

/// Runs `zox add ARGS` in `dir`, which must succeed, and returns pyproject.toml.
fn added(dir: &Path, args: &[&str]) -> String {
    let o = add(dir, args, None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    read(dir, "pyproject.toml")
}

#[test]
fn add_writes_a_host_task_into_a_new_tool_zox_section() {
    let dir = locked(common::PYPROJECT);
    let empty = TempDir::new().unwrap();
    let o = add(
        dir.path(),
        &["docs", "--", "mkdocs", "build"],
        Some(empty.path()),
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = read(dir.path(), "pyproject.toml");
    let task =
        "\n[tool.zox.tasks.docs]\nruntime = \"host\"\ncommands = [[\"mkdocs\", \"build\"]]\n";
    assert_eq!(text, format!("{}{task}", common::PYPROJECT));
    assert!(
        stderr(&o).contains("zox: warning:") && stderr(&o).contains("mkdocs"),
        "{}",
        stderr(&o)
    );
    assert!(stdout(&o).contains("runtime"), "{}", stdout(&o));
    toml10::from_str::<toml10::Table>(&text).unwrap();
}

#[test]
fn add_uses_the_group_named_like_the_task() {
    let dir = locked(&grouped("docs = [\"mkdocs-material\"]\n"));
    let text = added(dir.path(), &["docs", "--", "mkdocs", "build"]);
    let task = "[tool.zox.tasks.docs]\npackage = \"editable\"\ngroups = [\"docs\"]\ncommands = [[\"mkdocs\", \"build\"]]\n";
    assert!(text.ends_with(task), "{text}");
}

#[test]
fn add_matches_a_known_tool_through_python_dash_m() {
    let dir = common::project("[dependency-groups]\ndev = [\"pytest\"]\n");
    let t = table(
        &added(dir.path(), &["t", "--", "python", "-m", "pytest"]),
        "t",
    );
    assert_eq!(
        t,
        "[tool.zox.tasks.t]\npackage = \"wheel\"\ngroups = [\"dev\"]\ncommands = [[\"python\", \"-m\", \"pytest\"]]"
    );
    // Plain `python` gets what `uv run python` gets.
    let t = table(
        &added(dir.path(), &["s", "--", "python", "-c", "pass"]),
        "s",
    );
    assert!(
        t.contains("\npackage = \"editable\"\ngroups = [\"dev\"]\n"),
        "{t}"
    );
}

#[test]
fn add_prefers_a_group_named_like_the_task_for_a_known_tool() {
    let dir = locked(&grouped(
        "dev = [\"pytest\"]\nbench = [\"pytest\", \"pytest-benchmark\"]\n",
    ));
    let t = table(
        &added(dir.path(), &["bench", "--", "pytest", "benchmarks"]),
        "bench",
    );
    assert!(t.contains("\ngroups = [\"bench\"]\n"), "{t}");
}

#[test]
fn add_matches_a_listed_package() {
    let dir = locked(&grouped("tools = [\"mkdocs\"]\n"));
    let t = table(
        &added(dir.path(), &["site", "--", "mkdocs", "build"]),
        "site",
    );
    assert!(
        t.contains("\npackage = \"editable\"\ngroups = [\"tools\"]\n"),
        "{t}"
    );
}

#[test]
fn add_finds_a_program_in_the_projects_venv() {
    let dir = locked(&grouped("dev = [\"sphinx\"]\n"));
    let (bin, exe) = match cfg!(windows) {
        true => (".venv/Scripts", "sphinx-build.exe"),
        false => (".venv/bin", "sphinx-build"),
    };
    std::fs::create_dir_all(dir.path().join(bin)).unwrap();
    let exe = dir.path().join(bin).join(exe);
    std::fs::write(&exe, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let t = table(
        &added(dir.path(), &["html", "--", "sphinx-build", "docs", "out"]),
        "html",
    );
    assert!(
        t.contains("\npackage = \"editable\"\ngroups = [\"dev\"]\n"),
        "{t}"
    );
    assert!(!t.contains("runtime"), "{t}");
}

#[test]
fn add_keeps_braces_literal() {
    let dir = locked(common::PYPROJECT);
    let t = table(
        &added(
            dir.path(),
            &["f", "--", "find", ".", "-exec", "rm", "{}", "+"],
        ),
        "f",
    );
    assert!(
        t.ends_with("\ncommands = [[\"find\", \".\", \"-exec\", \"rm\", \"{{}}\", \"+\"]]"),
        "{t}"
    );
    let t = table(&added(dir.path(), &["t", "--", "pytest", "{posargs}"]), "t");
    assert!(
        t.ends_with("\ncommands = [[\"pytest\", \"{posargs}\"]]"),
        "{t}"
    );
    let o = zox(dir.path(), &["graph", "f"], None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

#[test]
fn add_drops_a_leading_uv_run() {
    let dir = locked(&grouped("dev = [\"pytest\"]\n"));
    let o = add(dir.path(), &["t", "--", "uv", "run", "pytest"], None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stdout(&o).contains("`uv run`"), "{}", stdout(&o));
    let text = read(dir.path(), "pyproject.toml");
    assert!(
        table(&text, "t").ends_with("\ncommands = [[\"pytest\"]]"),
        "{text}"
    );
    let o = add(
        dir.path(),
        &["u", "--", "uv", "run", "--group", "x", "pytest"],
        None,
    );
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), text);
}

#[test]
fn add_quotes_a_name_that_is_not_a_bare_key() {
    let dir = locked(common::PYPROJECT);
    let text = added(dir.path(), &["docs.build", "--", "x"]);
    assert!(
        text.contains("\n[tool.zox.tasks.\"docs.build\"]\n"),
        "{text}"
    );
    let o = zox(dir.path(), &["list"], None);
    assert!(stdout(&o).contains("docs.build"), "{}", stdout(&o));
}

#[test]
fn add_refuses_a_duplicate_and_zox_wheel() {
    let dir = common::project("[tool.zox.tasks.t]\ncommands = [[\"x\"]]\n");
    let before = read(dir.path(), "pyproject.toml");
    for name in ["t", "zox-wheel", "a,b"] {
        let o = add(dir.path(), &[name, "--", "x"], None);
        assert_eq!(o.status.code(), Some(2), "{name}: {}", stderr(&o));
        assert_eq!(read(dir.path(), "pyproject.toml"), before, "{name}");
    }
    let o = add(dir.path(), &["t", "--", "x"], None);
    assert!(stderr(&o).contains("pyproject.toml"), "{}", stderr(&o));
}

#[test]
fn add_refuses_an_existing_set() {
    let text = format!(
        "{}\n[tool.zox.tasks.lint]\ncommands = [[\"ruff\"]]\n\
         [tool.zox.tasks.check]\ntasks = [\"lint\"]\n",
        common::PYPROJECT
    );
    let dir = locked(&text);
    let o = add(dir.path(), &["check", "--", "echo", "hi"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("pyproject.toml already has a set check"),
        "{}",
        stderr(&o)
    );
    assert_eq!(read(dir.path(), "pyproject.toml"), text);
}

#[test]
fn add_allows_a_command_name() {
    let dir = locked(common::PYPROJECT);
    let o = add(dir.path(), &["init", "--", "x"], None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(
        stdout(&o).contains("only as `zox run init`"),
        "{}",
        stdout(&o)
    );
}

#[test]
fn add_from_a_subdirectory_says_where_commands_run() {
    let dir = locked(common::PYPROJECT);
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let o = add(&sub, &["t", "--", "x"], None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let root = common::as_cwd(dir.path());
    assert!(
        stdout(&o).contains(&format!("project root, {}", root.display())),
        "{}",
        stdout(&o)
    );
    assert!(read(dir.path(), "pyproject.toml").contains("[tool.zox.tasks.t]"));
}

#[test]
fn add_writes_zox_toml_without_a_pyproject() {
    let dir = TempDir::new().unwrap();
    let empty = TempDir::new().unwrap();
    let o = add(dir.path(), &["t", "--", "x"], Some(empty.path()));
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        read(dir.path(), "zox.toml"),
        "[tasks.t]\nruntime = \"host\"\ncommands = [[\"x\"]]\n"
    );
}

#[test]
fn add_extends_an_empty_zox_toml() {
    let dir = locked(common::PYPROJECT);
    std::fs::write(dir.path().join("zox.toml"), "").unwrap();
    let o = add(dir.path(), &["t", "--", "x"], None);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), common::PYPROJECT);
    assert!(read(dir.path(), "zox.toml").starts_with("[tasks.t]\n"));
}

#[test]
fn add_needs_a_command() {
    let dir = locked(common::PYPROJECT);
    for args in [&["t"][..], &["t", "--"], &["t", "--", "uv", "run"]] {
        let o = add(dir.path(), args, None);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("zox add NAME -- COMMAND"),
            "{}",
            stderr(&o)
        );
    }
    assert_eq!(read(dir.path(), "pyproject.toml"), common::PYPROJECT);
}

#[test]
fn add_refuses_an_inline_tasks_table() {
    let text = format!(
        "{}\n[tool.zox]\ntasks = {{ a = {{ commands = [[\"x\"]] }} }}\n",
        common::PYPROJECT
    );
    let dir = locked(&text);
    let o = add(dir.path(), &["t", "--", "x"], None);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("by hand"), "{}", stderr(&o));
    assert_eq!(read(dir.path(), "pyproject.toml"), text);
}

/// The how-to's sample project: what `zox init` prints for it and writes, in both forms.
#[cfg(unix)]
#[test]
fn init_writes_the_how_to_example() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    let doc =
        |f: &str| std::fs::read_to_string(docs.join(f)).unwrap_or_else(|e| panic!("docs/{f}: {e}"));
    let bin = TempDir::new().unwrap();
    let uv = fake_uv(bin.path(), UV_PYTHONS);
    let run = |args: &[&str]| {
        let dir = sample();
        let o = zox(dir.path(), args, Some(&uv));
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        (dir, stdout(&o))
    };
    let (dir, out) = run(&["init"]);
    assert_eq!(
        out,
        doc("snippets/output/init.txt"),
        "update docs/snippets/output/init.txt"
    );
    assert_eq!(
        read(dir.path(), "pyproject.toml"),
        format!("{SAMPLE}\n{}", doc("examples/pyproject/init.toml")),
        "update docs/examples/init.toml, then bless the pyproject form"
    );
    let (dir, _) = run(&["init", "--zox-toml"]);
    assert_eq!(
        read(dir.path(), "zox.toml"),
        doc("examples/init.toml"),
        "update docs/examples/init.toml"
    );
}
