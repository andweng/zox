//! The command line: `zox`'s commands, flags and their help, which the docs' command-line
//! page is generated from.

use crate::options::Kind;
use clap::{Args, Parser, Subcommand, ValueEnum, ValueHint};
use clap_complete::engine::{ArgValueCompleter, CompletionCandidate};
use std::ffi::OsStr;
use std::num::NonZeroUsize;
use std::path::PathBuf;

/// A uv-native Python task runner that resolves its plan before running anything.
#[derive(Parser)]
#[command(name = "zox", version, args_conflicts_with_subcommands = true)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Option<Cmd>,
    #[command(flatten)]
    pub run: RunArgs,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Run the selected tasks (the default command).
    Run(RunArgs),
    /// Write tasks for the tools in the project's dependency groups.
    Init(InitArgs),
    /// Add a task that runs COMMAND, given after `--`.
    #[command(override_usage = "zox add <NAME> -- <COMMAND>...")]
    Add(AddArgs),
    /// Write a CI pipeline that runs the project's default tasks.
    #[command(override_usage = "zox ci <github|gitlab>")]
    Ci(CiArgs),
    /// List every task in declaration order.
    List,
    /// Print the exact plan `run` would execute.
    Graph(GraphArgs),
    /// Build the project's dev environment (.venv by default) from the choices in [dev].
    #[command(disable_help_flag = true)]
    Dev(DevArgs),
    /// List or remove the environments zox has built for your projects.
    Cache {
        #[command(subcommand)]
        cmd: CacheCmd,
    },
}

#[derive(Args)]
pub struct InitArgs {
    /// Write zox.toml beside pyproject.toml instead of a [tool.zox] table.
    #[arg(long)]
    pub zox_toml: bool,
}

#[derive(Args)]
pub struct AddArgs {
    /// The task's name.
    pub name: String,
}

#[derive(Args)]
pub struct CiArgs {
    /// Where the pipeline runs.
    // Optional here so that `main` can say what a bare `zox ci` is, to a project with a task `ci`.
    #[arg(value_enum)]
    pub host: Option<CiHost>,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub enum CiHost {
    /// GitHub Actions, in .github/workflows/zox.yml.
    Github,
    /// GitLab CI/CD, in .gitlab-ci.yml; if that exists, print the job to add to it.
    Gitlab,
}

#[derive(Subcommand)]
pub enum CacheCmd {
    /// List every project with a cache, the disk space it uses, and when a run last used it.
    List,
    /// Remove the current project's cache, or each named project's.
    Clean {
        /// A project directory, as `zox cache list` shows it; the project need not exist.
        #[arg(value_name = "PROJECT", value_hint = ValueHint::DirPath)]
        projects: Vec<PathBuf>,
    },
}

#[derive(Args)]
pub struct Selection {
    /// Task families, task IDs or sets, each followed by its options (`TARGET --help` lists
    /// them); defaults to tasks with `default = true`. Arguments after `--` go to `{posargs}`.
    #[arg(
        trailing_var_arg = true,
        value_name = "TARGET [OPTION]...",
        add = ArgValueCompleter::new(targets)
    )]
    pub targets: Vec<String>,
    /// Matrix filter, repeatable: values for one key are ORed, keys are ANDed.
    #[arg(short = 'm', value_name = "KEY=VALUE", add = ArgValueCompleter::new(matrix))]
    pub matrix: Vec<String>,
}

#[derive(Args)]
pub struct RunArgs {
    #[command(flatten)]
    pub selection: Selection,
    /// The most tasks to run at once (default: as many as the CPU pool fits).
    #[arg(long, value_name = "N")]
    pub parallel: Option<NonZeroUsize>,
    /// Cancel running tasks and start no more after the first failure.
    #[arg(long)]
    pub fail_fast: bool,
    /// Output lines under each running task in the live display (0 for none).
    #[arg(long, value_name = "N", default_value_t = 5)]
    pub tail: usize,
    /// Stream every output line with a task prefix instead of the live display.
    #[arg(long)]
    pub verbose: bool,
}

#[derive(Args)]
pub struct DevArgs {
    /// Build in DIR, this once, instead of .venv or $UV_PROJECT_ENVIRONMENT.
    #[arg(long, value_name = "DIR", value_hint = ValueHint::DirPath)]
    pub path: Option<PathBuf>,
    /// Ask for every option again instead of reusing the answers saved in .zox/dev.toml.
    #[arg(long)]
    pub ask: bool,
    /// The options [dev] declares (`zox dev --help` lists them).
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "--OPTION VALUE"
    )]
    pub options: Vec<String>,
}

