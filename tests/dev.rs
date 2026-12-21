//! `zox dev`: the dev environment it builds, the answers it keeps, and what it refuses.

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

mod common;

use common::{command, project};

const DEV: &str = "[project.optional-dependencies]\na = []\nb = []\n\n\
                   [tool.zox.dev]\nextras = [\"{opt.flavor}\"]\n\
                   options.flavor = { choices = [\"a\", \"b\"], default = \"a\" }\n";

/// The `demo` project with two empty extras, a `[dev]` table that picks one, and `extra`
/// appended; locked when `lock`.
fn dev_project(extra: &str, lock: bool) -> TempDir {
    let dir = project(&format!("{DEV}{extra}"));
    if lock {
        let ok = Command::new("uv")
            .args(["lock", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(ok.success());
    }
    dir
}

/// `zox ARGS` in `dir`, with no terminal on stdin and none of the host's uv choices. A binary
/// copied just before stays open for writing in any child another test forked meanwhile, until
/// that child execs, and Linux will not run it until then: so a busy binary is tried again.
fn zox_in(bin: &Path, dir: &Path, args: &[&str]) -> Output {
    for _ in 0..100 {
        let out = command(bin)
            .args(args)
            .current_dir(dir)
            .env_remove("UV_PROJECT_ENVIRONMENT")
            .env_remove("UV_PYTHON")
            .output();
        match out {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            out => return out.unwrap(),
        }
    }
    panic!("{} stayed busy for 2 s", bin.display())
}

fn zox(dir: &Path, args: &[&str]) -> Output {
    zox_in(Path::new(env!("CARGO_BIN_EXE_zox")), dir, args)
}

fn code(o: &Output) -> Option<i32> {
    o.status.code()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn saved(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(".zox/dev.toml")).unwrap()
}

#[test]
fn ask_after_an_option_flag_still_needs_a_terminal() {
    let dir = dev_project("", false);
    // zox dev checks that uv.lock exists before it looks for a terminal.
    std::fs::write(dir.path().join("uv.lock"), "").unwrap();
    let o = zox(dir.path(), &["dev", "--flavor", "b", "--ask"]);
    assert_eq!(code(&o), Some(2), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("--ask needs a terminal"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn dev_needs_pyproject() {
    let dir = common::lone("[tasks.t]\ncommands = [[\"true\"]]\n");
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(2), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("zox dev needs pyproject.toml"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn dev_help_lists_dev_options() {
    let dir = dev_project("", false);
    let o = zox(dir.path(), &["dev", "--help"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.contains("--flavor") && out.contains("--ask"), "{out}");
}

#[test]
fn dev_refuses_a_dev_task_family() {
    let dir = dev_project("[tool.zox.tasks.dev]\ncommands = [[\"echo\"]]\n", false);
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("zox run dev"), "{}", stderr(&o));
}

#[test]
fn dev_refuses_a_dev_set() {
    let toml = "[tool.zox.tasks.lint]\ncommands = [[\"ruff\"]]\n\
                [tool.zox.tasks.dev]\ntasks = [\"lint\"]\n";
    let dir = dev_project(toml, false);
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(2), "{}", stderr(&o));
    assert!(
        stderr(&o).contains(
            "this project has a set named dev, which `zox dev` shadows; run it with `zox run dev`"
        ),
        "{}",
        stderr(&o)
    );
}

#[test]
fn dev_refuses_to_rebuild_its_own_env() {
    let dir = dev_project("", false);
    let bin = dir.path().join(".venv").join(zox::sys::VENV_BIN);
    std::fs::create_dir_all(&bin).unwrap();
    let copy = bin.join(format!("zox{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_zox"), &copy).unwrap();
    let o = zox_in(&copy, dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("uvx zox dev"), "{}", stderr(&o));
    let names = |d: &Path| -> Vec<String> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    assert_eq!(names(&dir.path().join(".venv")), [zox::sys::VENV_BIN]);
    assert_eq!(names(&bin).len(), 1);
}

#[test]
fn a_task_follows_a_dev_answer() {
    let dir = dev_project(
        "[tool.zox.tasks.t]\n\
         options.flavor = { choices = [\"a\", \"b\"], default = [{ dev = \"flavor\" }, \"a\"] }\n\
         commands = [[\"echo\", \"{opt.flavor}\"]]\n",
        false,
    );
    std::fs::create_dir_all(dir.path().join(".zox")).unwrap();
    std::fs::write(
        dir.path().join(".zox/dev.toml"),
        "[options]\nflavor = \"b\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("uv.lock"), "").unwrap();
    let o = zox(dir.path(), &["graph", "t"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    let g: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let opt = &g["tasks"]["t"]["options"]["flavor"];
    assert_eq!(opt["value"], "b", "{g}");
    assert_eq!(opt["source"], "dev:flavor", "{g}");
}

const PREFIX: &str =
    "commands = [[\"python\", \"-c\", \"import sys; open('prefix', 'w').write(sys.prefix)\"]]\n";

#[test]
fn dev_builds_the_env_runs_commands_and_saves_answers() {
    let dir = dev_project(PREFIX, true);
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    let prefix = std::fs::read_to_string(dir.path().join("prefix")).unwrap();
    assert_eq!(
        zox::sys::real_path(Path::new(&prefix)).unwrap(),
        zox::sys::real_path(&dir.path().join(".venv")).unwrap()
    );
    assert!(
        saved(dir.path()).contains("flavor = \"a\""),
        "{}",
        saved(dir.path())
    );
    assert!(stdout(&o).starts_with("Built .venv"), "{}", stdout(&o));
}

#[test]
fn dev_reuses_saved_answers_and_a_flag_changes_one() {
    let dir = dev_project("", true);
    assert_eq!(code(&zox(dir.path(), &["dev"])), Some(0));
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("Using saved answers: flavor=a"),
        "{}",
        stderr(&o)
    );
    let o = zox(dir.path(), &["dev", "--flavor", "b"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert!(
        saved(dir.path()).contains("flavor = \"b\""),
        "{}",
        saved(dir.path())
    );
}

/// `X.Y` of the Python uv finds, and `[dev]` lines that build with it.
fn found_python() -> (String, String) {
    let find = Command::new("uv")
        .args(["python", "find"])
        .output()
        .unwrap();
    assert!(find.status.success());
    let python = String::from_utf8(find.stdout).unwrap();
    let version = Command::new(python.trim())
        .args(["-c", "import sys; print('%d.%d' % sys.version_info[:2])"])
        .output()
        .unwrap();
    let xy = String::from_utf8(version.stdout)
        .unwrap()
        .trim()
        .to_string();
    let lines = format!("python = \"{{opt.py}}\"\noptions.py = {{ default = \"{xy}\" }}\n");
    (xy, lines)
}

#[test]
fn dev_path_leaves_the_python_pin_alone() {
    let (_, lines) = found_python();
    let dir = dev_project(&lines, true);
    let o = zox(dir.path(), &["dev", "--path", "other"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert!(!dir.path().join(".python-version").exists());
    assert!(!stderr(&o).contains("Pinned"), "{}", stderr(&o));
}

#[test]
fn dev_builds_with_the_shells_uv_python_when_dev_sets_none() {
    let dir = dev_project("", true);
    let o = command(env!("CARGO_BIN_EXE_zox"))
        .arg("dev")
        .current_dir(dir.path())
        .env_remove("UV_PROJECT_ENVIRONMENT")
        .env("UV_PYTHON", "3.0")
        .env("UV_PYTHON_DOWNLOADS", "never")
        .output()
        .unwrap();
    // uv got the shell's choice, which no Python meets, as a plain `uv sync` would.
    assert_eq!(code(&o), Some(1), "{}", stderr(&o));
}

#[test]
fn dev_pins_the_chosen_python() {
    let (xy, lines) = found_python();
    let dir = dev_project(&lines, true);
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".python-version")).unwrap(),
        format!("{xy}\n")
    );
    assert!(
        stderr(&o).contains(&format!("Pinned Python {xy}")),
        "{}",
        stderr(&o)
    );
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert!(!stderr(&o).contains("Pinned"), "{}", stderr(&o));
}

#[test]
fn dev_command_failure_exits_1_and_keeps_answers() {
    let dir = dev_project(
        "commands = [[\"python\", \"-c\", \"raise SystemExit(3)\"]]\n",
        true,
    );
    let o = zox(dir.path(), &["dev"]);
    assert_eq!(code(&o), Some(1), "{}", stderr(&o));
    assert!(
        saved(dir.path()).contains("flavor"),
        "{}",
        saved(dir.path())
    );
    assert!(stderr(&o).contains("exit code 3"), "{}", stderr(&o));
}

#[test]
fn dev_path_builds_elsewhere() {
    let dir = dev_project("", true);
    let o = zox(dir.path(), &["dev", "--path", "other"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert!(dir.path().join("other").join("pyvenv.cfg").is_file());
    assert!(!dir.path().join(".venv").exists());
}
