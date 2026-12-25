use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;
use zox::ir::TaskGraph;

const SPEC_EXAMPLE: &str = include_str!("fixtures/spec-example.toml");

fn project(pyproject: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("pyproject.toml"), pyproject).unwrap();
    std::fs::write(dir.path().join("uv.lock"), "").unwrap();
    dir
}

fn zox(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zox"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    assert!(
        o.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout.clone()).unwrap()
}

const SLICE: [&str; 6] = ["graph", "test", "-m", "python=3.12", "-m", "django=4.2"];

#[test]
fn graph_json_is_the_selected_plan() {
    let dir = project(SPEC_EXAMPLE);
    let g: TaskGraph = serde_json::from_str(&stdout(&zox(dir.path(), &SLICE))).unwrap();
    let ids: Vec<&str> = g.tasks.keys().map(|s| s.as_str()).collect();
    assert_eq!(
        ids,
        [
            "lint",
            "test[django=4.2,python=3.12,resolution=highest]",
            "test[django=4.2,python=3.12,resolution=lowest-direct]",
        ]
    );
}

#[test]
fn graph_splices_posargs() {
    let dir = project(SPEC_EXAMPLE);
    let out = stdout(&zox(
        dir.path(),
        &[
            "graph",
            "test[django=4.2,python=3.12,resolution=highest]",
            "--",
            "-k",
            "x",
        ],
    ));
    let g: TaskGraph = serde_json::from_str(&out).unwrap();
    let t = &g.tasks["test[django=4.2,python=3.12,resolution=highest]"];
    assert_eq!(t.commands[0].argv, ["pytest", "-n", "{cpus}", "-k", "x"]);
}

#[test]
fn graph_from_subdirectory() {
    let dir = project(SPEC_EXAMPLE);
    let sub = dir.path().join("src/pkg");
    std::fs::create_dir_all(&sub).unwrap();
    let from_sub = stdout(&zox(&sub, &SLICE));
    assert!(from_sub.contains("\"lint\""), "{from_sub}");
    assert_eq!(from_sub, stdout(&zox(dir.path(), &SLICE)));
}

#[test]
fn graph_dot_has_edges() {
    let dir = project(SPEC_EXAMPLE);
    let mut args = SLICE.to_vec();
    args.splice(1..1, ["--format", "dot"]);
    let out = stdout(&zox(dir.path(), &args));
    assert!(out.starts_with("digraph zox {\n"), "{out}");
    assert!(out.contains("\"lint\";\n"), "{out}");
    assert!(
        out.contains("\"lint\" -> \"test[django=4.2,python=3.12,resolution=highest]\";"),
        "{out}"
    );
    assert!(out.trim_end().ends_with('}'), "{out}");
}

#[test]
fn config_error_exits_2() {
    let dir = project("[tool.zox.tasks.lint]\nfoo = 1\n");
    let o = zox(dir.path(), &["graph"]);
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.starts_with("zox: error:") && err.contains("foo"),
        "{err}"
    );
}

