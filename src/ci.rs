//! `zox ci`: a pipeline for GitHub Actions or GitLab CI/CD that runs the project's default tasks.

use crate::cli::CiHost;
use crate::cond::Host;
use crate::ir::{Runtime, TaskGraph};
use crate::scaffold::{LOCK_NOTE, and, near};
use anyhow::{Context, bail};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::ExitCode;

const WORKFLOW: &str = ".github/workflows/zox.yml";
const PIPELINE: &str = ".gitlab-ci.yml";

/// The GitHub workflow, with a comment that names `tools`, the programs host tasks start.
/// `exec` hands zox the signal of a cancelled job, which GitHub sends only to the step's shell.
pub fn github(tools: &[String]) -> String {
    let comment = match tools {
        [] => String::new(),
        t => format!(
            "      # Install the tools your host tasks run here: {}\n",
            t.join(", ")
        ),
    };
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
{comment}      - run: exec uvx zox@{}
"#,
        env!("CARGO_PKG_VERSION")
    )
}

/// The GitLab pipeline: when it runs, then `gitlab_job`.
pub fn gitlab(tools: &[String]) -> String {
    let rules = r#"workflow:
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH

"#;
    rules.to_string() + &gitlab_job(tools)
}

/// The GitLab job. It keeps no cache: GitLab caches only paths inside the project, where uv's
/// cache would end up in the project's own source distribution.
pub fn gitlab_job(tools: &[String]) -> String {
    let comment = match tools {
        [] => String::new(),
        t => format!(
            "    # Install the tools your host tasks run here, too: {}\n",
            t.join(", ")
        ),
    };
    format!(
        r#"zox:
  image: ghcr.io/astral-sh/uv:trixie-slim
  variables:
    FORCE_COLOR: "1"
  before_script:
{comment}    - apt-get update -qq && apt-get install -qq -y --no-install-recommends git ca-certificates
  script:
    - uvx zox@{}
  artifacts:
    when: always
    paths:
      - .zox/logs/*/report.json
    reports:
      junit: .zox/logs/*/junit.xml
"#,
        env!("CARGO_PKG_VERSION")
    )
}

/// The programs the plan's host tasks start, each once, in plan order: not uv, which the job
/// has, nor a path, which is a script of the project's or a place on this machine. A name goes
/// into a YAML comment, so one that could end the comment is left out.
pub fn host_tools(g: &TaskGraph) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let hosts = g.tasks.values().filter(|t| t.runtime == Runtime::Host);
    for p in hosts
        .flat_map(|t| &t.commands)
        .filter_map(|c| c.argv.first())
    {
        let named = p.chars().all(|c| c == ' ' || c.is_ascii_graphic());
        if named && !matches!(&p[..], "uv" | "uvx") && !p.contains(['/', '\\']) && !out.contains(p)
        {
            out.push(p.clone());
        }
    }
    out
}

/// The machine the pipeline's job runs on, for the plan: this one's variables stay, since the job
/// may be given them too.
fn job(host: CiHost) -> Host {
    let own = match host {
        CiHost::Github => "GITHUB_ACTIONS",
        CiHost::Gitlab => "GITLAB_CI",
    };
    let mut env = Host::current().env;
    env.extend(["CI", own].map(|k| (k.to_string(), "true".into())));
    Host {
        env,
        os: "linux".into(),
        arch: "x86_64".into(),
    }
}

/// `zox ci HOST`: checks that the default tasks plan, then writes the host's file at the
/// project's root. It never replaces one: GitHub's is an error, and a GitLab pipeline, which has
/// to be one file, gets the job printed.
pub fn main(cwd: &Path, host: CiHost) -> anyhow::Result<ExitCode> {
    let root = crate::config::find_root(cwd)?;
    let p = crate::config::parse(&root)?;
    let r = crate::select::request(&[], vec![], vec![], &p)?;
    let g = crate::select::plan(&p, &r, &job(host))
        .context("cannot plan the job, which runs on Linux with `CI` set")?;
    crate::config::require_pyproject(&g, &root)?;
    let repo = root.ancestors().find(|d| d.join(".git").exists());
    if let Some(repo) = repo.filter(|d| *d != root) {
        bail!(
            "zox ci writes a pipeline only for a project at the root of its repository, and this \
             one is below {}; https://zox.sh/how-to/ci/ shows how to write one",
            repo.display()
        );
    }

    let tools = host_tools(&g);
    let mut notes = String::new();
    if !tools.is_empty() {
        let place = match host {
            CiHost::Github => "runner",
            CiHost::Gitlab => "job's image",
        };
        let them = if tools.len() == 1 { "it" } else { "them" };
        notes += &format!(
            "Your host tasks run {}; if the {place} doesn't have {them}, install {them} where the \
             comment says.\n",
            and(&tools)
        );
    }
    if crate::config::require_lock(&g, &root).is_err() {
        notes += LOCK_NOTE;
    }

    let (name, text, runs, request) = match host {
        CiHost::Github => (
            WORKFLOW,
            github(&tools),
            "pull request and every push to main or master",
            "pull request",
        ),
        CiHost::Gitlab => (
            PIPELINE,
            gitlab(&tools),
            "merge request and every push to the default branch",
            "merge request",
        ),
    };
    let (file, shown) = (root.join(name), near(&root, cwd, name));
    let shown = shown.display();
    let cannot = || format!("cannot write {}", file.display());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).with_context(cannot)?;
    }
    let mut new = match std::fs::File::create_new(&file) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::AlreadyExists && host == CiHost::Gitlab => {
            eprint!(
                "{shown} already exists, so zox left it alone. Add this job to it.\n\
                 If your pipeline sets its own `stages`, give the job one of them with `stage:`.\n\
                 If your jobs have `rules:` of their own to run for merge requests, give it the \
                 same ones.\n{notes}"
            );
            crate::emit(&gitlab_job(&tools))?;
            return Ok(ExitCode::SUCCESS);
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            bail!("{shown} already exists; zox ci won't change it")
        }
        Err(e) => return Err(e).with_context(cannot),
    };
    new.write_all(text.as_bytes()).with_context(cannot)?;
    crate::emit(&format!(
        "Wrote {shown}. It runs `zox` on every {runs}.\n{notes}\
         Commit the file, push it, and open a {request} to try it.\n"
    ))?;
    Ok(ExitCode::SUCCESS)
}
