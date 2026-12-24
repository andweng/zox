//! `zox ci`: the pipelines it writes, and the files it leaves alone.

mod common;

use common::command;
use std::path::Path;
use std::process::Output;
use tempfile::TempDir;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const WORKFLOW: &str = ".github/workflows/zox.yml";
const PIPELINE: &str = ".gitlab-ci.yml";
/// One host task, whose tool every job has.
const PLAIN: &str = "[tasks.v]\nruntime = \"host\"\ncommands = [[\"uvx\", \"--version\"]]\n";
/// Host tasks that start every kind of program.
const TOOLS: &str = r#"[tasks.a]
runtime = "host"
commands = [["npx", "a"], ["uvx", "b"], ["./c.sh"], ["uv", "run", "d"], ["x\n- y"]]

[tasks.b]
runtime = "host"
commands = [["cargo", "e"], ["npx", "f"], ['tools\g.exe']]
"#;

fn zox(dir: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_zox"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn code(o: &Output) -> Option<i32> {
    o.status.code()
}

/// What zox printed, with every path's separators as `/`.
fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).replace('\\', "/")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).replace('\\', "/")
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap()
}

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn github_writes_the_workflow() {
    let dir = common::lone(PLAIN);
    let o = zox(dir.path(), &["ci", "github"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert_eq!(
        read(dir.path(), WORKFLOW),
        format!(
            r#"name: zox
on:
  push:
    branches: [main, master]
  pull_request:

permissions:
  contents: read

jobs:
  zox:
    runs-on: ubuntu-latest
    env:
      FORCE_COLOR: "1"
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          persist-credentials: false
      - uses: astral-sh/setup-uv@36300bab3f61b84e19f32b6bd26b7897f3c7e951 # v10.4.2
      - run: exec uvx zox@{VERSION}
"#
        )
    );
    assert_eq!(
        stdout(&o),
        "Wrote .github/workflows/zox.yml. It runs `zox` on every pull request and every push to \
         main or master.\n\
         Commit the file, push it, and open a pull request to try it.\n"
    );
}

#[test]
fn gitlab_writes_the_pipeline() {
    let dir = common::lone(PLAIN);
    let o = zox(dir.path(), &["ci", "gitlab"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert_eq!(
        read(dir.path(), PIPELINE),
        format!(
            r#"workflow:
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH

zox:
  image: ghcr.io/astral-sh/uv:trixie-slim
  variables:
    FORCE_COLOR: "1"
  before_script:
    - apt-get update -qq && apt-get install -qq -y --no-install-recommends git ca-certificates
  script:
    - uvx zox@{VERSION}
  artifacts:
    when: always
    paths:
      - .zox/logs/*/report.json
    reports:
      junit: .zox/logs/*/junit.xml
"#
        )
    );
    assert_eq!(
        stdout(&o),
        "Wrote .gitlab-ci.yml. It runs `zox` on every merge request and every push to the default \
         branch.\n\
         Commit the file, push it, and open a merge request to try it.\n"
    );
}

#[test]
fn host_tools_are_named() {
    let dir = common::lone(TOOLS);
    let o = zox(dir.path(), &["ci", "github"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    let yaml = read(dir.path(), WORKFLOW);
    let comment =
        "      # Install the tools your host tasks run here: npx, cargo\n      - run: exec";
    assert!(yaml.contains(comment), "{yaml}");
    assert_eq!(yaml, zox::ci::github(&tools(&["npx", "cargo"])));
    assert!(
        stdout(&o).contains(
            "\nYour host tasks run npx and cargo; if the runner doesn't have them, install them \
             where the comment says.\n"
        ),
        "{}",
        stdout(&o)
    );
    let o = zox(dir.path(), &["ci", "gitlab"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    let yaml = read(dir.path(), PIPELINE);
    let comment = "  before_script:\n    \
                   # Install the tools your host tasks run here, too: npx, cargo\n    - apt-get";
    assert!(yaml.contains(comment), "{yaml}");
    let one = common::lone("[tasks.n]\nruntime = \"host\"\ncommands = [[\"npx\", \"a\"]]\n");
    let o = zox(one.path(), &["ci", "gitlab"]);
    assert!(
        stdout(&o).contains(
            "\nYour host tasks run npx; if the job's image doesn't have it, install it where the \
             comment says.\n"
        ),
        "{}",
        stdout(&o)
    );
}

/// The default tasks are the ones the job will run: on Linux with `CI` set, wherever this runs.
#[test]
fn the_plan_is_the_jobs() {
    let task = |name: &str, when: &str| {
        format!(
            "[tasks.{name}]\nruntime = \"host\"\ndefault = {{ {when} }}\n\
             commands = [[\"{name}-tool\"]]\n"
        )
    };
    let ci = |toml: &str, host: &str| {
        let dir = common::lone(toml);
        let o = command(env!("CARGO_BIN_EXE_zox"))
            .args(["ci", host])
            .env_remove("CI")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITLAB_CI")
            .current_dir(dir.path())
            .output()
            .unwrap();
        (o, dir)
    };
    let all = [
        task("ci", "env.CI = true"),
        task("local", "env.CI = false"),
        task("github", "env.GITHUB_ACTIONS = \"true\""),
        task("gitlab", "env.GITLAB_CI = \"true\""),
        task("linux", "host.os = \"linux\""),
        task("mac", "host.os = \"macos\""),
    ]
    .concat();
    for host in ["github", "gitlab"] {
        let (o, _dir) = ci(&all, host);
        assert_eq!(code(&o), Some(0), "{}", stderr(&o));
        let says = format!("Your host tasks run ci-tool, {host}-tool and linux-tool;");
        assert!(stdout(&o).contains(&says), "{}", stdout(&o));
    }
    let (o, dir) = ci(&task("mac", "host.os = \"macos\""), "github");
    assert_eq!(code(&o), Some(2));
    assert!(
        stderr(&o).contains("on Linux with `CI` set: no task has default = true"),
        "{}",
        stderr(&o)
    );
    assert!(!dir.path().join(".github").exists());
}

#[test]
fn an_existing_workflow_is_left_alone() {
    let dir = common::lone(PLAIN);
    std::fs::create_dir_all(dir.path().join(".github/workflows")).unwrap();
    std::fs::write(dir.path().join(WORKFLOW), "mine").unwrap();
    let o = zox(dir.path(), &["ci", "github"]);
    assert_eq!(code(&o), Some(2));
    let err = stderr(&o);
    assert!(
        err.contains(".github/workflows/zox.yml already exists"),
        "{err}"
    );
    assert_eq!(read(dir.path(), WORKFLOW), "mine");
}

#[test]
fn an_existing_gitlab_pipeline_gets_the_job_printed() {
    let dir = common::lone(TOOLS);
    std::fs::write(dir.path().join(PIPELINE), "mine").unwrap();
    let o = zox(dir.path(), &["ci", "gitlab"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert_eq!(read(dir.path(), PIPELINE), "mine");
    let job = String::from_utf8_lossy(&o.stdout);
    assert_eq!(job, zox::ci::gitlab_job(&tools(&["npx", "cargo"])));
    assert!(job.starts_with("zox:\n  image:"), "{job}");
    let err = stderr(&o);
    for line in [
        ".gitlab-ci.yml already exists, so zox left it alone. Add this job to it.\n",
        "If your pipeline sets its own `stages`, give the job one of them with `stage:`.",
        "If your jobs have `rules:` of their own to run for merge requests, give it the same ones.",
        "Your host tasks run npx and cargo;",
    ] {
        assert!(err.contains(line), "{line}\n{err}");
    }
}

#[test]
fn a_subfolder_writes_at_the_root() {
    let dir = common::lone(PLAIN);
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let o = zox(&dir.path().join("src"), &["ci", "github"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert!(dir.path().join(WORKFLOW).is_file());
    let out = stdout(&o);
    assert!(
        out.starts_with("Wrote ../.github/workflows/zox.yml. "),
        "{out}"
    );
}

#[test]
fn a_project_below_the_repository_is_refused() {
    let repo = TempDir::new().unwrap();
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    let project = repo.path().join("pkg");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("zox.toml"), PLAIN).unwrap();
    for (host, file) in [("github", ".github"), ("gitlab", PIPELINE)] {
        let o = zox(&project, &["ci", host]);
        assert_eq!(code(&o), Some(2));
        assert!(
            stderr(&o).contains("https://zox.sh/how-to/ci/"),
            "{}",
            stderr(&o)
        );
        assert!(!project.join(file).exists() && !repo.path().join(file).exists());
    }
    // A worktree or submodule has a `.git` file.
    std::fs::write(project.join(".git"), "gitdir: x\n").unwrap();
    let o = zox(&project, &["ci", "github"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
}

#[test]
fn without_a_lock_the_file_is_still_written() {
    let dir = common::project(
        "[tool.zox.tasks.t]\npackage = \"editable\"\ncommands = [[\"python\", \"-V\"]]\n",
    );
    let o = zox(dir.path(), &["ci", "github"]);
    assert_eq!(code(&o), Some(0), "{}", stderr(&o));
    assert!(dir.path().join(WORKFLOW).is_file());
    assert!(
        stdout(&o).contains(zox::scaffold::LOCK_NOTE),
        "{}",
        stdout(&o)
    );
    std::fs::write(dir.path().join("uv.lock"), "").unwrap();
    let o = zox(dir.path(), &["ci", "gitlab"]);
    assert!(!stdout(&o).contains("uv.lock"), "{}", stdout(&o));
}

#[test]
fn a_plan_that_fails_writes_nothing() {
    for (toml, says) in [
        (None, "no zox.toml"),
        (Some("[tasks.a]\ncommands = 1\n"), "commands"),
        (
            Some(
                "[tasks.a]\nruntime = \"host\"\ndefault = { env.ZOX_CI_NEVER_SET = true }\n\
                 commands = [[\"x\"]]\n",
            ),
            "no task has default = true",
        ),
        // It installs the project, which has no pyproject.toml.
        (
            Some("[tasks.a]\npackage = \"editable\"\ncommands = [[\"x\"]]\n"),
            "pyproject.toml",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        if let Some(toml) = toml {
            std::fs::write(dir.path().join("zox.toml"), toml).unwrap();
        }
        for host in ["github", "gitlab"] {
            let o = zox(dir.path(), &["ci", host]);
            assert_eq!(code(&o), Some(2), "{toml:?}");
            assert!(stderr(&o).contains(says), "{toml:?}: {}", stderr(&o));
        }
        assert!(!dir.path().join(".github").exists(), "{toml:?}");
        assert!(!dir.path().join(PIPELINE).exists(), "{toml:?}");
    }
}

#[test]
fn ci_alone_points_to_zox_run_ci() {
    let dir = common::lone(&format!("{PLAIN}[tasks.ci]\ntasks = [\"v\"]\n"));
    for args in [&["ci"][..], &["ci", "--", "x"]] {
        let o = zox(dir.path(), args);
        assert_eq!(code(&o), Some(2));
        for hint in ["`zox ci github`", "`zox ci gitlab`", "`zox run ci`"] {
            assert!(stderr(&o).contains(hint), "{}", stderr(&o));
        }
    }
    let o = zox(dir.path(), &["graph", "ci"]);
    assert!(stdout(&o).contains("\"v\""), "{}", stderr(&o));
    let o = zox(dir.path(), &["ci", "github", "--", "x"]);
    assert_eq!(code(&o), Some(2));
    assert!(!dir.path().join(WORKFLOW).exists());
}

/// A YAML parser reads both files as they are meant.
#[test]
fn both_files_are_yaml() {
    let dir = TempDir::new().unwrap();
    let names = tools(&["npx", "cargo"]);
    std::fs::write(dir.path().join("a.yml"), zox::ci::github(&names)).unwrap();
    std::fs::write(dir.path().join("b.yml"), zox::ci::gitlab(&names)).unwrap();
    let script = "import sys, yaml
a, b = (yaml.safe_load(open(f)) for f in ('a.yml', 'b.yml'))
run = 'uvx zox@' + sys.argv[1]
assert a['jobs']['zox']['steps'][-1] == {'run': 'exec ' + run}, a
assert len(a['jobs']['zox']['steps']) == 3, a
assert b['zox']['script'] == [run], b
assert len(b['zox']['before_script']) == 1, b
assert len(b['workflow']['rules']) == 2, b
";
    let o = command("uv")
        .args(["run", "--no-project", "--with", "pyyaml==6.0.3"])
        .args(["python", "-c", script, VERSION])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
}
