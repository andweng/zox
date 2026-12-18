//! The command line: `zox`'s commands, flags and their help, which the docs' command-line
//! page is generated from.

use clap::{Args, Parser, Subcommand, ValueEnum};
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

#[derive(Subcommand)]
pub enum CacheCmd {
    /// List every project with a cache, the disk space it uses, and when a run last used it.
    List,
    /// Remove the current project's cache, or each named project's.
    Clean {
        /// A project directory, as `zox cache list` shows it; the project need not exist.
        #[arg(value_name = "PROJECT")]
        projects: Vec<PathBuf>,
    },
}

#[derive(Args)]
pub struct Selection {
    /// Task families or exact task IDs, each followed by its options (`TARGET --help` lists
    /// them); defaults to tasks with `default = true`. Arguments after `--` go to `{posargs}`.
    #[arg(trailing_var_arg = true, value_name = "TARGET [OPTION]...")]
    pub targets: Vec<String>,
    /// Matrix filter, repeatable: values for one key are ORed, keys are ANDed.
    #[arg(short = 'm', value_name = "KEY=VALUE")]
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
    #[arg(long, value_name = "DIR")]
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