#[test]
fn unknown_target_exits_2() {
    let dir = project(SPEC_EXAMPLE);
    let o = zox(dir.path(), &["graph", "nope"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("nope"));
}

#[test]
fn no_project_exits_2() {
    let dir = TempDir::new().unwrap();
    let o = zox(dir.path(), &["list"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("[tool.zox]"));
}

#[test]
fn list_marks_defaults() {
    let dir = project(SPEC_EXAMPLE);
    let out = stdout(&zox(dir.path(), &["list"]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.first(), Some(&"lint (default)"));
    assert!(lines.contains(&"docs"));
    assert!(lines.contains(&"test[django=4.2,python=3.12,resolution=highest] (default)"));
    assert_eq!(lines.len(), 17);
}

#[test]
fn dot_ids_are_not_rust_escaped() {
    let dir = project("[tool.zox.tasks.\"a\u{200b}b\"]\ncommands = [[\"x\"]]\n");
    let out = stdout(&zox(dir.path(), &["graph", "--format", "dot"]));
    assert!(out.contains("  \"a\u{200b}b\";\n"), "{out}");
}

#[test]
fn closed_stdout_is_not_a_crash() {
    let dir = project(SPEC_EXAMPLE);
    let all: [&[&str]; 6] = [
        &["list"],
        &["graph"],
        &["graph", "--format", "dot"],
        &["--help"],
        &["run", "--help"],
        &["dev", "--help"],
    ];
    for args in all {
        let mut child = Command::new(env!("CARGO_BIN_EXE_zox"))
            .args(args)
            .current_dir(dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // `zox list | head -1` once head has exited: every write gets EPIPE.
        drop(child.stdout.take());
        let o = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {stderr}");
        assert!(stderr.is_empty(), "{args:?}: {stderr}");
    }
}

#[test]
fn missing_lockfile_fails_only_plans_that_need_it() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("pyproject.toml"),
        "[tool.zox.tasks.lint]\nenv_mode = \"resolved\"\npackages = [\"ruff\"]\n\
         [tool.zox.tasks.test]\ndefault = false\ngroups = [\"test\"]\n\
         [dependency-groups]\ntest = []\n",
    )
    .unwrap();
    assert_eq!(zox(dir.path(), &["list"]).status.code(), Some(0));
    assert_eq!(zox(dir.path(), &["graph", "lint"]).status.code(), Some(0));
    let o = zox(dir.path(), &["graph", "test"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("uv lock"));
}

#[test]
fn an_undefined_group_stops_the_plan_before_any_task() {
    let dir = project(
        "[tool.zox.tasks.first]\nruntime = \"host\"\ncommands = [[\"echo\", \"first ran\"]]\n\
         [tool.zox.tasks.test]\ngroups = [\"tset\"]\ncommands = [[\"python\", \"-V\"]]\n",
    );
    for args in [["graph"], ["run"]] {
        let o = zox(dir.path(), &args);
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(o.stdout.is_empty(), "{args:?}");
        assert!(
            stderr.contains("zox: error: task test installs group \"tset\""),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn graph_posargs_skip_prerequisites() {
    let dir = project(
        "[tool.zox.tasks.lint]\ncommands = [[\"ruff\", \"{posargs}\"]]\n\
         [tool.zox.tasks.test]\ndepends_on = [\"lint\"]\ncommands = [[\"pytest\", \"{posargs}\"]]\n",
    );
    let out = stdout(&zox(dir.path(), &["graph", "test", "--", "-k", "x"]));
    let g: TaskGraph = serde_json::from_str(&out).unwrap();
    assert_eq!(g.tasks["lint"].commands[0].argv, ["ruff"]);
    assert_eq!(g.tasks["test"].commands[0].argv, ["pytest", "-k", "x"]);
}

const OPTIONS: &str = r#"
[tool.zox.tasks.lint]
options.check = { type = "flag", default = { env = "CI" }, help = "Check only" }
commands = [["ruff", "format", { add = ["--check"], when = { opt.check = true } }]]

[tool.zox.tasks.test]
matrix = { python = ["3.11", "3.12"] }
depends_on = ["lint"]
options.device = { choices = ["cpu", "cu126"], default = "cpu" }
commands = [["pytest", "{posargs}"]]
"#;

fn graph(dir: &Path, args: &[&str]) -> TaskGraph {
    let mut all = vec!["graph"];
    all.extend(args);
    serde_json::from_str(&stdout(&zox(dir, &all))).unwrap()
}

fn json(g: &TaskGraph) -> String {
    serde_json::to_string(g).unwrap()
}

fn option(g: &TaskGraph, id: &str, name: &str) -> (String, String) {
    let o = &g.tasks[id].options[name];
    (o.value.clone(), o.source.clone())
}

fn fails(o: &Output, needles: &[&str]) {
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    for n in needles {
        assert!(err.contains(n), "{n:?} not in {err}");
    }
}

#[test]
fn options_follow_their_target() {
    let dir = project(OPTIONS);
    let g = graph(dir.path(), &["test", "lint", "--check", "--", "-k", "x"]);
    assert_eq!(option(&g, "lint", "check"), ("true".into(), "cli".into()));
    assert_eq!(
        g.tasks["lint"].commands[0].argv,
        ["ruff", "format", "--check"]
    );
    for py in ["3.11", "3.12"] {
        let argv = &g.tasks[&format!("test[python={py}]")].commands[0].argv;
        assert!(argv.ends_with(&["-k".into(), "x".into()]), "{argv:?}");
    }
}

#[test]
fn value_option_forms() {
    let dir = project(OPTIONS);
    let spaced = graph(dir.path(), &["test", "--device", "cu126"]);
    assert_eq!(
        option(&spaced, "test[python=3.11]", "device"),
        ("cu126".into(), "cli".into())
    );
    assert_eq!(
        json(&spaced),
        json(&graph(dir.path(), &["test", "--device=cu126"]))
    );
    let g = graph(dir.path(), &["lint", "--no-check"]);
    assert_eq!(option(&g, "lint", "check"), ("false".into(), "cli".into()));
    fails(
        &zox(dir.path(), &["graph", "test", "--device"]),
        &["--device needs a value; write --device=VALUE"],
    );
    fails(
        &zox(
            dir.path(),
            &["graph", "test", "--device", "-m", "python=3.12"],
        ),
        &["--device needs a value"],
    );
}

#[test]
fn zox_flag_after_target_is_rejected_with_hint() {
    let dir = project(OPTIONS);
    fails(
        &zox(dir.path(), &["run", "test", "--parallel", "2"]),
        &["has no option --parallel", "before the first target"],
    );
}

#[test]
fn unknown_option_exits_2() {
    let dir = project(OPTIONS);
    fails(
        &zox(dir.path(), &["graph", "lint", "--chek"]),
        &["--chek", "zox run lint --help"],
    );
}

#[test]
fn matrix_filter_after_target() {
    let dir = project(OPTIONS);
    let after = graph(dir.path(), &["test", "-m", "python=3.12"]);
    assert!(after.tasks.contains_key("test[python=3.12]"));
    assert!(!after.tasks.contains_key("test[python=3.11]"));
    assert_eq!(
        json(&after),
        json(&graph(dir.path(), &["-m", "python=3.12", "test"]))
    );
    assert_eq!(
        json(&after),
        json(&graph(dir.path(), &["test", "-mpython=3.12"]))
    );
}

#[test]
fn task_help() {
    let dir = project(OPTIONS);
    let help = "lint options:\n  --[no-]check  Check only [default: env CI]\n";
    assert_eq!(stdout(&zox(dir.path(), &["run", "lint", "--help"])), help);
    assert_eq!(stdout(&zox(dir.path(), &["run", "lint", "-h"])), help);
    let o = zox(dir.path(), &["graph", "test[python=3.11]", "--help"]);
    assert_eq!(
        stdout(&o),
        "test options:\n  --device <cpu|cu126> [default: cpu]\n"
    );
    let bare = project("[tool.zox.tasks.t]\ncommands = [[\"x\"]]\n");
    assert_eq!(
        stdout(&zox(bare.path(), &["run", "t", "--help"])),
        "t takes no options\n"
    );
}

#[test]
fn graph_format_goes_before_targets() {
    let dir = project(OPTIONS);
    stdout(&zox(dir.path(), &["graph", "--format", "dot", "lint"]));
    fails(
        &zox(dir.path(), &["graph", "lint", "--format", "dot"]),
        &["has no option --format", "before the first target"],
    );
}

#[test]
fn only_the_first_double_dash_splits() {
    let dir = project(OPTIONS);
    let g = graph(dir.path(), &["test", "--", "a", "--", "b"]);
    let argv = &g.tasks["test[python=3.11]"].commands[0].argv;
    assert!(
        argv.ends_with(&["a".into(), "--".into(), "b".into()]),
        "{argv:?}"
    );
}

#[test]
fn list_takes_no_posargs() {
    let dir = project(OPTIONS);
    fails(
        &zox(dir.path(), &["list", "--", "x"]),
        &["takes no arguments after"],
    );
}

#[test]
fn list_shows_options() {
    let dir = project(OPTIONS);
    let out = stdout(&zox(dir.path(), &["list"]));
    let lines: Vec<&str> = out.lines().collect();
    let i = lines.iter().position(|l| *l == "lint (default)").unwrap();
    assert_eq!(lines[i + 1], "  --[no-]check  Check only [default: env CI]");
    let t = lines
        .iter()
        .position(|l| l.starts_with("test[python=3.11]"))
        .unwrap();
    assert_eq!(lines[t + 1], "  --device <cpu|cu126> [default: cpu]");
    assert!(lines[t + 2].starts_with("test[python=3.12]"), "{out}");
}

#[test]
fn option_before_its_target_gets_the_grammar_hint() {
    let dir = project(OPTIONS);
    for args in [
        &["run", "--check", "lint"][..],
        &["--check", "lint"],
        &["graph", "--check"],
    ] {
        let o = zox(dir.path(), args);
        fails(&o, &["--check", "task options go after their target"]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!err.contains("-- --check"), "{args:?}: {err}");
    }
}

#[test]
fn single_dash_after_a_target_points_at_double_dash() {
    let dir = project(OPTIONS);
    fails(
        &zox(dir.path(), &["graph", "test", "-k", "foo"]),
        &[
            "has no option -k",
            "arguments for the commands go after `--`",
        ],
    );
}

#[test]
fn graph_json_starts_with_its_version() {
    let dir = project(SPEC_EXAMPLE);
    let out = stdout(&zox(dir.path(), &["graph", "--format", "json"]));
    assert!(out.starts_with("{\n  \"version\": 3,\n"), "{out}");
}

const COMPLETED: &str = r#"
[tasks.test]
matrix = { python = ["3.12", "3.13"] }
options.workers = { type = "int", default = 4, help = "pytest-xdist workers" }
options.slow = { type = "flag" }
commands = [["pytest"]]

[tasks.docs]
options.device = { choices = ["cpu", "cu126"], default = "cpu" }
commands = [["sphinx-build"]]
"#;

/// What zox offers for the last of `words`, typed after `zox`, sent with the index of the current
/// word as the bash and zsh scripts send them.
fn completions(cwd: &Path, words: &[&str]) -> Vec<String> {
    let o = Command::new(env!("CARGO_BIN_EXE_zox"))
        .args(["--", "zox"])
        .args(words)
        .env("ZOX_COMPLETE", "bash")
        .env("_CLAP_COMPLETE_INDEX", words.len().to_string())
        .env("_CLAP_IFS", "\n")
        .current_dir(cwd)
        .output()
        .unwrap();
    stdout(&o).lines().map(String::from).collect()
}

#[test]
fn tab_completes_families_options_and_matrix_values() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("zox.toml"), COMPLETED).unwrap();
    let offered = |words: &[&str]| completions(dir.path(), words);
    assert_eq!(offered(&["te"]), ["test"]);
    assert_eq!(offered(&["run", "d"]), ["docs"]);
    assert_eq!(offered(&["run", "test", "--w"]), ["--workers"]);
    // After a target, zox's own flags would be an error.
    assert_eq!(
        offered(&["run", "test", "--"]),
        ["--workers", "--slow", "--no-slow", "--help"]
    );
    // After `--`, the words are the tasks' arguments.
    assert_eq!(offered(&["run", "test", "--", "te"]), [""; 0]);
    assert_eq!(offered(&["run", "test", "--no"]), ["--no-slow"]);
    // A task ID as zsh and fish send it, and as bash does, split at the `=`.
    assert_eq!(offered(&["run", "test[python=3.12]", "--s"]), ["--slow"]);
    assert_eq!(
        offered(&["run", "test[python", "=", "3.12]", "--s"]),
        ["--slow"]
    );
    assert_eq!(offered(&["run", "test", "docs", "--d"]), ["--device"]);
    assert_eq!(offered(&["run", "docs", "--device", "cu"]), ["cu126"]);
    assert_eq!(
        offered(&["graph", "-m", "py"]),
        ["python=3.12", "python=3.13"]
    );
    assert_eq!(offered(&["run", "-m", "python=3.13"]), ["python=3.13"]);
    // bash's words for `-m python=3.1` and `-m python=`, split at the `=`.
    assert_eq!(offered(&["-m", "python", "=", "3.1"]), ["3.12", "3.13"]);
    assert_eq!(offered(&["-m", "python", ""]), ["3.12", "3.13"]);
    let all = offered(&[""]);
    assert!(
        all.contains(&"test".into()) && all.contains(&"run".into()),
        "{all:?}"
    );
    // fish sends no index: the current word is the last, and each option comes with its help.
    let fish = Command::new(env!("CARGO_BIN_EXE_zox"))
        .args(["--", "zox", "run", "test", "--w"])
        .env("ZOX_COMPLETE", "fish")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(stdout(&fish), "--workers\tpytest-xdist workers\n");
    // Outside a project there is nothing to offer, and no error.
    assert_eq!(completions(&std::env::temp_dir(), &["run", "te"]), [""; 0]);
}

const SETS: &str = r#"
[tool.zox.tasks.lint]
options.fix = { type = "flag", help = "fix what it can" }
commands = [["ruff"]]

[tool.zox.tasks.test]
commands = [["pytest"]]

[tool.zox.tasks.check]
tasks = ["lint", "test"]

[tool.zox.tasks.fix]
tasks = [{ task = "lint", options = { fix = true } }]

[tool.zox.tasks.docs]
tasks = [{ task = "test", when = { env.ZOX_SETS_DOCS = true } }]
"#;

#[test]
fn help_after_a_set_lists_each_members_options() {
    let dir = project(SETS);
    let out = stdout(&zox(dir.path(), &["run", "check", "--help"]));
    assert!(
        out.starts_with("lint options:\n  --[no-]fix  fix what it can\n"),
        "{out}"
    );
    assert!(out.ends_with("test takes no options\n"), "{out}");
}

#[test]
fn list_shows_sets_among_tasks() {
    let dir = project(SETS);
    let out = stdout(&zox(dir.path(), &["list"]));
    let lines: Vec<&str> = out.lines().filter(|l| !l.starts_with(' ')).collect();
    assert_eq!(
        lines,
        [
            "lint (default)",
            "test (default)",
            "check (set): lint, test",
            "fix (set): lint --fix",
            "docs (set): nothing on this host"
        ]
    );
    let with = Command::new(env!("CARGO_BIN_EXE_zox"))
        .arg("list")
        .env("ZOX_SETS_DOCS", "1")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(stdout(&with).contains("docs (set): test\n"));
}

#[test]
fn graph_of_a_set_is_its_members_plan() {
    let dir = project(SETS);
    assert_eq!(
        stdout(&zox(dir.path(), &["graph", "check"])),
        stdout(&zox(dir.path(), &["graph", "lint", "test"]))
    );
}

#[test]
fn tab_completes_sets_and_their_options() {
    let dir = project(SETS);
    let offered = |words: &[&str]| completions(dir.path(), words);
    assert_eq!(offered(&["ch"]), ["check"]);
    assert_eq!(
        offered(&["run", "check", "--"]),
        ["--fix", "--no-fix", "--help"]
    );
}

#[test]
fn list_says_nothing_for_a_nested_set_with_nothing_on_this_host() {
    let dir = project(&format!(
        "{SETS}\n[tool.zox.tasks.wrap]\ntasks = [\"docs\"]\n"
    ));
    let out = stdout(&zox(dir.path(), &["list"]));
    assert!(out.contains("wrap (set): nothing on this host\n"), "{out}");
}