#[derive(Args)]
pub struct GraphArgs {
    #[command(flatten)]
    pub selection: Selection,
    /// What to print: the plan as JSON, or its dependency graph as Graphviz DOT.
    #[arg(long, value_enum, default_value_t = Format::Json)]
    pub format: Format,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Format {
    Json,
    Dot,
}

/// The project zox would run in, for tab completion: `None` outside one, or if its config has
/// an error.
fn project() -> Option<crate::config::Project> {
    let root = crate::config::find_root(&std::env::current_dir().ok()?).ok()?;
    crate::config::parse(&root).ok()
}

/// The words before the one being completed, after `zox`: the shell sends `zox -- zox WORDS`,
/// with the index of the current word if it may not be the last.
fn words_before() -> Vec<String> {
    let words: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .skip_while(|a| a != "--")
        .skip(2)
        .collect();
    // The index counts `zox` too; without one, the current word is the last.
    let index = std::env::var("_CLAP_COMPLETE_INDEX").ok();
    let current = match index.and_then(|i| i.parse::<usize>().ok()) {
        Some(i) => i.saturating_sub(1),
        None => words.len().saturating_sub(1),
    };
    // bash splits a word at each `=`, as `test[python`, `=`, `3.12]`: join it back.
    let (mut before, mut glue) = (Vec::<String>::new(), false);
    for w in words.into_iter().take(current) {
        match before.last_mut() {
            Some(last) if glue || w == "=" => {
                last.push_str(&w);
                glue = w == "=";
            }
            _ => before.push(w),
        }
    }
    before
}

/// The matrix key whose value is being completed, when bash split `-m KEY=VALUE` at the `=`:
/// the word before is `-m`, then `KEY=` or, with nothing after the `=`, `KEY`.
fn split_key(before: &[String]) -> Option<&str> {
    let [.., m, pair] = before else { return None };
    let key = pair
        .strip_suffix('=')
        .or((!pair.contains('=')).then_some(pair))?;
    (m == "-m").then_some(key)
}

/// The command line as tab completion sees it. After a target, or in bash's split `-m KEY=`,
/// zox's own flags and commands would be an error, so they are hidden there.
/// ponytail: clap still offers a hidden flag when it is the only match (`--f` gives
/// `--fail-fast`); filter the engine's candidates ourselves if that misleads.
pub fn completing() -> clap::Command {
    let cmd = <Cli as clap::CommandFactory>::command();
    let Some(p) = project() else { return cmd };
    let before = words_before();
    // `TARGET --help` lists a task's options; after `-m KEY=` it would be a value.
    let splitting = split_key(&before).is_some();
    if !splitting && !before.iter().any(|w| p.target_options(w).is_some()) {
        return cmd;
    }
    let hide = |c: clap::Command| {
        c.mut_args(|a| {
            if a.get_id() == "targets" {
                a
            } else {
                a.hide(true)
            }
        })
        .disable_help_flag(splitting)
    };
    let cmd = hide(cmd)
        .disable_help_subcommand(true)
        .disable_version_flag(true);
    ["run", "graph"]
        .into_iter()
        .fold(cmd, |c, name| c.mut_subcommand(name, hide))
        .mut_subcommands(|c| c.hide(true))
}

/// The `candidates` that start with `current`.
fn starting(current: &str, candidates: Vec<CompletionCandidate>) -> Vec<CompletionCandidate> {
    let keep = |c: &CompletionCandidate| c.get_value().to_string_lossy().starts_with(current);
    candidates.into_iter().filter(keep).collect()
}

/// A target's completions: the project's task families, or the options of the last one named,
/// or a choice option's choices after the option.
fn targets(current: &OsStr) -> Vec<CompletionCandidate> {
    let (Some(p), Some(current)) = (project(), current.to_str()) else {
        return vec![];
    };
    let before = words_before();
    if before.iter().any(|w| w == "--") {
        return vec![];
    }
    // bash splits `-m KEY=VALUE` at the `=`, which makes the value look like a target.
    if let Some(key) = split_key(&before) {
        let values = pairs(&p).into_iter().filter(|(k, _)| k == key);
        return starting(current, values.map(|(_, v)| v.into()).collect());
    }
    let named = before.iter().rev().find_map(|w| p.target_options(w));
    if let Some(decls) = named {
        let option = before.last().and_then(|w| decls.get(w.strip_prefix("--")?));
        if let Some(d) = option.filter(|d| d.kind != Kind::Flag) {
            let choices = match &d.kind {
                Kind::Choice(c) => c.iter().map(CompletionCandidate::new).collect(),
                _ => vec![],
            };
            return starting(current, choices);
        }
        if current.starts_with('-') {
            let mut flags = vec![];
            for (name, d) in &decls {
                let help = d.help.clone().map(Into::into);
                flags.push(CompletionCandidate::new(format!("--{name}")).help(help));
                if d.kind == Kind::Flag {
                    flags.push(CompletionCandidate::new(format!("--no-{name}")));
                }
            }
            return starting(current, flags);
        }
    }
    starting(
        current,
        p.names().iter().map(CompletionCandidate::new).collect(),
    )
}

/// A matrix filter's completions: every `KEY=VALUE` the project's tasks have.
fn matrix(current: &OsStr) -> Vec<CompletionCandidate> {
    let (Some(p), Some(current)) = (project(), current.to_str()) else {
        return vec![];
    };
    let pairs = pairs(&p)
        .into_iter()
        .map(|(k, v)| format!("{k}={v}").into());
    starting(current, pairs.collect())
}

/// Every matrix key and value the project's tasks have, sorted.
fn pairs(p: &crate::config::Project) -> std::collections::BTreeSet<(String, String)> {
    p.cells().flat_map(|c| c.params.clone()).collect()
}
