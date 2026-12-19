//! Host tasks running Node tools through `npx`. These need Node and `npx` on `PATH`.

#[allow(dead_code)]
mod common;

use common::{command, npx_project};
use std::path::Path;

/// Runs `zox run` in `dir` and checks that it passed.
fn run(dir: &Path) {
    let o = command(env!("CARGO_BIN_EXE_zox"))
        .arg("run")
        .current_dir(dir)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn npx_hands_a_tool_awkward_args_unchanged() {
    let dir = npx_project(
        "[tasks.t]\nruntime = \"host\"\n\
         commands = [[\"npx\", \"--yes\", \"./tool\", \"a b.md\", \"%OS%.md\", \"x&y\"]]\n",
    );
    run(dir.path());
    let argv = std::fs::read_to_string(dir.path().join("argv.json")).unwrap();
    assert_eq!(argv, r#"["a b.md","%OS%.md","x&y"]"#);
}

#[test]
fn two_tasks_run_one_npx_tool_on_a_cold_cache_at_once() {
    let task = |id| {
        format!(
            "[tasks.{id}]\nruntime = \"host\"\n\
             commands = [[\"npx\", \"--yes\", \"markdownlint-cli2@0.25.0\", \"README.md\"]]\n"
        )
    };
    let dir = npx_project(&format!("{}\n{}", task("a"), task("b")));
    std::fs::write(dir.path().join("README.md"), "# T\n").unwrap();
    run(dir.path());
}
