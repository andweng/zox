use clap::Parser;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use zox::cli::{CacheCmd, Cli, Cmd, Format, RunArgs, Selection};
use zox::exec::{self, RunOpts};
use zox::ir::TaskGraph;
use zox::sched::Outcome;
use zox::{config, emit, select, term};

fn main() -> ExitCode {
    // A shell asking for completions gets them, and zox exits before anything else prints.
    clap_complete::CompleteEnv::with_factory(zox::cli::completing)
        .var("ZOX_COMPLETE")
        .complete();
    match args().and_then(|(left, posargs)| run(parse(left)?, posargs)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("zox: error: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// Splits the command line at its first `--`: clap parses what comes before, and what comes
/// after is the posargs, untouched.
fn args() -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let mut args = std::env::args_os()
        .map(|a| {
            a.into_string()
                .map_err(|a| anyhow::anyhow!("argument {a:?} is not UTF-8"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let posargs = match args.iter().skip(1).position(|a| a == "--") {
        Some(i) => {
            let rest = args.split_off(i + 2);
            args.pop();
            rest
        }
        None => vec![],
    };
    Ok((args, posargs))
}

/// Parses `zox`'s own arguments. clap's tip for an unknown long flag, `-- --check`, would pass
/// it to the default tasks as posargs, so such a flag gets `zox`'s grammar instead.
fn parse(args: Vec<String>) -> anyhow::Result<Cli> {
    Cli::try_parse_from(args).or_else(|e| match e.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(a))
            if e.kind() == ErrorKind::UnknownArgument && a.starts_with("--") =>
        {
            anyhow::bail!(
                "unexpected argument {a}: zox's own flags go before the first target, and \
                 task options go after their target (`zox run TARGET {a}`)"
            )
        }
        _ => e.exit(),
    })
}

fn root() -> anyhow::Result<PathBuf> {
    config::find_root(&std::env::current_dir()?)
}

/// The plan the selection asks for, or `None` once `TARGET --help` has printed its options.
fn plan(root: &Path, s: &Selection, posargs: Vec<String>) -> anyhow::Result<Option<TaskGraph>> {
    let p = config::parse(root)?;
    let r = select::request(&s.targets, s.matrix.clone(), posargs, &p)?;
    if let Some(name) = &r.help {
        // A set's help is each of its families' in turn.
        let families = match p.set(name) {
            Some(_) => p.members(name),
            None => vec![name.as_str()],
        };
        let mut out = String::new();
        for family in families {
            let lines = indented(p.options(family));
            out += &match lines.is_empty() {
                true => format!("{family} takes no options\n"),
                false => format!("{family} options:\n{lines}"),
            };
        }
        emit(&out)?;
        return Ok(None);
    }
    let g = select::plan(&p, &r, &zox::cond::Host::current())?;
    config::require_inputs(&g, root)?;
    Ok(Some(g))
}

/// A family's option usage lines, each indented two spaces.
fn indented(decls: &indexmap::IndexMap<String, zox::options::OptDecl>) -> String {
    zox::options::usage(decls)
        .iter()
        .map(|l| format!("  {l}\n"))
        .collect()
}

fn run(cli: Cli, posargs: Vec<String>) -> anyhow::Result<ExitCode> {
    match cli.cmd {
        Some(Cmd::List) => {
            if !posargs.is_empty() {
                anyhow::bail!("zox list takes no arguments after `--`");
            }
            let p = config::parse(&root()?)?;
            let (host, mut seen) = (zox::cond::Host::current(), Default::default());
            let mut out = String::new();
            for name in p.names() {
                // A set: its entries as typed, less those a condition drops on this host.
                if let Some(s) = p.set(name) {
                    let entries: Vec<String> = s
                        .entries
                        .iter()
                        .filter(|e| {
                            e.applies(&host, &mut seen)
                                && (p.set(&e.name).is_none()
                                    || !p
                                        .expand(&e.name, &Default::default(), &host, &mut seen)
                                        .is_empty())
                        })
                        .map(|e| p.typed(e))
                        .collect();
                    let entries = match entries.is_empty() {
                        true => "nothing on this host".to_string(),
                        false => entries.join(", "),
                    };
                    out.push_str(&format!("{name} (set): {entries}\n"));
                    continue;
                }
                // A family: its cells, with its options under the first.
                for (i, c) in p.cells().filter(|c| &c.family == name).enumerate() {
                    let mark = if p.is_default(&c.id, &host, &mut seen) {
                        " (default)"
                    } else {
                        ""
                    };
                    out.push_str(&format!("{}{mark}\n", c.id));
                    if i == 0 {
                        out.push_str(&indented(p.options(name)));
                    }
                }
            }
            emit(&out)?;
        }
        Some(Cmd::Graph(args)) => {
            if let Some(g) = plan(&root()?, &args.selection, posargs)? {
                emit(&match args.format {
                    Format::Json => g.to_json()?,
                    Format::Dot => dot(&g),
                })?;
            }
        }
        Some(Cmd::Cache { cmd }) => {
            if !posargs.is_empty() {
                anyhow::bail!("zox cache takes no arguments after `--`");
            }
            let base = zox::cache::base()?;
            match cmd {
                CacheCmd::List => emit(&zox::cache::listing(&base)?)?,
                CacheCmd::Clean { projects } => return cache_clean(&base, &projects),
            }
        }
        Some(Cmd::Init(args)) => {
            if !posargs.is_empty() {
                anyhow::bail!("zox init takes no arguments after `--`");
            }
            return zox::scaffold::init(&std::env::current_dir()?, args.zox_toml);
        }
        Some(Cmd::Add(args)) => {
            return zox::scaffold::add(&std::env::current_dir()?, &args.name, &posargs);
        }
        Some(Cmd::Ci(args)) => {
            let Some(host) = args.host else {
                anyhow::bail!(
                    "zox ci needs a host: `zox ci github` or `zox ci gitlab`; a task or set named \
                     ci runs with `zox run ci`"
                );
            };
            if !posargs.is_empty() {
                anyhow::bail!("zox ci takes no arguments after `--`");
            }
            return zox::ci::main(&std::env::current_dir()?, host);
        }
        Some(Cmd::Dev(args)) => return zox::dev::main(&args, &posargs),
        Some(Cmd::Run(args)) => return run_tasks(&args, posargs),
        None => return run_tasks(&cli.run, posargs),
    }
    Ok(ExitCode::SUCCESS)
}

/// Removes the named projects' cache entries, or the current project's. Every name must have an
/// entry, checked before anything is removed; exits 1 if a run is using one.
fn cache_clean(base: &Path, projects: &[PathBuf]) -> anyhow::Result<ExitCode> {
    use zox::cache::{bytes, entries, remove, shown, size};
    let cwd = std::env::current_dir()?;
    let wanted = match projects {
        [] => vec![zox::sys::real_path(&root()?)?],
        named => named
            .iter()
            .map(|p| zox::sys::real_path(&cwd.join(p)).unwrap_or_else(|_| cwd.join(p)))
            .collect(),
    };
    // Only the entries it removes are sized: sizing every entry can take a while.
    let listed = entries(base)?;
    let mut doomed = vec![];
    for w in &wanted {
        let found: Vec<_> = listed
            .iter()
            .filter(|(_, project)| project.as_ref() == Some(w))
            .collect();
        if found.is_empty() && !projects.is_empty() {
            anyhow::bail!(
                "nothing is cached for {}; `zox cache list` shows what is",
                shown(w)
            );
        }
        if found.is_empty() {
            emit(&format!("nothing is cached for {}\n", shown(w)))?;
        }
        doomed.extend(found);
    }
    let mut code = ExitCode::SUCCESS;
    for (dir, project) in doomed {
        let name = shown(project.as_ref().expect("matched by project"));
        let freed = bytes(dir);
        if remove(dir)? {
            emit(&format!("removed {name} ({})\n", size(freed)))?;
        } else {
            eprintln!("zox: {name} is in use by a running zox; its cache was left");
            code = ExitCode::from(1);
        }
    }
    Ok(code)
}

/// Exits 0 when every node passed, else 1.
fn run_tasks(args: &RunArgs, posargs: Vec<String>) -> anyhow::Result<ExitCode> {
    let root = root()?;
    let Some(g) = plan(&root, &args.selection, posargs)? else {
        return Ok(ExitCode::SUCCESS);
    };
    // An interactive task needs the terminal to itself.
    let interactive = g.tasks.values().any(|t| t.interactive);
    let o = RunOpts {
        pool: g.provenance.cpus,
        limit: args.parallel.map_or(usize::MAX, NonZeroUsize::get),
        fail_fast: args.fail_fast,
        live: !args.verbose && !interactive && term::usable(),
        tail: args.tail,
        cache: zox::cache::entry(&zox::cache::base()?, &root)?,
        step_summary: std::env::var_os("GITHUB_STEP_SUMMARY")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let report = rt.block_on(exec::run(&g, &root, &o));
    // Don't wait for a provisioning-lock wait that Ctrl+C abandoned.
    rt.shutdown_background();
    let report = match report {
        Err(e) => match e.downcast_ref::<exec::Interrupted>() {
            Some(&exec::Interrupted(cause)) => zox::sys::end_by(cause),
            None => return Err(e),
        },
        Ok(report) => report,
    };
    if let Some(cause) = report.signal {
        zox::sys::end_by(cause);
    }
    let passed = report.tasks.iter().all(|t| t.outcome == Outcome::Passed);
    Ok(if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// IDs need no DOT escaping: none contains `"`, `\`, or a control character.
fn dot(g: &TaskGraph) -> String {
    let mut out = String::from("digraph zox {\n");
    for id in g.builds.keys().chain(g.tasks.keys()) {
        out.push_str(&format!("  \"{id}\";\n"));
    }
    for id in g.builds.keys().chain(g.tasks.keys()) {
        for dep in g.deps(id) {
            out.push_str(&format!("  \"{dep}\" -> \"{id}\";\n"));
        }
    }
    out.push_str("}\n");
    out
}
