//! `zox run` end to end, against the real `uv`.

use serde_json::Value;
#[cfg(unix)]
use std::collections::BTreeSet;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

mod common;
#[cfg(unix)]
use common::reports;
use common::{LOGS, PYPROJECT, as_cwd, cache_entry, command, project, report};

fn zox(dir: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_zox"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

#[test]
fn builds_live_in_the_cache_not_the_project() {
    let dir = project(
        "[tool.zox.tasks.t]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import os; print('tmp=' + os.environ['ZOX_TMPDIR'])\"]]\n",
    );
    let o = zox(dir.path(), &["run", "t"]);
    assert_eq!(code(&o), Some(0));
    let mut kept: Vec<String> = std::fs::read_dir(dir.path().join(".zox"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    kept.sort();
    assert_eq!(kept, [".gitignore", "locks", "logs", "tree.lock"]);
    // The entry records the resolved root: macOS's temp dir is behind a symlink.
    let real = zox::sys::real_path(dir.path()).unwrap();
    let entry = cache_entry(&real);
    assert_eq!(
        std::fs::read_to_string(entry.join("project")).unwrap(),
        real.to_str().unwrap()
    );
    let slug = zox::ir::slug("t");
    let python = if cfg!(windows) {
        "python.exe"
    } else {
        "python"
    };
    let bin = entry.join("envs").join(&slug).join(zox::sys::VENV_BIN);
    assert!(bin.join(python).exists());
    assert_eq!(
        std::fs::read_dir(entry.join("manifests")).unwrap().count(),
        1
    );
    let r = report(dir.path());
    let tmp = cache_entry(&as_cwd(dir.path())).join("tmp").join(&slug);
    assert!(
        log(&r, "t").contains(&format!("tmp={}", tmp.display())),
        "{}",
        log(&r, "t")
    );
}

#[test]
fn tmp_is_the_tasks_temp_directory() {
    let dir = project(
        "[tool.zox.tasks.t]\nenv = { A = \"{tmp}/a\" }\n\
         commands = [{ argv = [\"python\", \"-c\", \"import os, sys; print(sys.argv[1:], os.environ['A'], os.environ['B'])\", \"--dir={tmp}\", \"{{tmp}}\", \"{posargs}\"], env = { B = \"{tmp}\" } }]\n",
    );
    // An argument after `--` is never expanded.
    let o = zox(dir.path(), &["run", "t", "--", "{tmp}"]);
    assert_eq!(code(&o), Some(0));
    let r = report(dir.path());
    let entry = cache_entry(&as_cwd(dir.path()));
    let tmp = entry.join("tmp").join(zox::ir::slug("t"));
    let tmp = tmp.display().to_string();
    // As Python shows a string, where a backslash is doubled.
    let shown = tmp.replace('\\', "\\\\");
    let want = format!("['--dir={shown}', '{{tmp}}', '{{tmp}}'] {tmp}/a {tmp}");
    assert!(log(&r, "t").contains(&want), "{want}\n{}", log(&r, "t"));
    // The plan keeps the placeholder, so it doesn't differ from machine to machine.
    let g = String::from_utf8(zox(dir.path(), &["graph", "t"]).stdout).unwrap();
    assert!(g.contains("--dir={tmp}") && !g.contains(&shown), "{g}");
}

fn code(o: &Output) -> Option<i32> {
    if o.status.code().is_none_or(|c| c == 2) {
        eprintln!("stdout: {}", String::from_utf8_lossy(&o.stdout));
        eprintln!("stderr: {}", String::from_utf8_lossy(&o.stderr));
    }
    o.status.code()
}

/// The kept manifest for `id`, after checking that its SHA-256 is its name.
fn kept(dir: &Path, id: &str) -> Vec<u8> {
    let file = cache_entry(dir).join(format!("manifests/{id}.json"));
    let bytes = std::fs::read(file).unwrap();
    assert_eq!(zox::ir::sha256_hex(&bytes), id);
    bytes
}

fn entry<'a>(r: &'a Value, id: &str) -> &'a Value {
    r["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("{id} not in {r:#}"))
}

fn outcome(r: &Value, id: &str) -> String {
    entry(r, id)["outcome"].as_str().unwrap().to_string()
}

/// Whether any file of any run under `.zox/logs` contains `needle`.
fn logs_contain(dir: &Path, needle: &str) -> bool {
    std::fs::read_dir(dir.join(".zox/logs"))
        .into_iter()
        .flatten()
        .flat_map(|run| std::fs::read_dir(run.unwrap().path()).unwrap())
        .any(|f| std::fs::read_to_string(f.unwrap().path()).is_ok_and(|s| s.contains(needle)))
}

/// Polls until `done` or panics after `limit`.
fn until(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn log(r: &Value, id: &str) -> String {
    std::fs::read_to_string(entry(r, id)["log"].as_str().unwrap()).unwrap()
}

#[test]
fn run_passes_and_writes_report() {
    let dir = project("[tool.zox.tasks.ok]\ncommands = [[\"python\", \"-c\", \"print('hi')\"]]\n");
    let o = zox(dir.path(), &["run", "ok"]);
    assert_eq!(code(&o), Some(0));
    let r = report(dir.path());
    assert_eq!(outcome(&r, "ok"), "passed");
    assert!(r["seconds"].as_f64().is_some_and(|s| s > 0.0), "{r:#}");
    assert_eq!(r.get("stop"), Some(&Value::Null));
    assert!(entry(&r, "ok")["env_id"].is_string(), "{r:#}");
    assert!(log(&r, "ok").contains("hi"));
    assert_eq!(entry(&r, "ok").get("log_error"), Some(&Value::Null));
    // The run ends with a summary that says where the report is.
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(
        stdout.contains("\nSummary:    1 passed (total "),
        "{stdout}"
    );
    // Relative to the current directory, which holds it.
    assert!(
        stdout.contains(&format!("\nReport:     {LOGS}")),
        "{stdout}"
    );
    assert!(stdout.contains("\n✓ ok        passed "), "{stdout}");
    // Each task's end stands out from its output: a glyph, then the outcome and time.
    let ok = stdout
        .lines()
        .find(|l| l.starts_with("[ok]") && l.ends_with("s)"));
    assert!(ok.is_some_and(|l| l.contains("] ✓ passed (")), "{stdout}");
    assert!(stdout.contains("report.json"), "{stdout}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".zox/.gitignore")).unwrap(),
        "*\n"
    );
}

/// The only run's `junit.xml`.
fn junit(dir: &Path) -> String {
    let logs = dir.join(".zox/logs");
    let runs = dirs_in(&logs);
    assert_eq!(runs.len(), 1, "{runs:?}");
    std::fs::read_to_string(logs.join(&runs[0]).join("junit.xml")).unwrap()
}

#[test]
fn every_run_writes_junit_beside_its_report() {
    let dir = common::lone(
        "[tasks.good]\nruntime = \"host\"\ncommands = [[\"git\", \"--version\"]]\n\
         [tasks.bad]\nruntime = \"host\"\ncommands = [[\"git\", \"no-such-command\"]]\n",
    );
    let o = zox(dir.path(), &["run", "good", "bad"]);
    assert_eq!(code(&o), Some(1));
    let xml = junit(dir.path());
    assert!(xml.contains("tests=\"2\" failures=\"1\""), "{xml}");
    assert!(xml.contains("name=\"bad\""), "{xml}");
}

#[test]
fn a_report_that_cannot_be_written_only_warns() {
    let dir = project(
        "[tool.zox.tasks.squat]\npackage = \"none\"\ncommands = [[\"python\", \"-c\", \
         \"import glob, os; os.mkdir(glob.glob('.zox/logs/*')[0] + '/junit.xml')\"]]\n",
    );
    let o = zox(dir.path(), &["run", "squat"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(code(&o), Some(0), "{err}");
    assert_eq!(
        err.matches("zox: warning: cannot write").count(),
        1,
        "{err}"
    );
    assert!(err.contains("junit.xml"), "{err}");
    assert_eq!(outcome(&report(dir.path()), "squat"), "passed");
}

/// `zox ARGS` in `dir`, with GitHub's summary file at `summary`.
fn on_github(dir: &Path, summary: &str, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_zox"))
        .args(args)
        .env("GITHUB_STEP_SUMMARY", summary)
        .current_dir(dir)
        .output()
        .unwrap()
}

const BAD: &str = "[tasks.bad]\nruntime = \"host\"\ncommands = [[\"git\", \"no-such-command\"]]\n";

#[test]
fn github_gets_a_table() {
    let dir = common::lone(BAD);
    for runs in 1..=2 {
        let o = on_github(dir.path(), "summary.md", &["run", "bad"]);
        assert_eq!(code(&o), Some(1));
        let md = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
        assert_eq!(md.matches("### ✗ zox: 1 failed (").count(), runs, "{md}");
        assert!(md.contains("| `bad` | ✗ failed (exit 1) |"), "{md}");
        assert!(
            md.contains("'no-such-command' is not a git command"),
            "{md}"
        );
    }
}

/// Prints a line whose first 64 KiB end in a secret, and fails.
const SPLIT: &str = r#"[tool.zox.tasks.t]
package = "none"
commands = [["python", "-c", """
import sys, time
print('x' * 65530 + 'hunter2secret', end='', flush=True)
time.sleep(0.3)
print('between', file=sys.stderr, flush=True)
time.sleep(0.3)
print(' tail', flush=True)
print('last')
sys.exit(1)
"""]]
"#;

/// CI hosts mask secrets a line at a time, and would miss one that zox printed as two pieces.
#[test]
fn a_line_the_log_splits_is_not_printed() {
    let dir = project(SPLIT);
    let o = zox(dir.path(), &["run", "t"]);
    assert_eq!(code(&o), Some(1));
    let out = String::from_utf8_lossy(&o.stdout);
    let note = "[t] (a line longer than 64 KiB is left out here; the task's log file has it)\n";
    let shown = format!("{note}[t] between\n[t] last\n");
    assert!(out.contains(&shown), "{out}");
    assert!(
        !out.contains("xxx") && !out.contains("[t] 2secret"),
        "{out}"
    );
    assert!(log(&report(dir.path()), "t").contains("xhunter\nbetween\n2secret tail\nlast\n"));
}

/// GitHub masks the summary the same way.
#[test]
fn the_table_leaves_out_a_line_the_log_splits() {
    let dir = project(SPLIT);
    let o = on_github(dir.path(), "summary.md", &["run", "t"]);
    assert_eq!(code(&o), Some(1));
    let md = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(md.contains("```text\nlast\n"), "{md}");
    assert!(!md.contains("secret"), "{md}");
}

#[test]
fn an_empty_step_summary_turns_the_table_off() {
    let dir = common::lone(HOST);
    let o = on_github(dir.path(), "", &["run", "v"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!((code(&o), &*err), (Some(0), ""));
}

#[test]
fn a_table_that_cannot_be_written_only_warns() {
    let dir = common::lone(HOST);
    let o = on_github(dir.path(), "no-such-dir/summary.md", &["run", "v"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(code(&o), Some(0), "{err}");
    assert_eq!(
        err.matches("zox: warning: cannot write").count(),
        1,
        "{err}"
    );
}

#[cfg(unix)] // Windows can't delete a file zox holds open.
#[test]
fn a_task_that_deletes_its_logs_still_gets_its_row() {
    let dir = common::lone(
        "[tasks.wipe]\nruntime = \"host\"\n\
         commands = [[\"sh\", \"-c\", \"rm -f .zox/logs/*/*.log; exit 3\"]]\n",
    );
    let o = on_github(dir.path(), "summary.md", &["run", "wipe"]);
    assert_eq!(code(&o), Some(1));
    let md = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(md.contains("| `wipe` | ✗ failed (exit 3) |"), "{md}");
    assert!(md.contains("`wipe`: its log can't be read."), "{md}");
}

#[test]
fn a_task_sees_the_step_summary() {
    let dir = project(
        "[tool.zox.tasks.show]\npackage = \"none\"\ncommands = [[\"python\", \"-c\", \
         \"import os; print('at ' + os.environ['GITHUB_STEP_SUMMARY'])\"]]\n",
    );
    let o = on_github(dir.path(), "summary.md", &["run", "show"]);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("at summary.md"), "{out}");
}

#[test]
fn failure_blocks_dependents_exit_1() {
    let dir = project(
        "[tool.zox.tasks.fail]\ncommands = [[\"python\", \"-c\", \"raise SystemExit(3)\"]]\n\
         [tool.zox.tasks.after]\ndepends_on = [\"fail\"]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n\
         [tool.zox.tasks.last]\ndepends_on = [\"after\"]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n",
    );
    let o = zox(dir.path(), &["run", "fail", "after", "last"]);
    assert_eq!(code(&o), Some(1));
    let stdout = String::from_utf8_lossy(&o.stdout);
    for (id, end) in [("fail", "✗ failed ("), ("after", "⊘ blocked by fail")] {
        let line = stdout
            .lines()
            .find(|l| l.starts_with(&format!("[{id}]")) && l.contains(end));
        assert!(line.is_some(), "{id}: {stdout}");
    }
    // The end table, as on a terminal.
    let log = format!("            └─ log: {LOGS}");
    for row in [
        "✗ fail      failed (exit 3)",
        log.as_str(),
        "⊘ after     blocked (by fail)",
        "⊘ last      blocked (by fail)",
    ] {
        assert!(stdout.contains(&format!("\n{row}")), "{row}: {stdout}");
    }
    let r = report(dir.path());
    assert_eq!(outcome(&r, "fail"), "failed");
    assert_eq!(entry(&r, "fail")["exit_code"], 3);
    assert_eq!(outcome(&r, "after"), "blocked");
    // Each blocked task names the prerequisite that failed, not the blocked task between them.
    assert_eq!(entry(&r, "after")["blocked_by"], "fail");
    assert_eq!(entry(&r, "last")["blocked_by"], "fail");
    assert_eq!(entry(&r, "fail").get("blocked_by"), Some(&Value::Null));
}

#[test]
fn posargs_reach_command_unchanged() {
    let dir = project(
        "[tool.zox.tasks.echo]\n\
         commands = [[\"python\", \"-c\", \"import sys; print(sys.argv[1:])\", \"{posargs}\"]]\n",
    );
    let o = zox(dir.path(), &["run", "echo", "--", "-k", "case[{a}]"]);
    assert_eq!(code(&o), Some(0));
    assert!(log(&report(dir.path()), "echo").contains("['-k', 'case[{a}]']"));
}

#[test]
fn a_project_under_a_path_with_a_space_and_non_ascii_runs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("Zoë demo");
    std::fs::create_dir_all(root.join("src/demo")).unwrap();
    std::fs::write(root.join("src/demo/__init__.py"), "").unwrap();
    std::fs::write(
        root.join("pyproject.toml"),
        format!(
            "{PYPROJECT}\n[tool.zox.tasks.w]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
             commands = [[\"python\", \"-c\", \"import demo\"]]\n"
        ),
    )
    .unwrap();
    let o = zox(&root, &["run", "w"]);
    assert_eq!(code(&o), Some(0));
    assert_eq!(outcome(&report(&root), "w"), "passed");
}

#[test]
fn non_ascii_output_passes_and_reaches_the_log() {
    // 3.12, not uv's newest: from 3.15 Python writes UTF-8 to a pipe by default, and on Windows
    // this would pass even if zox stopped setting PYTHONIOENCODING.
    let dir = project(
        "[tool.zox.tasks.t]\npython = \"3.12\"\n\
         commands = [[\"python\", \"-c\", \"print('\\u2713 ok')\"]]\n",
    );
    let o = zox(dir.path(), &["run", "t"]);
    assert_eq!(code(&o), Some(0));
    let r = report(dir.path());
    assert!(log(&r, "t").contains("✓ ok"), "{}", log(&r, "t"));
}

#[test]
fn wheel_mode_imports_installed_package() {
    let dir = project(
        "[tool.zox.tasks.w]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo; assert 'site-packages' in demo.__file__, demo.__file__\"]]\n",
    );
    // A host PYTHONPATH pointing at the checkout would shadow the installed wheel: wheel mode
    // drops it.
    let o = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "w"])
        .env("PYTHONPATH", "src")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(code(&o), Some(0));
    let r = report(dir.path());
    assert_eq!(outcome(&r, "w"), "passed");
    assert_eq!(outcome(&r, "zox-wheel"), "passed");
    assert_eq!(entry(&r, "w")["runtime"], "python", "{r:#}");
    assert_eq!(entry(&r, "zox-wheel")["runtime"], "python", "{r:#}");
}

#[test]
fn sdist_mode_installs_the_wheel_built_from_the_sdist() {
    // A file the sdist leaves out is missing from the installed package, as it would be for a
    // user installing from the sdist; `wheel` mode would install it from the checkout.
    let dir = project(
        "[tool.hatch.build.targets.sdist]\nexclude = [\"src/demo/data.txt\"]\n\
         [tool.zox.tasks.s]\npackage = \"sdist\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo, pathlib; p = pathlib.Path(demo.__file__).with_name('data.txt'); assert 'site-packages' in str(p) and not p.exists(), p\"]]\n",
    );
    std::fs::write(dir.path().join("src/demo/data.txt"), "").unwrap();
    let o = zox(dir.path(), &["run", "s"]);
    assert_eq!(code(&o), Some(0), "{}", log(&report(dir.path()), "s"));
    assert_eq!(
        outcome(&report(dir.path()), "zox-wheel[via=sdist]"),
        "passed"
    );
}

#[test]
fn wheel_mode_python_imports_from_the_working_directory() {
    // A test's `python -c` child imports helpers from the root, as under nox; the `src/` layout
    // keeps the checkout's own package off that path.
    let dir = project(
        "[tool.zox.tasks.w]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import helper\"]]\n",
    );
    std::fs::write(dir.path().join("helper.py"), "").unwrap();
    let o = zox(dir.path(), &["run", "w"]);
    assert_eq!(code(&o), Some(0), "{}", log(&report(dir.path()), "w"));
}

#[test]
fn report_times_provisioning_and_each_command() {
    let dir = project(
        "[tool.zox.tasks.t]\n\
         commands = [[\"python\", \"-c\", \"import time; time.sleep(0.3)\"], [\"python\", \"-c\", \"pass\"]]\n",
    );
    assert_eq!(code(&zox(dir.path(), &["run", "t"])), Some(0));
    let r = report(dir.path());
    let t = entry(&r, "t");
    let provision = t["provision_seconds"].as_f64().unwrap();
    let commands: Vec<f64> = t["command_seconds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_f64().unwrap())
        .collect();
    assert_eq!(commands.len(), 2, "{t:#}");
    assert!(commands[0] >= 0.3, "{t:#}");
    assert!(provision + commands.iter().sum::<f64>() <= t["seconds"].as_f64().unwrap());
}

#[test]
fn parallel_limits_tasks_not_their_cpus() {
    let dir = project(
        "[tool.zox.tasks.t]\ncpus = 2\n\
         commands = [[\"python\", \"-c\", \"import sys; raise SystemExit(sys.argv[1] != '2')\", \"{cpus}\"]]\n",
    );
    let o = zox(dir.path(), &["run", "--parallel", "1", "t"]);
    assert_eq!(code(&o), Some(0), "{}", log(&report(dir.path()), "t"));
}

#[test]
fn editable_locked_imports_checkout() {
    let dir = project(
        "[tool.zox.tasks.e]\npackage = \"editable\"\n\
         commands = [[\"python\", \"-c\", \"import demo, pathlib; p = pathlib.Path(demo.__file__).resolve(); \
         assert p.is_relative_to(pathlib.Path('src').resolve()), p\"]]\n",
    );
    let lock = Command::new("uv")
        .args(["lock", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(lock.success());
    let o = zox(dir.path(), &["run", "e"]);
    assert_eq!(code(&o), Some(0));
}

/// Polls `child` until it exits or `limit` passes.
fn wait(child: &mut std::process::Child, limit: Duration) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            panic!("zox still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

const SLEEPER: &str = "[tool.zox.tasks.sleeper]\ncommands = [[\"python\", \"-c\", \
    \"import os, time; open('pid', 'w').write(str(os.getpid())); time.sleep(60)\"]]\n";

/// Starts `zox run sleeper` in `dir` and waits for the task to write its pid to `pid`.
fn start_sleeper(dir: &TempDir) -> (std::process::Child, i32) {
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "sleeper"])
        .env("GITHUB_STEP_SUMMARY", "summary.md")
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        if let Some(pid) = std::fs::read_to_string(dir.path().join("pid"))
            .ok()
            .and_then(|s| s.parse().ok())
        {
            return (child, pid);
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("zox exited early: {status}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("sleeper never started");
}

#[cfg(unix)] // Sends Unix signals.
/// Sends `signal` to `pid`; true if a process with that pid still exists.
fn kill(pid: i32, signal: i32) -> bool {
    // SAFETY: a plain syscall on pids this test owns.
    unsafe { libc::kill(pid, signal) == 0 }
}

#[cfg(unix)] // Sends Unix signals.
/// `signal` to zox cancels the run: exit 1 within the grace period, a report, no survivors.
fn cancels_and_kills_group(signal: i32) {
    let dir = project(SLEEPER);
    let (mut child, pid) = start_sleeper(&dir);
    kill(child.id() as i32, signal);
    let limit = zox::proc::GRACE + Duration::from_secs(5);
    // zox ends by the signal that stopped it, after writing its report.
    assert_eq!(wait(&mut child, limit).signal(), Some(signal));
    assert_eq!(outcome(&report(dir.path()), "sleeper"), "cancelled");
    let xml = junit(dir.path());
    assert!(xml.contains("<skipped message=\"cancelled\">"), "{xml}");
    let md = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(md.contains("\nStopped by SIG"), "{md}");
    assert!(!kill(pid, 0), "sleeper {pid} survived");
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn sigint_cancels_and_kills_group() {
    cancels_and_kills_group(libc::SIGINT);
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn sigterm_cancels_and_kills_group() {
    cancels_and_kills_group(libc::SIGTERM);
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn sighup_cancels_and_kills_group() {
    cancels_and_kills_group(libc::SIGHUP);
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn second_signal_kills_without_grace() {
    let dir = project(
        "[tool.zox.tasks.sleeper]\ncommands = [[\"python\", \"-c\", \
         \"import os, signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); \
         open('pid', 'w').write(str(os.getpid())); time.sleep(60)\"]]\n",
    );
    let (mut child, pid) = start_sleeper(&dir);
    let start = Instant::now();
    kill(child.id() as i32, libc::SIGINT);
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        kill(pid, 0),
        "the sleeper ignores SIGTERM, so it is still in its grace period"
    );
    kill(child.id() as i32, libc::SIGTERM);
    let status = wait(&mut child, zox::proc::GRACE * 2);
    assert_eq!(
        status.signal(),
        Some(libc::SIGINT),
        "the first signal stopped the run"
    );
    assert!(
        start.elapsed() < zox::proc::GRACE / 2,
        "the second signal skips the grace period: {:?}",
        start.elapsed()
    );
    assert_eq!(outcome(&report(dir.path()), "sleeper"), "cancelled");
    assert!(!kill(pid, 0), "sleeper {pid} survived");
}

#[cfg(windows)]
#[test]
fn killing_zox_ends_everything_it_started() {
    let dir = project(SLEEPER);
    let (mut child, pid) = start_sleeper(&dir);
    child.kill().unwrap();
    child.wait().unwrap();
    until(Duration::from_secs(2), "the sleeper to end", || {
        !common::alive(pid as u32)
    });
}

#[test]
fn fail_fast_cancels_running() {
    let dir = project(&format!(
        "{SLEEPER}[tool.zox.tasks.failer]\ncommands = [[\"python\", \"-c\", \"raise SystemExit(1)\"]]\n"
    ));
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "--fail-fast", "--parallel", "2", "sleeper", "failer"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(30)).code(), Some(1));
    let r = report(dir.path());
    assert_eq!(
        r["stop"],
        serde_json::json!({"reason": "fail_fast", "task": "failer"})
    );
    assert_eq!(outcome(&r, "failer"), "failed");
    assert_eq!(outcome(&r, "sleeper"), "cancelled");
}

#[test]
fn fail_fast_leaves_no_grandchild() {
    let dir = project(
        r#"[tool.zox.tasks.parent]
commands = [["python", "-c", '''
import os, subprocess, sys, time
p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
open("gpid.tmp", "w").write(str(p.pid))
os.replace("gpid.tmp", "gpid")
time.sleep(60)
''']]
[tool.zox.tasks.failer]
commands = [["python", "-c", '''
import os, time
while not os.path.exists("gpid"):
    time.sleep(0.05)
raise SystemExit(1)
''']]
"#,
    );
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "--fail-fast", "--parallel", "2", "parent", "failer"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(30)).code(), Some(1));
    assert_eq!(outcome(&report(dir.path()), "parent"), "cancelled");
    let gpid = std::fs::read_to_string(dir.path().join("gpid")).unwrap();
    let gpid: u32 = gpid.parse().unwrap();
    until(Duration::from_secs(2), "the grandchild to end", || {
        !common::alive(gpid)
    });
}

#[test]
fn a_fail_fast_failure_that_leaves_nothing_to_run_stops_nothing() {
    let dir = project(
        "[tool.zox.tasks.failer]\ncommands = [[\"python\", \"-c\", \"raise SystemExit(1)\"]]\n",
    );
    let o = zox(dir.path(), &["run", "--fail-fast", "failer"]);
    assert_eq!(code(&o), Some(1));
    assert!(report(dir.path())["stop"].is_null());
}

#[test]
fn cpus_placeholder_dispatched() {
    let dir = project(
        "[tool.zox.tasks.c]\ncpus = \"auto\"\n\
         commands = [[\"python\", \"-c\", \"import sys; print('cpus=' + sys.argv[1])\", \"{cpus}\"]]\n",
    );
    let o = zox(dir.path(), &["run", "--parallel", "3", "c"]);
    assert_eq!(code(&o), Some(0));
    // `--parallel` caps how many tasks run at once, not a task's CPUs: `auto` takes the pool.
    let pool = std::thread::available_parallelism().unwrap();
    let out = log(&report(dir.path()), "c");
    assert!(out.contains(&format!("cpus={pool}\n")), "{out}");
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn unread_stdout_does_not_block_cancellation() {
    let dir = project(
        "[tool.zox.tasks.noisy]\ncommands = [[\"python\", \"-c\", \
         \"import os, time; open('pid', 'w').write(str(os.getpid())); \
         [print('x' * 99) for _ in range(20000)]; time.sleep(60)\"]]\n",
    );
    // stdout is a pipe nobody reads: once its buffer fills, every write to it blocks.
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "noisy"])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let pid: i32 = loop {
        if let Some(pid) = std::fs::read_to_string(dir.path().join("pid"))
            .ok()
            .and_then(|s| s.parse().ok())
        {
            break pid;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "noisy never started"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    std::thread::sleep(Duration::from_secs(1));
    // SAFETY: plain syscalls on pids this test owns.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let limit = zox::proc::GRACE + Duration::from_secs(5);
    assert_eq!(wait(&mut child, limit).signal(), Some(libc::SIGINT));
    assert_eq!(outcome(&report(dir.path()), "noisy"), "cancelled");
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "noisy {pid} survived");
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn uv_failures_keep_their_exit_code() {
    let dir = project(
        "[tool.zox.tasks.ok]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n\
         [tool.zox.tasks.w]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"pass\"]]\n",
    );
    // A uv that reports a supported version and fails everything else with 42.
    let bin = TempDir::new().unwrap();
    let uv = bin.path().join("uv");
    std::fs::write(
        &uv,
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'uv 0.12.6'; exit 0; }\nexit 42\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A thread of this test binary may have forked while the script was open for writing:
    // wait until it can be executed (ETXTBSY).
    while Command::new(&uv).arg("--version").output().is_err() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").unwrap()
    );
    let o = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "ok", "w"])
        .env("PATH", path)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(code(&o), Some(1));
    let r = report(dir.path());
    assert_eq!(entry(&r, "ok")["exit_code"], 42, "{r:#}");
    assert_eq!(entry(&r, "zox-wheel")["exit_code"], 42, "{r:#}");
    assert_eq!(outcome(&r, "w"), "blocked");
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn ctrl_c_stops_a_calling_shell_script() {
    let dir = project(SLEEPER);
    let script = format!("'{}' run sleeper; touch after", env!("CARGO_BIN_EXE_zox"));
    let mut sh = command("bash")
        .args(["-c", &script])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !dir.path().join("pid").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "sleeper never started"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // A terminal's Ctrl+C: SIGINT to the whole foreground group, bash and zox alike. Bash
    // stops the script only if zox died by SIGINT; a normal exit means "handled".
    // SAFETY: a plain syscall on a process group this test owns.
    unsafe { libc::killpg(sh.id() as i32, libc::SIGINT) };
    let status = wait(&mut sh, zox::proc::GRACE + Duration::from_secs(5));
    assert!(!dir.path().join("after").exists(), "the script kept going");
    assert_eq!(status.signal(), Some(libc::SIGINT));
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn one_signal_during_fail_fast_keeps_the_grace_period() {
    let dir = project(
        "[tool.zox.tasks.sleeper]\ncommands = [[\"python\", \"-c\", \
         \"import os, signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); \
         open('pid', 'w').write(str(os.getpid())); time.sleep(60)\"]]\n\
         [tool.zox.tasks.failer]\ncommands = [[\"python\", \"-c\", \
         \"import os, time; [time.sleep(0.05) for _ in iter(lambda: os.path.exists('pid'), True)]; \
         open('failed', 'w').close(); raise SystemExit(1)\"]]\n",
    );
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "--fail-fast", "--parallel", "2", "sleeper", "failer"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !dir.path().join("failed").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "failer never ran"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // Let zox see the failure and begin the graceful stop; the sleeper ignores SIGTERM.
    std::thread::sleep(Duration::from_millis(500));
    let pid: i32 = std::fs::read_to_string(dir.path().join("pid"))
        .unwrap()
        .parse()
        .unwrap();
    kill(child.id() as i32, libc::SIGINT);
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        kill(pid, 0),
        "one signal during a fail-fast stop skipped the grace period"
    );
    let status = wait(&mut child, zox::proc::GRACE + Duration::from_secs(5));
    assert_eq!(status.signal(), Some(libc::SIGINT));
    assert!(!kill(pid, 0), "sleeper {pid} survived");
}

#[test]
fn waiting_for_another_zox_is_reported() {
    let dir = project("[tool.zox.tasks.ok]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n");
    // Another zox is building the project: it holds the source-tree lock.
    std::fs::create_dir_all(dir.path().join(".zox")).unwrap();
    let held = std::fs::File::create(dir.path().join(".zox/tree.lock")).unwrap();
    held.lock().unwrap();
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "ok"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !logs_contain(dir.path(), "waiting for another zox") {
        if start.elapsed() > Duration::from_secs(10) {
            drop(held);
            let _ = wait(&mut child, Duration::from_secs(30));
            panic!("no waiting message while another zox held the lock");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(held);
    assert_eq!(wait(&mut child, Duration::from_secs(30)).code(), Some(0));
}

#[test]
fn run_from_a_subdirectory_uses_the_root() {
    let dir = project(
        "[tool.zox.tasks.top]\ncommands = [[\"python\", \"-c\", \"import os; print('cwd=' + os.getcwd())\"]]\n\
         [tool.zox.tasks.sub]\ncwd = \"src\"\n\
         commands = [[\"python\", \"-c\", \"import os; print('cwd=' + os.getcwd())\"]]\n",
    );
    let o = zox(&dir.path().join("src/demo"), &["run", "top", "sub"]);
    assert_eq!(code(&o), Some(0));
    let r = report(dir.path());
    let root = as_cwd(dir.path());
    assert!(log(&r, "top").contains(&format!("cwd={}\n", root.display())));
    assert!(log(&r, "sub").contains(&format!("cwd={}\n", root.join("src").display())));
}

#[cfg(unix)] // Sends Unix signals.
#[test]
fn a_signal_while_output_drains_is_not_lost() {
    let dir = project(
        "[tool.zox.tasks.noisy]\ncommands = [[\"python\", \"-c\", \
         \"[print('x' * 99) for _ in range(20000)]\"]]\n",
    );
    // The task finishes, but its output waits on a stdout nobody reads, and so does zox.
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "noisy"])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until(Duration::from_secs(60), "report written", || {
        logs_contain(dir.path(), "\"outcome\"")
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        child.try_wait().unwrap().is_none(),
        "zox should be draining"
    );
    // SAFETY: a plain syscall on a pid this test owns.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(
        wait(&mut child, Duration::from_secs(10)).signal(),
        Some(libc::SIGINT)
    );
}

#[test]
fn overlapping_runs_of_a_task_take_turns() {
    // The command marks its venv, then checks after a while that the mark is still there.
    let dir = project(
        r#"[tool.zox.tasks.t]
commands = [["python", "-c", '''
import os, sys, time
mine = os.path.join(os.environ["VIRTUAL_ENV"], "mine")
open(mine, "w").close()
print("started", flush=True)
time.sleep(3)
sys.exit(0 if os.path.exists(mine) else 1)
''']]
"#,
    );
    let mut first = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "t"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until(Duration::from_secs(60), "first run started", || {
        logs_contain(dir.path(), "started")
    });
    // A second run of the same task must not reprovision the venv under the first.
    let second = zox(dir.path(), &["run", "t"]);
    assert_eq!(wait(&mut first, Duration::from_secs(30)).code(), Some(0));
    assert_eq!(code(&second), Some(0));
    let said = String::from_utf8_lossy(&second.stdout);
    assert!(said.contains("waiting for another zox"), "{said}");
}

#[test]
fn a_later_build_does_not_replace_a_wheel_in_use() {
    let dir = project(
        r#"[tool.zox.tasks.first]
package = "wheel"
env_mode = "resolved"
cpus = "auto"
commands = [["python", "-c", '''
import os, time
open("started", "w").close()
while not os.path.exists("go"):
    time.sleep(0.05)
''']]

[tool.zox.tasks.second]
package = "wheel"
env_mode = "resolved"
commands = [["python", "-c", "import demo"]]

[tool.zox.tasks.other]
package = "wheel"
env_mode = "resolved"
commands = [["python", "-c", "import demo"]]
"#,
    );
    // The first run builds demo 1.0 once for both tasks. `first` takes the whole CPU pool, so
    // `second` installs that wheel only after `first` is done.
    let mut run = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "first", "second"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until(Duration::from_secs(60), "first started", || {
        dir.path().join("started").exists()
    });
    // Meanwhile another run builds demo 2.0.
    let toml = dir.path().join("pyproject.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(
        &toml,
        text.replace("version = \"1.0\"", "version = \"2.0\""),
    )
    .unwrap();
    assert_eq!(code(&zox(dir.path(), &["run", "other"])), Some(0));
    std::fs::write(dir.path().join("go"), "").unwrap();
    assert_eq!(wait(&mut run, Duration::from_secs(60)).code(), Some(0));
}

#[cfg(unix)] // Uses ulimit and ignores a Unix signal.
#[test]
fn a_log_that_cannot_be_written_fails_the_task() {
    let dir = project(
        "[tool.zox.tasks.big]\ncommands = [[\"python\", \"-c\", \
         \"[print('x' * 99) for _ in range(2000)]\"]]\n",
    );
    // 200 KB of output against a 64 KiB file size limit, with SIGXFSZ ignored so that writes
    // past it fail (EFBIG) instead of killing zox: the log cannot hold the task's output.
    let o = command("bash")
        .args([
            "-c",
            "ulimit -f 64; trap '' XFSZ; exec \"$0\" run big",
            env!("CARGO_BIN_EXE_zox"),
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert_eq!(code(&o), Some(1), "{stdout}");
    let r = report(dir.path());
    assert_eq!(outcome(&r, "big"), "failed");
    let why = entry(&r, "big")["log_error"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(why.contains("File too large"), "{why}");
    assert!(stdout.contains("cannot write"), "{stdout}");
    // The task's output still reached the terminal in full.
    assert_eq!(stdout.matches(&"x".repeat(99)).count(), 2000);
}

#[cfg(unix)] // Fakes uv with a shell script.
/// A `uv` that logs each call (`start|end <pid> <secs> <subcommand>`) to `<dir>/uv-calls.log`,
/// one second before its work, so a test can tell which calls ran at the same time. Probes
/// (`--version`, `cache dir`) pass straight through.
fn logging_uv(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("uv-logging");
    let log = dir.join("uv-calls.log");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/bash\n\
             case \"$1\" in --version|cache) exec uv \"$@\";; esac\n\
             echo \"start $$ $(date +%s.%N) $1\" >> {log}\n\
             sleep 1\n\
             uv \"$@\"; code=$?\n\
             echo \"end $$ $(date +%s.%N) $1\" >> {log}\n\
             exit $code\n",
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[cfg(unix)] // Fakes uv with a shell script.
/// `logging_uv`'s calls as (subcommand, start, end).
fn uv_calls(dir: &Path) -> Vec<(String, f64, f64)> {
    let mut open = std::collections::HashMap::new();
    let mut calls = vec![];
    for line in std::fs::read_to_string(dir.join("uv-calls.log"))
        .unwrap()
        .lines()
    {
        let f: Vec<&str> = line.split_whitespace().collect();
        let t: f64 = f[2].parse().unwrap();
        match f[0] {
            "start" => {
                open.insert(f[1].to_string(), t);
            }
            _ => calls.push((f[3].to_string(), open[f[1]], t)),
        }
    }
    calls
}

#[cfg(unix)] // Fakes uv with a shell script.
fn overlap(a: &(String, f64, f64), b: &(String, f64, f64)) -> bool {
    a.1 < b.2 && b.1 < a.2
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn uv_calls_show_as_uv_not_its_path() {
    // Where uv is installed tells no one reading a log anything, and it puts a home directory
    // into every log and screenshot people share.
    let dir = project(
        "[tool.zox.tasks.t]\nenv_mode = \"resolved\"\ncommands = [[\"python\", \"-c\", \"pass\"]]\n",
    );
    let bin = TempDir::new().unwrap();
    let uv = logging_uv(bin.path());
    let o = zox_with_uv(dir.path(), &uv, &["run", "t"]);
    assert_eq!(code(&o), Some(0));
    let log = log(&report(dir.path()), "t");
    assert!(log.starts_with("$ uv venv "), "{log}");
    assert!(!log.contains(uv.to_str().unwrap()), "{log}");
}

#[cfg(unix)] // Fakes uv with a shell script.
fn zox_with_uv(dir: &Path, uv: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_zox"))
        .args(args)
        .env("ZOX_UV_BIN", uv)
        .current_dir(dir)
        .output()
        .unwrap()
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn provisioning_runs_in_parallel() {
    let dir = project(
        "[tool.zox.tasks.a]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n\
         [tool.zox.tasks.b]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n",
    );
    let bin = TempDir::new().unwrap();
    let uv = logging_uv(bin.path());
    // A pool of 2 whatever the host has: on one CPU, one at a time is right.
    let o = zox_with_uv(dir.path(), &uv, &["run", "--parallel", "2", "a", "b"]);
    assert_eq!(code(&o), Some(0));
    let calls = uv_calls(bin.path());
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        overlap(&calls[0], &calls[1]),
        "provisioned one at a time: {calls:?}"
    );
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn a_wheel_build_never_overlaps_provisioning() {
    // Editable installs run the project's build backend, as `uv build` does; only uv's own
    // editable builds are serialized by uv.
    let dir = project(
        "[tool.zox.tasks.e1]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n\
         [tool.zox.tasks.e2]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n\
         [tool.zox.tasks.w]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n",
    );
    let bin = TempDir::new().unwrap();
    let uv = logging_uv(bin.path());
    let o = zox_with_uv(dir.path(), &uv, &["run", "e1", "e2", "w"]);
    assert_eq!(code(&o), Some(0));
    let calls = uv_calls(bin.path());
    let builds: Vec<_> = calls.iter().filter(|c| c.0 == "build").collect();
    assert_eq!(builds.len(), 1, "{calls:?}");
    for c in calls.iter().filter(|c| c.0 != "build") {
        assert!(
            !overlap(builds[0], c),
            "{c:?} ran during the wheel build: {calls:?}"
        );
    }
    // Steps of one run wait for each other silently.
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(!stdout.contains("waiting for another zox"), "{stdout}");
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn a_wheel_build_goes_before_provisioning_dispatched_with_it() {
    // With the build first, the task that installs its wheel provisions alongside the others
    // instead of after them all.
    let dir = project(
        "[tool.zox.tasks.e]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n\
         [tool.zox.tasks.w]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n",
    );
    let bin = TempDir::new().unwrap();
    let uv = logging_uv(bin.path());
    let o = zox_with_uv(dir.path(), &uv, &["run", "w", "e"]);
    assert_eq!(code(&o), Some(0));
    let mut calls = uv_calls(bin.path());
    calls.sort_by(|a, b| a.1.total_cmp(&b.1));
    assert_eq!(calls[0].0, "build", "{calls:?}");
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn without_uv_cache_editable_provisioning_takes_turns() {
    // uv serializes concurrent editable builds of one tree only through its cache: with the
    // cache off, every sync runs the build backend, so zox provisions those tasks one at a time.
    let dir = project(
        "[tool.zox.tasks.e1]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n\
         [tool.zox.tasks.e2]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n",
    );
    let bin = TempDir::new().unwrap();
    let uv = logging_uv(bin.path());
    let o = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "--parallel", "2", "e1", "e2"])
        .env("ZOX_UV_BIN", &uv)
        .env("UV_NO_CACHE", "1")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(code(&o), Some(0));
    let calls = uv_calls(bin.path());
    assert_eq!(calls.len(), 4, "{calls:?}");
    for (i, a) in calls.iter().enumerate() {
        for b in &calls[i + 1..] {
            assert!(!overlap(a, b), "{a:?} and {b:?} overlap: {calls:?}");
        }
    }
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("uv's cache is off"), "{stdout}");
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn concurrent_runs_take_turns_provisioning() {
    // Two runs may use different uv caches, which do not coordinate their builds of this tree,
    // so one run's provisioning never overlaps another's. (Both share a cache here, to stay
    // offline; the rule does not depend on it.)
    let dir = project(
        "[tool.zox.tasks.e1]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n\
         [tool.zox.tasks.e2]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n",
    );
    let bin = TempDir::new().unwrap();
    let uv = logging_uv(bin.path());
    let spawn = |task: &str| {
        command(env!("CARGO_BIN_EXE_zox"))
            .args(["run", task])
            .env("ZOX_UV_BIN", &uv)
            .current_dir(dir.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    let (mut a, mut b) = (spawn("e1"), spawn("e2"));
    assert_eq!(wait(&mut a, Duration::from_secs(60)).code(), Some(0));
    assert_eq!(wait(&mut b, Duration::from_secs(60)).code(), Some(0));
    // One task per run, whose calls run in order: any overlap is between the two runs.
    let calls = uv_calls(bin.path());
    assert_eq!(calls.len(), 4, "{calls:?}");
    for (i, x) in calls.iter().enumerate() {
        for y in &calls[i + 1..] {
            assert!(!overlap(x, y), "{x:?} and {y:?} overlap: {calls:?}");
        }
    }
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn a_signal_during_the_cache_probe_stops_the_run() {
    let dir = project(
        "[tool.zox.tasks.e]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n",
    );
    // A uv whose `cache dir` waits on a helper it started, recording the helper's pid: a
    // teardown that kills only the probe itself leaves the helper running.
    let bin = TempDir::new().unwrap();
    let uv = bin.path().join("uv-hangs");
    let pidfile = bin.path().join("probe.pid");
    std::fs::write(
        &uv,
        format!(
            "#!/bin/bash\n[ \"$1\" = cache ] && {{ sleep 60 & echo $! > {}; wait; }}\nexec uv \"$@\"\n",
            pidfile.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "e"])
        .env("ZOX_UV_BIN", &uv)
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut helper = 0;
    until(Duration::from_secs(30), "the cache probe", || {
        helper = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        helper != 0
    });
    // SAFETY: plain syscalls on pids this test owns.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let status = wait(&mut child, zox::proc::GRACE + Duration::from_secs(5));
    let alive = unsafe { libc::kill(helper, 0) } == 0;
    if alive {
        unsafe { libc::kill(helper, libc::SIGKILL) };
    }
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    assert_eq!(outcome(&report(dir.path()), "e"), "cancelled");
    assert!(!alive, "the probe's helper {helper} outlived zox");
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn a_cache_probe_that_leaves_a_helper_does_not_hold_up_the_run() {
    let dir = project(
        "[tool.zox.tasks.e]\npackage = \"editable\"\nenv_mode = \"resolved\"\n\
         commands = [[\"python\", \"-c\", \"import demo\"]]\n",
    );
    // A uv whose `cache dir` answers but leaves a helper holding its output open.
    let bin = TempDir::new().unwrap();
    let uv = bin.path().join("uv-leaves");
    let pidfile = bin.path().join("helper.pid");
    std::fs::write(
        &uv,
        format!(
            "#!/bin/bash\n[ \"$1\" = cache ] && {{ sleep 60 & echo $! >> {}; }}\nexec uv \"$@\"\n",
            pidfile.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "e"])
        .env("ZOX_UV_BIN", &uv)
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let status = wait(&mut child, Duration::from_secs(30));
    let helpers: Vec<i32> = std::fs::read_to_string(&pidfile)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    // SAFETY: plain syscalls on pids this test owns.
    let alive: Vec<i32> = helpers
        .iter()
        .copied()
        .filter(|&p| unsafe { libc::kill(p, 0) } == 0)
        .collect();
    for &p in &alive {
        unsafe { libc::kill(p, libc::SIGKILL) };
    }
    assert_eq!(status.code(), Some(0));
    assert!(!helpers.is_empty(), "the probe never ran");
    assert!(alive.is_empty(), "helpers {alive:?} outlived the probe");
}

#[cfg(unix)] // Uses Unix permissions.
#[test]
fn manifests_are_kept_under_their_env_id() {
    let tasks = |mode: &str| {
        format!(
            "[tool.zox.tasks.t]\nenv_mode = \"{mode}\"\ncommands = [[\"python\", \"-c\", \"pass\"]]\n"
        )
    };
    let dir = project(&tasks("locked"));
    assert_eq!(code(&zox(dir.path(), &["run", "t"])), Some(0));
    let first = entry(&report(dir.path()), "t")["env_id"]
        .as_str()
        .unwrap()
        .to_string();
    kept(dir.path(), &first);
    // An unchanged rerun keeps nothing new, so a read-only store does not fail it.
    let store = cache_entry(dir.path()).join("manifests");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert_eq!(code(&zox(dir.path(), &["run", "t"])), Some(0));
    // A changed request is a new environment, which must be kept or fail its task.
    std::fs::write(
        dir.path().join("pyproject.toml"),
        format!("{PYPROJECT}\n{}", tasks("frozen")),
    )
    .unwrap();
    let o = zox(dir.path(), &["run", "t"]);
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert_eq!(code(&o), Some(1), "{stdout}");
    assert!(
        stdout.contains("cannot write") && stdout.contains("/manifests/"),
        "{stdout}"
    );
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code(&zox(dir.path(), &["run", "t"])), Some(0));
    let ids: BTreeSet<String> = reports(dir.path())
        .iter()
        .filter_map(|r| entry(r, "t")["env_id"].as_str().map(String::from))
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    for id in &ids {
        kept(dir.path(), id);
    }
}

#[test]
fn tasks_sharing_an_env_id_keep_one_manifest() {
    let dir = project(
        "[tool.zox.tasks.a]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n\
         [tool.zox.tasks.b]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n",
    );
    assert_eq!(code(&zox(dir.path(), &["run", "a", "b"])), Some(0));
    let r = report(dir.path());
    let id = entry(&r, "a")["env_id"].as_str().unwrap();
    assert_eq!(entry(&r, "b")["env_id"], id);
    kept(dir.path(), id);
    let files: Vec<_> = std::fs::read_dir(cache_entry(dir.path()).join("manifests"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
}

#[test]
fn long_task_ids_run_and_keep_their_manifest() {
    let name = "t".repeat(300);
    let dir = project(&format!(
        "[tool.zox.tasks.{name}]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n"
    ));
    let out = zox(dir.path(), &["run", &name]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(code(&out), Some(0), "{stdout}");
    kept(
        dir.path(),
        entry(&report(dir.path()), &name)["env_id"]
            .as_str()
            .unwrap(),
    );
}

#[test]
fn run_saves_its_plan() {
    let dir = project(
        "[tool.zox.tasks.t]\noptions.n = { type = \"int\", default = 3 }\n\
         commands = [[\"python\", \"-c\", \"import glob; raise SystemExit(1 if glob.glob('.zox/logs/*/plan.json') else 2)\", \"{opt.n}\", \"{posargs}\"]]\n",
    );
    let graph = zox(dir.path(), &["graph", "t", "--n=5", "--", "a{b"]);
    assert_eq!(code(&graph), Some(0));
    // The task fails, with 1 only if its plan was saved before it started.
    assert_eq!(
        code(&zox(dir.path(), &["run", "t", "--n=5", "--", "a{b"])),
        Some(1)
    );
    let r = report(dir.path());
    assert_eq!(entry(&r, "t")["exit_code"], 1, "{r:#}");
    let run = PathBuf::from(entry(&r, "t")["log"].as_str().unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    assert_eq!(std::fs::read(run.join("plan.json")).unwrap(), graph.stdout);
}

#[test]
fn plain_output_shows_each_command_line_before_its_output() {
    let dir = project(
        "[tool.zox.tasks.lint]\ncommands = [[\"python\", \"-c\", \"print('checking')\"], \
         [\"python\", \"-c\", \"print('formatting')\"]]\n",
    );
    let want = [
        "$ python -c 'print('\\''checking'\\'')'",
        "checking",
        "$ python -c 'print('\\''formatting'\\'')'",
        "formatting",
    ];
    let o = zox(dir.path(), &["run"]);
    assert_eq!(code(&o), Some(0));
    let stdout = String::from_utf8_lossy(&o.stdout);
    let lint: Vec<&str> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("[lint] "))
        .collect();
    let at = lint.iter().position(|l| *l == want[0]);
    let at = at.unwrap_or_else(|| panic!("{stdout}"));
    assert_eq!(lint[at..at + 4], want, "{stdout}");
    // The log ends with the same lines; its `uv` calls come before them.
    let log = log(&report(dir.path()), "lint");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines[lines.len() - 4..], want, "{log}");

    let colored = |env: &[(&str, &str)]| {
        let o = command(env!("CARGO_BIN_EXE_zox"))
            .args(["run"])
            .current_dir(dir.path())
            .envs(env.iter().copied())
            .output()
            .unwrap();
        assert_eq!(code(&o), Some(0));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let forced = colored(&[("FORCE_COLOR", "1")]);
    assert!(
        forced.contains("\x1b[2m$\x1b[0m \x1b[36mpython"),
        "{forced:?}"
    );
    let off = colored(&[("FORCE_COLOR", "1"), ("NO_COLOR", "1")]);
    assert!(!off.contains('\x1b'), "{off:?}");
}

#[test]
fn plain_output_keeps_text_whole_and_each_command_line_on_one_line() {
    let dir = project(
        r#"[tool.zox.tasks.check]
commands = [["python", "-c", '''print('progress\rresult')'''], ["python", "-c", "print(1)\nprint(2)"]]
"#,
    );
    let o = zox(dir.path(), &["run"]);
    assert_eq!(code(&o), Some(0));
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("[check] progress\rresult\n"), "{stdout:?}");
    assert!(
        stdout.contains(r"[check] $ python -c $'print(1)\nprint(2)'"),
        "{stdout:?}"
    );
    assert!(
        stdout
            .lines()
            .filter(|l| l.contains("print(2)"))
            .all(|l| l.starts_with("[check] ")),
        "{stdout:?}"
    );
}

const HOST: &str = "[tasks.v]\nruntime = \"host\"\ncommands = [[\"git\", \"--version\"]]\n";

/// `zox ARGS` in `dir`, with no uv to be found on `PATH`.
fn without_uv(dir: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_zox"))
        .args(args)
        .env("ZOX_UV_BIN", "zox-test-no-such-uv")
        .current_dir(dir)
        .output()
        .unwrap()
}

#[test]
fn host_tasks_run_without_uv() {
    let dir = common::lone(HOST);
    for args in [&["list"][..], &["graph"], &["run", "v"]] {
        assert_eq!(code(&without_uv(dir.path(), args)), Some(0), "{args:?}");
    }
    let r = report(dir.path());
    assert_eq!(r["version"], 2, "{r:#}");
    let v = entry(&r, "v");
    assert_eq!(v["runtime"], "host", "{r:#}");
    assert_eq!(v["outcome"], "passed", "{r:#}");
    assert!(
        v["env_id"].is_null() && v["provision_seconds"].is_null(),
        "{r:#}"
    );
}

#[test]
fn host_task_with_python_prerequisite_needs_uv() {
    let dir = common::lone(&format!(
        "{HOST}depends_on = [\"py\"]\n[tasks.py]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n"
    ));
    let o = without_uv(dir.path(), &["run", "v"]);
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("uv not found"), "{err}");
    assert!(err.contains("pip install 'zox[uv]'"), "{err}");
    // The run stopped before its plan: it leaves no run directory behind.
    let logs = dir.path().join(".zox/logs");
    assert!(
        !logs.exists() || dirs_in(&logs).is_empty(),
        "{:?}",
        dirs_in(&logs)
    );
}

#[cfg(unix)] // Fakes uv with a shell script.
#[test]
fn zox_runs_the_uv_beside_it_before_the_one_on_path() {
    // `pip install 'zox[uv]'` puts uv in zox's own bin directory; pipx and `uv tool` link zox
    // from elsewhere. A uv too old to use stops the run with an error that names the one it ran.
    let env = TempDir::new().unwrap();
    let bin = env.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let zox = bin.join("zox");
    std::fs::copy(env!("CARGO_BIN_EXE_zox"), &zox).unwrap();
    let uv = bin.join("uv");
    std::fs::write(&uv, "#!/bin/sh\necho 'uv 0.7.0'\n").unwrap();
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
    let link = env.path().join("zox-link");
    std::os::unix::fs::symlink(&zox, &link).unwrap();
    let dir = common::lone("[tasks.py]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n");
    let shown = format!("uv 0.7.0 ({})", uv.canonicalize().unwrap().display());
    for exe in [&zox, &link] {
        let run = |c: &mut Command| c.args(["run", "py"]).current_dir(dir.path()).output();
        let o = run(command(exe).env_remove("ZOX_UV_BIN")).unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains(&shown), "{exe:?}: {err}");
        // ZOX_UV_BIN still wins.
        let o = run(command(exe).env("ZOX_UV_BIN", "zox-test-no-such-uv")).unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("uv not found"), "{exe:?}: {err}");
    }
}

#[test]
fn lone_zox_toml_runs_a_packages_only_task() {
    let dir = common::lone(
        "[tasks.t]\nenv_mode = \"resolved\"\npackage = \"none\"\npackages = [\"iniconfig\"]\n\
         commands = [[\"python\", \"-c\", \"import iniconfig\"]]\n",
    );
    assert_eq!(code(&zox(dir.path(), &["run", "t"])), Some(0));
}

#[test]
fn report_and_plan_carry_their_versions() {
    let dir = project("[tool.zox.tasks.ok]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n");
    assert_eq!(code(&zox(dir.path(), &["run", "ok"])), Some(0));
    let r = report(dir.path());
    assert_eq!(r["version"], 2, "{r:#}");
    let logs = dir.path().join(".zox/logs");
    let run = std::fs::read_dir(logs)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let plan: Value =
        serde_json::from_str(&std::fs::read_to_string(run.join("plan.json")).unwrap()).unwrap();
    assert_eq!(plan["version"], 3, "{plan:#}");
}

/// The names of the directories in `dir`, sorted.
fn dirs_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_run_keeps_the_last_ten_runs_and_their_wheels() {
    let dir = common::lone(HOST);
    assert_eq!(code(&without_uv(dir.path(), &["run", "v"])), Some(0));
    let logs = dir.path().join(".zox/logs");
    let first = dirs_in(&logs);
    // Twelve older runs, a directory that isn't a run's, and the wheels of a run killed before
    // it cleaned up: one among the runs pruned, one among those kept.
    for n in 1..=12 {
        std::fs::create_dir(logs.join(format!("1-{n}"))).unwrap();
    }
    std::fs::create_dir(logs.join("notes")).unwrap();
    let wheels = cache_entry(dir.path()).join("wheels");
    for id in ["1-2", "1-12"] {
        std::fs::create_dir_all(wheels.join(id).join("demo")).unwrap();
    }
    assert_eq!(code(&without_uv(dir.path(), &["run", "v"])), Some(0));
    let kept = dirs_in(&logs);
    assert_eq!(kept.len(), 11, "{kept:?}");
    for gone in ["1-1", "1-2", "1-3", "1-4"] {
        assert!(!kept.contains(&gone.to_string()), "{kept:?}");
    }
    assert!(
        kept.contains(&first[0]) && kept.contains(&"notes".into()),
        "{kept:?}"
    );
    assert_eq!(dirs_in(&wheels), ["1-12"]);
}

#[test]
fn commands_read_no_input_even_when_zox_has_some() {
    use std::io::Write;
    let dir = project(
        "[tool.zox.tasks.t]\n\
         commands = [[\"python\", \"-c\", \"import sys; print('read=%r' % sys.stdin.read())\"]]\n",
    );
    let mut child = command(env!("CARGO_BIN_EXE_zox"))
        .args(["run", "t"])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"typed\n").unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(code(&o), Some(0));
    let r = report(dir.path());
    assert!(log(&r, "t").contains("read=''"), "{}", log(&r, "t"));
}

#[test]
fn a_program_the_environment_lacks_runs_with_a_warning() {
    let dir = project(
        "[tool.zox.tasks.t]\nmatrix = { n = [\"1\", \"2\"] }\n\
         commands = [[\"zoxtool\"], [\"zoxtool\"], [\"python\", \"-V\"], [\"uv\", \"--version\"]]\n\
         [tool.zox.tasks.allowed]\nexternal = [\"zoxtool\"]\ncommands = [[\"zoxtool\"]]\n\
         [tool.zox.tasks.path]\ncommands = [[\"bin/zoxtool\"]]\n\
         [tool.zox.tasks.host]\nruntime = \"host\"\ncommands = [[\"zoxtool\"]]\n",
    );
    let bin = as_cwd(dir.path()).join("bin");
    std::fs::create_dir(&bin).unwrap();
    // Windows runs the `.cmd` file, and Unix the one without an extension.
    std::fs::write(bin.join("zoxtool.cmd"), "@echo ran\r\n").unwrap();
    std::fs::write(bin.join("zoxtool"), "#!/bin/sh\necho ran\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(bin.join("zoxtool"), mode).unwrap();
        // A thread of this test binary may have forked while the script was open for writing:
        // wait until it can be executed (ETXTBSY).
        while Command::new(bin.join("zoxtool")).output().is_err() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let host = std::env::var_os("PATH").unwrap();
    let path = std::iter::once(bin.clone()).chain(std::env::split_paths(&host));
    let path = std::env::join_paths(path).unwrap();
    let run = |args: &[&str]| {
        let o = command(env!("CARGO_BIN_EXE_zox"))
            .args(args)
            .current_dir(dir.path())
            .env("PATH", &path)
            .output()
            .unwrap();
        assert_eq!(code(&o), Some(0), "{args:?}");
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (text(&o.stdout), text(&o.stderr))
    };
    let (out, err) = run(&["run", "t"]);
    // Once in each task's output, and once for the family after the summary.
    let in_task = "warning: zoxtool isn't in the task's environment; running ";
    assert_eq!(out.matches(in_task).count(), 2, "{out}");
    assert_eq!(out.matches("isn't in").count(), 2, "{out}");
    let at_end = "zox: warning: zoxtool isn't in the environment of t; ";
    assert_eq!(err.matches(at_end).count(), 1, "{err}");
    assert_eq!(err.lines().count(), 2, "{err}");
    let found = bin.join("zoxtool").display().to_string();
    assert!(err.contains(&found), "{found}: {err}");
    assert!(err.contains("external = [\"zoxtool\"]"), "{err}");

    let mut quiet = vec!["allowed", "host"];
    if cfg!(unix) {
        quiet.push("path");
    }
    for t in quiet {
        let (out, err) = run(&["run", t]);
        assert!(out.contains("ran"), "{t}: {out}");
        assert!(
            !out.contains("isn't in") && err.is_empty(),
            "{t}: {out}{err}"
        );
    }
}
