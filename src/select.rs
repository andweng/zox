//! Selection: targets and `-m` filters pick roots; their dependency
//! closure joins them unfiltered, and each reached task is resolved once.

use crate::cond::Host;
use crate::config::{Cell, Project, add_builds};
use crate::ir::{DependencyRef, InputProvenance, OptionValue, TaskGraph, TaskSpec, topo_order};
use crate::options::{self, Kind, OptDecl};
use anyhow::{Context, bail};
use indexmap::IndexMap;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

/// `-m key=value` filters: values for one key are ORed, keys are ANDed.
pub type Filters = BTreeMap<String, BTreeSet<String>>;

pub fn parse_filters(args: &[String]) -> anyhow::Result<Filters> {
    let mut f = Filters::new();
    for arg in args {
        let (k, v) = arg
            .split_once('=')
            .with_context(|| format!("-m {arg:?} must be key=value"))?;
        f.entry(k.to_string()).or_default().insert(v.to_string());
    }
    Ok(f)
}

fn show(f: &Filters) -> String {
    let parts: Vec<String> = f
        .iter()
        .flat_map(|(k, vs)| vs.iter().map(move |v| format!("-m {k}={v}")))
        .collect();
    parts.join(" ")
}

/// A target named on the command line, with the options given after it.
pub struct Target {
    pub name: String,
    pub options: BTreeMap<String, String>,
}

/// What the command line asks for: targets (none means the default set), `-m` filters, and
/// the arguments after `--`.
pub struct Request {
    pub targets: Vec<Target>,
    pub filters: Filters,
    pub posargs: Vec<String>,
    /// The family or set whose options `TARGET --help` asked for.
    pub help: Option<String>,
}

/// `zox`'s own long flags, which go before the first target.
const OWN_FLAGS: [&str; 4] = ["parallel", "fail-fast", "verbose", "format"];

/// Reads `TARGET OPTION*`, repeated, from the tokens after `zox`'s own flags. Options
/// bind to the target before them, or after a set, to each of its tasks that declares them;
/// `-m K=V` and `-mK=V` may appear anywhere. A repeated option keeps its last value.
pub fn request(
    tokens: &[String],
    mut filters: Vec<String>,
    posargs: Vec<String>,
    p: &Project,
) -> anyhow::Result<Request> {
    let (mut targets, mut help) = (Vec::<Target>::new(), None);
    let mut it = tokens.iter();
    while let Some(tok) = it.next() {
        if tok == "-m" {
            filters.push(it.next().context("-m needs KEY=VALUE")?.clone());
        } else if let Some(f) = tok.strip_prefix("-m") {
            filters.push(f.to_string());
        } else if !tok.starts_with('-') {
            if p.target_options(tok).is_none() {
                bail!("{tok:?} is not a task ID, family or set (see `zox list`)");
            }
            targets.push(Target {
                name: tok.clone(),
                options: BTreeMap::new(),
            });
        } else {
            let Some(t) = targets.last_mut() else {
                bail!("{tok} must follow a target");
            };
            let set = p.set(&t.name).is_some();
            let family = p
                .cell(&t.name)
                .map_or(t.name.as_str(), |c| c.family.as_str());
            if tok == "--help" || tok == "-h" {
                help = Some(family.to_string());
                continue;
            }
            // After a set, a name its tasks declare differently has no one way to parse.
            if set && let Some(o) = tok.strip_prefix("--") {
                let name = o.split_once('=').map_or(o, |(n, _)| n);
                p.set_option(&t.name, name)?;
                p.set_option(&t.name, name.strip_prefix("no-").unwrap_or(name))?;
            }
            let decls = p.target_options(&t.name).context("a known target")?;
            let Some((name, value)) = option_flag(tok, &mut it, &decls)? else {
                let shown = tok.split_once('=').map_or(tok.as_str(), |(n, _)| n);
                let hint = if OWN_FLAGS.contains(&shown.strip_prefix("--").unwrap_or("")) {
                    "; zox's own flags go before the first target"
                } else if !tok.starts_with("--") {
                    "; arguments for the commands go after `--`"
                } else {
                    ""
                };
                let what = match set {
                    true => format!("no task in set {family} has option {shown}"),
                    false => format!("task {family} has no option {shown}"),
                };
                bail!("{what} (see `zox run {family} --help`){hint}");
            };
            t.options.insert(name, value);
        }
    }
    Ok(Request {
        targets,
        filters: parse_filters(&filters)?,
        posargs,
        help,
    })
}

/// One of `decls` set by `tok`: `--NAME VALUE` (the value taken from `rest`), `--NAME=VALUE`,
/// `--FLAG` or `--no-FLAG`. `None` when `tok` names no declared option.
pub fn option_flag(
    tok: &str,
    rest: &mut std::slice::Iter<'_, String>,
    decls: &IndexMap<String, OptDecl>,
) -> anyhow::Result<Option<(String, String)>> {
    let (name, inline) = match tok.strip_prefix("--").map(|o| o.split_once('=')) {
        Some(Some((n, v))) => (n, Some(v.to_string())),
        Some(None) => (&tok[2..], None),
        None => return Ok(None),
    };
    let (name, value) = match (decls.get(name).map(|d| &d.kind), inline) {
        (Some(_), Some(v)) => (name, v),
        (Some(Kind::Flag), None) => (name, "true".into()),
        (Some(_), None) => match rest.next() {
            Some(v) if !v.starts_with('-') => (name, v.clone()),
            _ => bail!("--{name} needs a value; write --{name}=VALUE"),
        },
        (None, None)
            if name
                .strip_prefix("no-")
                .and_then(|n| decls.get(n))
                .is_some_and(|d| d.kind == Kind::Flag) =>
        {
            (&name[3..], "false".into())
        }
        _ => return Ok(None),
    };
    Ok(Some((name.to_string(), value)))
}

/// A cell a target picks, with the option values it was given and where they came from.
struct Pick<'a> {
    cell: &'a Cell,
    options: BTreeMap<String, OptionValue>,
    /// `command line`, or `set NAME`, for errors.
    from: String,
}

/// The plan to run: the roots the request picks, then their dependency
/// closure, each task resolved once, in plan order. Only roots receive the posargs.
pub fn plan(p: &Project, r: &Request, host: &Host) -> anyhow::Result<TaskGraph> {
    let mut g = TaskGraph {
        provenance: InputProvenance {
            os: host.os.clone(),
            arch: host.arch.clone(),
            cpus: std::thread::available_parallelism().map_or(1, NonZeroUsize::get),
            posargs: r.posargs.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let from = || "command line".to_string();
    let cells = |name: &str| -> Vec<&Cell> {
        match p.cell(name) {
            Some(c) => vec![c],
            None => p.cells().filter(|c| c.family == name).collect(),
        }
    };
    let groups: Vec<(String, Vec<Pick>)> = if r.targets.is_empty() {
        let seen = &mut g.provenance;
        let defaults: Vec<&Cell> = p
            .cells()
            .filter(|c| p.is_default(&c.id, host, seen))
            .collect();
        let pick = |cell| Pick {
            cell,
            options: BTreeMap::new(),
            from: from(),
        };
        if r.filters.is_empty() {
            vec![(
                "the default tasks".into(),
                defaults.into_iter().map(pick).collect(),
            )]
        } else {
            // A bare `-m` moves each default cell along the filtered keys, keeping its other
            // values, and each default family must then match, as a named target must.
            let mut families: Vec<&str> = Vec::new();
            for d in &defaults {
                if !families.contains(&d.family.as_str()) {
                    families.push(&d.family);
                }
            }
            let moved = |c: &Cell| {
                defaults.iter().any(|d| {
                    d.family == c.family
                        && c.params
                            .iter()
                            .all(|(k, v)| r.filters.contains_key(k) || d.params.get(k) == Some(v))
                })
            };
            families
                .into_iter()
                .map(|fam| {
                    let cells = p.cells().filter(|c| c.family == fam && moved(c));
                    (fam.to_string(), cells.map(pick).collect())
                })
                .collect()
        }
    } else {
        let mut groups = Vec::new();
        for t in &r.targets {
            let given: BTreeMap<_, _> = t
                .options
                .iter()
                .map(|(k, v)| {
                    let (value, source) = (v.clone(), "cli".into());
                    (k.clone(), OptionValue { value, source })
                })
                .collect();
            let picks: Vec<Pick> = if p.set(&t.name).is_some() {
                // A set is one target: its tasks as if typed, each with the options it reaches.
                let name = &t.name;
                if let Some(k) = t
                    .options
                    .keys()
                    .find(|k| !p.target_options(name).is_some_and(|o| o.contains_key(*k)))
                {
                    bail!("no task in set {name} has option --{k} (see `zox run {name} --help`)");
                }
                let leaves = p.expand(name, &given, host, &mut g.provenance);
                let picks: Vec<Pick> = leaves
                    .iter()
                    .flat_map(|l| {
                        cells(&l.name).into_iter().map(|cell| Pick {
                            cell,
                            options: l.options.clone(),
                            from: format!("set {}", l.via),
                        })
                    })
                    .collect();
                if picks.is_empty() {
                    bail!("set {name} has no tasks on this host");
                }
                picks
            } else {
                let group = cells(&t.name);
                let Some(c) = group.first() else {
                    bail!(
                        "{:?} is not a task ID, family or set (see `zox list`)",
                        t.name
                    );
                };
                let family = &c.family;
                if let Some(k) = t
                    .options
                    .keys()
                    .find(|k| !p.options(family).contains_key(*k))
                {
                    bail!("task {family} has no option --{k} (see `zox run {family} --help`)");
                }
                group
                    .into_iter()
                    .map(|cell| Pick {
                        cell,
                        options: given.clone(),
                        from: from(),
                    })
                    .collect()
            };
            groups.push((t.name.clone(), picks));
        }
        groups
    };

    let f = &r.filters;
    for key in f.keys() {
        if !groups
            .iter()
            .flat_map(|(_, picks)| picks)
            .any(|pk| pk.cell.params.contains_key(key))
        {
            bail!("-m {key}=...: no selected task has a matrix key {key:?}");
        }
    }
    let keep = |c: &Cell| {
        f.iter()
            .all(|(k, vs)| c.params.get(k).is_none_or(|v| vs.contains(v)))
    };
    // Options bind to tasks: a task reached twice must resolve to the same values both times.
    let mut roots: IndexMap<String, (BTreeMap<String, OptionValue>, String)> = IndexMap::new();
    for (name, group) in groups {
        if group.is_empty() {
            bail!("no task has default = true; name a task or family (see `zox list`)");
        }
        // Tasks without a key are kept, but those with it must leave one that matches, so a
        // typo in a set's `-m` can't quietly run only the tasks without the key.
        let has = |picks: &[Pick], k: &str| picks.iter().any(|pk| pk.cell.params.contains_key(k));
        let (kept, dropped): (Vec<Pick>, Vec<Pick>) =
            group.into_iter().partition(|pk| keep(pk.cell));
        if kept.is_empty() || f.keys().any(|k| has(&dropped, k) && !has(&kept, k)) {
            bail!("{name}: no task matches {}", show(f));
        }
        for pk in kept {
            let id = &pk.cell.id;
            let decls = p.options(&pk.cell.family);
            let b = options::resolve(decls, &pk.options, p.root(), host, &mut g.provenance)
                .with_context(|| format!("task {id}"))?;
            let Some((a, from_a)) = roots.get(id) else {
                roots.insert(id.clone(), (b, pk.from));
                continue;
            };
            let differ: Vec<&String> = a.keys().filter(|k| a[*k].value != b[*k].value).collect();
            if !differ.is_empty() {
                // Where each value came from: the set that pinned it, the command line (after a
                // set, maybe), or else the route that named the task.
                let show = |m: &BTreeMap<String, OptionValue>, route: &str| {
                    let kv: Vec<String> = differ
                        .iter()
                        .map(|k| {
                            let from = match m[*k].source.as_str() {
                                "cli" if route.starts_with("set ") => {
                                    format!("command line, after {route}")
                                }
                                "cli" => "command line".into(),
                                s => s
                                    .strip_prefix("set:")
                                    .map_or(route.into(), |s| format!("set {s}")),
                            };
                            format!("{k}={} ({from})", m[*k].value)
                        })
                        .collect();
                    kv.join(", ")
                };
                let hint = match from_a.starts_with("set ") != pk.from.starts_with("set ") {
                    true => "; options given after a set reach every task in it that declares them",
                    false => "",
                };
                bail!(
                    "{id} is named twice with different options: {} and {}{hint}",
                    show(a, from_a),
                    show(&b, &pk.from)
                );
            }
        }
    }

    let none = BTreeMap::new();
    let mut reached: BTreeMap<String, TaskSpec> = BTreeMap::new();
    let mut queue: Vec<String> = roots.keys().cloned().collect();
    while let Some(id) = queue.pop() {
        if reached.contains_key(&id) {
            continue;
        }
        let family = &p
            .cell(&id)
            .with_context(|| format!("{id:?} is not a task ID"))?
            .family;
        // A root takes its options as selected; a prerequisite keeps its defaults.
        let root = roots.get(&id);
        let options = match root {
            Some((o, _)) => o.clone(),
            None => options::resolve(p.options(family), &none, p.root(), host, &mut g.provenance)
                .with_context(|| format!("task {id}"))?,
        };
        let posargs = root.is_some().then_some(r.posargs.as_slice());
        let t = p.task(&id, options, posargs, host, &mut g.provenance)?;
        for dep in &t.depends_on {
            match dep {
                DependencyRef::Task(d) => queue.push(d.clone()),
                DependencyRef::Family(fam) => {
                    queue.extend(p.cells().filter(|c| &c.family == fam).map(|c| c.id.clone()))
                }
            }
        }
        reached.insert(id, t);
    }

    // Declaration order, so plan order breaks ties as it did before the walk.
    for c in p.cells() {
        if let Some(t) = reached.remove(&c.id) {
            g.tasks.insert(c.id.clone(), t);
        }
    }
    add_builds(&mut g)?;

    let mut out = TaskGraph {
        provenance: g.provenance.clone(),
        ..Default::default()
    };
    for id in topo_order(&g)? {
        if let Some(b) = g.builds.get(&id) {
            out.builds.insert(id, b.clone());
        } else {
            let t = &g.tasks[&id];
            for (n, cmd) in t.commands.iter().enumerate() {
                if cmd.argv.first().is_none_or(|a| a.is_empty()) {
                    bail!(
                        "task {id}: command {} has no executable; it takes the command from the arguments after `--`",
                        n + 1
                    );
                }
            }
            out.tasks.insert(id, t.clone());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cond::Host;
    use crate::config::parse;
    use crate::ir::CpuBudget;
    use std::num::NonZeroUsize;
    use std::path::PathBuf;
    use tempfile::TempDir;

    const FIXTURE: &str = r#"
[tool.zox.tasks.lint]
commands = [["ruff"]]

[tool.zox.tasks.test]
matrix = { python = ["3.11", "3.12"], django = ["4.2", "5.0"] }
depends_on = ["lint"]
commands = [["pytest", "{posargs}"]]

[tool.zox.tasks.docs]
default = false
depends_on = ["test"]
commands = [["sphinx"]]

[tool.zox.tasks.exec]
default = false
commands = [["{posargs}"]]

[tool.zox.tasks.exec2]
default = false
commands = [["{posargs}", ""]]
"#;

    fn filters(args: &[&str]) -> Filters {
        parse_filters(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    type Opts<'a> = &'a [(&'a str, &'a str)];

    fn host(env: Opts) -> Host {
        Host {
            env: env.iter().map(|(k, v)| (k.to_string(), v.into())).collect(),
            os: "linux".into(),
            arch: "x86_64".into(),
        }
    }

    /// Plans `targets`, each with its command-line options, against a host env.
    fn plan_with(toml: &str, targets: &[(&str, Opts)], env: Opts) -> anyhow::Result<TaskGraph> {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), toml).unwrap();
        let p = parse(dir.path())?;
        let r = Request {
            targets: targets
                .iter()
                .map(|(n, opts)| Target {
                    name: n.to_string(),
                    options: opts
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                })
                .collect(),
            filters: Filters::new(),
            posargs: vec![],
            help: None,
        };
        plan(&p, &r, &host(env))
    }

    fn plan_of(
        toml: &str,
        names: &[&str],
        f: &[&str],
        posargs: &[&str],
    ) -> anyhow::Result<TaskGraph> {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), toml).unwrap();
        let p = parse(dir.path())?;
        let r = Request {
            targets: names
                .iter()
                .map(|n| Target {
                    name: n.to_string(),
                    options: BTreeMap::new(),
                })
                .collect(),
            filters: filters(f),
            posargs: posargs.iter().map(|s| s.to_string()).collect(),
            help: None,
        };
        plan(&p, &r, &host(&[]))
    }

    const SETS: &str = r#"
    [tool.zox.tasks.lint]
    options.fix = { type = "flag" }
    commands = [["ruff", "{opt.fix}"]]

    [tool.zox.tasks.type]
    matrix = { python = ["3.12"] }
    commands = [["mypy"]]

    [tool.zox.tasks.test]
    matrix = { python = ["3.12", "3.13"] }
    options.cov = { type = "flag" }
    commands = [["pytest", "{opt.cov}", "{posargs}"]]

    [tool.zox.tasks.docs]
    default = false
    commands = [["sphinx"]]

    [tool.zox.tasks.check]
    tasks = ["lint", "type", "test"]

    [tool.zox.tasks.py]
    tasks = ["type", "test"]

    [tool.zox.tasks.fix]
    tasks = [{ task = "lint", options = { fix = true } }]

    [tool.zox.tasks.explicit]
    tasks = [{ task = "lint", options = { fix = false } }]

    [tool.zox.tasks.quick]
    tasks = ["lint", { task = "test[python=3.13]", options = { cov = true } }, "test[python=3.12]"]

    [tool.zox.tasks.win]
    tasks = [{ task = "docs", when = { host.os = "windows" } }]

    [tool.zox.tasks.all]
    tasks = ["check", "win"]

    [tool.zox.tasks.nested]
    tasks = [{ task = "check", options = { cov = true } }]
    "#;

    /// `request` over `tokens` against SETS.
    fn asked(tokens: &[&str]) -> anyhow::Result<Request> {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), SETS).unwrap();
        let toks: Vec<String> = tokens.iter().map(|s| s.to_string()).collect();
        request(&toks, vec![], vec![], &parse(dir.path())?)
    }

    fn plan_tokens(tokens: &[&str]) -> anyhow::Result<TaskGraph> {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), SETS).unwrap();
        let p = parse(dir.path())?;
        let toks: Vec<String> = tokens.iter().map(|s| s.to_string()).collect();
        plan(&p, &request(&toks, vec![], vec![], &p)?, &host(&[]))
    }

    fn keys(g: &TaskGraph) -> Vec<&str> {
        g.tasks.keys().map(String::as_str).collect()
    }

    #[test]
    fn a_set_plans_what_its_members_would() {
        let set = plan_of(SETS, &["check"], &[], &[]).unwrap();
        let typed = plan_of(SETS, &["lint", "type", "test"], &[], &[]).unwrap();
        // Each plan is of its own temp dir, which only the config file's path shows.
        let json = |g: &TaskGraph| {
            let lines = g.to_json().unwrap();
            let kept: Vec<&str> = lines.lines().filter(|l| !l.contains("\"file\":")).collect();
            kept.join("\n")
        };
        assert_eq!(json(&set), json(&typed));
        assert!(!set.tasks.contains_key("check"));
        assert!(set.to_json().unwrap().contains("\"version\": 3"));
    }

    #[test]
    fn a_set_pins_cells_and_options() {
        let g = plan_of(SETS, &["fix"], &[], &[]).unwrap();
        assert_eq!(opt(&g, "lint", "fix"), pair("true", "set:fix"));
        let g = plan_of(SETS, &["quick"], &[], &[]).unwrap();
        assert_eq!(
            opt(&g, "test[python=3.13]", "cov"),
            pair("true", "set:quick")
        );
        assert_eq!(
            opt(&g, "test[python=3.12]", "cov"),
            pair("false", "default")
        );
    }

    #[test]
    fn typed_cells_take_their_own_options() {
        let g = plan_with(
            SETS,
            &[
                ("test[python=3.13]", &[("cov", "true")][..]),
                ("test[python=3.12]", &[][..]),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(opt(&g, "test[python=3.13]", "cov"), pair("true", "cli"));
        assert_eq!(
            opt(&g, "test[python=3.12]", "cov"),
            pair("false", "default")
        );
    }

    #[test]
    fn m_lets_members_without_a_match_drop_out() {
        let g = plan_of(SETS, &["check"], &["python=3.13"], &[]).unwrap();
        assert_eq!(keys(&g), ["lint", "test[python=3.13]"]);
        let e = format!(
            "{:#}",
            plan_of(SETS, &["lint", "type", "test"], &["python=3.13"], &[]).unwrap_err()
        );
        assert!(e.contains("type: no task matches -m python=3.13"), "{e}");
    }

    #[test]
    fn a_named_set_with_nothing_left_errors_and_a_nested_one_adds_nothing() {
        let e = format!(
            "{:#}",
            plan_of(SETS, &["py"], &["python=3.9"], &[]).unwrap_err()
        );
        assert!(e.contains("py: no task matches -m python=3.9"), "{e}");
        let e = format!("{:#}", plan_of(SETS, &["win"], &[], &[]).unwrap_err());
        assert!(e.contains("set win has no tasks on this host"), "{e}");
        let all = plan_of(SETS, &["all"], &[], &[]).unwrap();
        assert_eq!(
            keys(&all),
            keys(&plan_of(SETS, &["check"], &[], &[]).unwrap())
        );
    }

    #[test]
    fn posargs_reach_every_member() {
        let g = plan_of(SETS, &["check"], &[], &["-x"]).unwrap();
        assert_eq!(argv(&g, "test[python=3.12]").last().unwrap(), "-x");
        assert_eq!(g.provenance.posargs, ["-x"]);
    }

    #[test]
    fn options_after_a_set_reach_members_that_declare_them() {
        let g = plan_tokens(&["check", "--cov"]).unwrap();
        assert_eq!(opt(&g, "test[python=3.12]", "cov"), pair("true", "cli"));
        assert!(!g.tasks["lint"].options.contains_key("cov"));
        let g = plan_tokens(&["fix", "--no-fix"]).unwrap();
        assert_eq!(opt(&g, "lint", "fix"), pair("false", "cli"));
        let e = format!("{:#}", asked(&["check", "--nope"]).err().unwrap());
        assert!(
            e.contains("no task in set check has option --nope (see `zox run check --help`)"),
            "{e}"
        );
        assert_eq!(
            asked(&["check", "--help"]).unwrap().help.as_deref(),
            Some("check")
        );
    }

    #[test]
    fn nearest_option_wins_in_nested_sets() {
        let g = plan_tokens(&["nested"]).unwrap();
        assert_eq!(
            opt(&g, "test[python=3.13]", "cov"),
            pair("true", "set:nested")
        );
        let g = plan_tokens(&["nested", "--no-cov"]).unwrap();
        assert_eq!(opt(&g, "test[python=3.13]", "cov"), pair("false", "cli"));
    }

    #[test]
    fn an_option_given_after_a_set_needs_one_meaning() {
        let both = format!(
            "{SETS}\n[tool.zox.tasks.bench]\noptions.cov = {{ default = \"x\" }}\n\
            commands = [[\"b\"]]\n[tool.zox.tasks.both]\ntasks = [\"test\", \"bench\"]\n\
            [tool.zox.tasks.cond]\ntasks = [\"lint\", {{ task = \"test\", when = {{ host.os = \"windows\" }} }}]\n\
            [tool.zox.tasks.rev]\ntasks = [\"bench\", \"test\"]\n"
        );
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), both).unwrap();
        let p = parse(dir.path()).unwrap();
        let toks = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let e = format!(
            "{:#}",
            request(&toks(&["both", "--cov"]), vec![], vec![], &p)
                .err()
                .unwrap()
        );
        assert!(
            e.contains("--cov means different things to test and bench"),
            "{e}"
        );
        // Whichever member declares it first, and however it is spelled.
        for t in [
            &["rev", "--cov"][..],
            &["rev", "--no-cov"],
            &["rev", "--cov=x"],
        ] {
            let e = format!("{:#}", request(&toks(t), vec![], vec![], &p).err().unwrap());
            assert!(
                e.contains("--cov means different things to bench and test"),
                "{t:?}: {e}"
            );
        }
        // Which members count is decided before conditions: valid here, and reaches no task.
        let r = request(&toks(&["cond", "--cov"]), vec![], vec![], &p).unwrap();
        assert_eq!(keys(&plan(&p, &r, &host(&[])).unwrap()), ["lint"]);
    }

    #[test]
    fn a_conflict_names_where_each_value_came_from() {
        let e = format!(
            "{:#}",
            plan_of(SETS, &["nested", "check"], &[], &[]).unwrap_err()
        );
        assert!(
            e.contains("cov=true (set nested) and cov=false (set check)"),
            "{e}"
        );
        let e = format!(
            "{:#}",
            plan_tokens(&["check", "--cov", "check"]).unwrap_err()
        );
        assert!(
            e.contains("cov=true (command line, after set check) and cov=false (set check)"),
            "{e}"
        );
    }

    #[test]
    fn m_in_a_set_must_match_a_task_with_its_key() {
        // A typo must not quietly run only the tasks without the key.
        let e = format!(
            "{:#}",
            plan_of(SETS, &["check"], &["python=3.1"], &[]).unwrap_err()
        );
        assert!(e.contains("check: no task matches -m python=3.1"), "{e}");
    }

    #[test]
    fn two_routes_with_different_options_error() {
        let e = format!(
            "{:#}",
            plan_of(SETS, &["fix", "check"], &[], &[]).unwrap_err()
        );
        assert!(
            e.contains("lint is named twice with different options: fix=true (set fix) and fix=false (set check)"),
            "{e}"
        );
        let e = format!(
            "{:#}",
            plan_with(
                SETS,
                &[("check", &[][..]), ("lint", &[("fix", "true")][..])],
                &[]
            )
            .unwrap_err()
        );
        assert!(
            e.contains("options given after a set reach every task in it that declares them"),
            "{e}"
        );
        assert!(plan_of(SETS, &["check", "lint"], &[], &[]).is_ok());
        assert!(plan_of(SETS, &["explicit", "lint"], &[], &[]).is_ok());
    }

    #[test]
    fn a_templated_dependency_on_a_set_errors_when_planned() {
        let toml = format!(
            "{SETS}\n[tool.zox.tasks.rel]\noptions.suite = {{ default = \"check\" }}\n\
            depends_on = [\"{{opt.suite}}\"]\ncommands = [[\"x\"]]\n"
        );
        let e = format!("{:#}", plan_of(&toml, &["rel"], &[], &[]).unwrap_err());
        assert!(e.contains("depends on \"check\", which is a set"), "{e}");
    }

    #[test]
    fn sets_leave_a_bare_run_alone() {
        let bare = plan_of(SETS, &[], &[], &[]).unwrap();
        assert_eq!(
            keys(&bare),
            [
                "lint",
                "type[python=3.12]",
                "test[python=3.12]",
                "test[python=3.13]"
            ]
        );
        let m = plan_of(SETS, &[], &["python=3.12"], &[]).unwrap();
        assert_eq!(keys(&m), ["lint", "type[python=3.12]", "test[python=3.12]"]);
    }

    fn opt(g: &TaskGraph, id: &str, name: &str) -> (String, String) {
        let v = &g.tasks[id].options[name];
        (v.value.clone(), v.source.clone())
    }

    fn pair(v: &str, s: &str) -> (String, String) {
        (v.into(), s.into())
    }

    fn ids(names: &[&str], f: &[&str]) -> Vec<String> {
        plan_of(FIXTURE, names, f, &[])
            .unwrap()
            .tasks
            .keys()
            .cloned()
            .collect()
    }

    fn err(names: &[&str], f: &[&str], posargs: &[&str]) -> String {
        format!("{:#}", plan_of(FIXTURE, names, f, posargs).unwrap_err())
    }

    fn argv(g: &TaskGraph, id: &str) -> Vec<String> {
        g.tasks[id].commands[0].argv.clone()
    }

    #[test]
    fn filters_roots_and_keeps_deps() {
        assert_eq!(
            ids(&["test"], &["python=3.12"]),
            [
                "lint",
                "test[django=4.2,python=3.12]",
                "test[django=5.0,python=3.12]"
            ]
        );
    }

    #[test]
    fn filters_without_targets_move_each_default_cell() {
        // A bare `-m` picks each default family's matching cell; the default cell's other values stay.
        let toml = r#"
[tool.zox.tasks.lint]
commands = [["ruff"]]

[tool.zox.tasks.test]
matrix = { python = ["3.11", "3.14"], django = ["4.2", "5.0"] }
default = { matrix.python = "3.11", matrix.django = "5.0" }
commands = [["pytest"]]
"#;
        let g = plan_of(toml, &[], &["python=3.14"], &[]).unwrap();
        let ids: Vec<&str> = g.tasks.keys().map(String::as_str).collect();
        assert_eq!(ids, ["lint", "test[django=5.0,python=3.14]"]);
        let e = format!(
            "{:#}",
            plan_of(toml, &[], &["python=3.10"], &[]).unwrap_err()
        );
        assert!(e.contains("test: no task matches"), "{e}");
    }

    #[test]
    fn or_within_key_and_across_keys() {
        assert_eq!(
            ids(&["test"], &["python=3.11", "python=3.12", "django=5.0"]),
            [
                "lint",
                "test[django=5.0,python=3.11]",
                "test[django=5.0,python=3.12]"
            ]
        );
    }

    #[test]
    fn root_without_key_is_kept() {
        assert_eq!(
            ids(&["lint", "test"], &["python=3.12"]),
            [
                "lint",
                "test[django=4.2,python=3.12]",
                "test[django=5.0,python=3.12]"
            ]
        );
    }

    #[test]
    fn family_dependency_fans_in() {
        let got = ids(&["docs"], &[]);
        assert_eq!(got.len(), 6, "{got:?}");
        assert_eq!(got.first().map(|s| s.as_str()), Some("lint"));
        assert_eq!(got.last().map(|s| s.as_str()), Some("docs"));
    }

    #[test]
    fn exact_id_target() {
        assert_eq!(
            ids(&["test[django=4.2,python=3.11]"], &[]),
            ["lint", "test[django=4.2,python=3.11]"]
        );
    }

    #[test]
    fn unknown_target_errors() {
        assert!(err(&["nope"], &[], &[]).contains("nope"));
    }

    #[test]
    fn filter_matching_nothing_errors() {
        let e = err(&["test"], &["python=3.9"], &[]);
        assert!(e.contains("test") && e.contains("python=3.9"), "{e}");
    }

    #[test]
    fn filter_key_on_no_selected_task_errors() {
        let e = err(&["test"], &["pyhton=3.12"], &[]);
        assert!(e.contains("pyhton"), "{e}");
    }

    #[test]
    fn defaults_only_without_targets() {
        let got = ids(&[], &[]);
        assert_eq!(got.len(), 5, "{got:?}");
        assert!(!got.iter().any(|id| id == "docs" || id.starts_with("exec")));
    }

    #[test]
    fn parse_filters_rejects_missing_equals() {
        assert!(parse_filters(&["python".to_string()]).is_err());
        let f = filters(&["python=3.12", "python=3.13", "django=5.0"]);
        assert_eq!(
            f["python"],
            BTreeSet::from(["3.12".to_string(), "3.13".to_string()])
        );
        assert_eq!(f["django"], BTreeSet::from(["5.0".to_string()]));
    }

    #[test]
    fn selected_task_needing_posargs_errors() {
        let e = err(&["exec"], &[], &[]);
        assert!(e.contains("exec") && e.contains("--"), "{e}");
        assert!(err(&["exec2"], &[], &[]).contains("exec2"));
        assert!(err(&["exec"], &[], &[""]).contains("exec"));
        assert_eq!(ids(&["lint"], &[]), ["lint"]);
        assert!(plan_of(FIXTURE, &["exec"], &[], &["ls"]).is_ok());
    }

    #[test]
    fn builds_follow_their_consumers() {
        let toml = "[tool.zox.tasks.a]\npackage = \"wheel\"\nenv_mode = \"resolved\"\n\
             [tool.zox.tasks.b]\nenv_mode = \"resolved\"\npackages = [\"x\"]\n";
        assert!(plan_of(toml, &["b"], &[], &[]).unwrap().builds.is_empty());
        let only_a = plan_of(toml, &["a"], &[], &[]).unwrap();
        assert_eq!(only_a.builds.keys().collect::<Vec<_>>(), ["zox-wheel"]);
    }

    #[test]
    fn no_defaults_errors() {
        let e = plan_of("[tool.zox.tasks.a]\ndefault = false\n", &[], &[], &[]).unwrap_err();
        assert!(e.to_string().contains("default"), "{e}");
    }

    const POSARGS: &str = r#"
[tool.zox.tasks.lint]
commands = [["ruff", "{posargs}"]]

[tool.zox.tasks.test]
depends_on = ["lint"]
commands = [["pytest", "{posargs}"]]

[tool.zox.tasks.gen]
default = false
commands = [["{posargs}"]]

[tool.zox.tasks.use-gen]
default = false
depends_on = ["gen"]
commands = [["x"]]
"#;

    #[test]
    fn posargs_reach_roots_only() {
        let g = plan_of(POSARGS, &["test"], &[], &["-k", "x"]).unwrap();
        assert_eq!(argv(&g, "test"), ["pytest", "-k", "x"]);
        assert_eq!(argv(&g, "lint"), ["ruff"]);
        assert_eq!(g.provenance.posargs, ["-k", "x"]);
    }

    #[test]
    fn root_that_is_also_a_prerequisite_gets_posargs() {
        let g = plan_of(POSARGS, &["test", "lint"], &[], &["-k", "x"]).unwrap();
        assert_eq!(g.tasks.keys().collect::<Vec<_>>(), ["lint", "test"]);
        assert_eq!(argv(&g, "lint"), ["ruff", "-k", "x"]);
    }

    #[test]
    fn default_set_receives_posargs() {
        let g = plan_of(POSARGS, &[], &[], &["-k", "x"]).unwrap();
        assert_eq!(argv(&g, "lint"), ["ruff", "-k", "x"]);
        assert_eq!(argv(&g, "test"), ["pytest", "-k", "x"]);
    }

    #[test]
    fn prerequisite_needing_posargs_errors() {
        let e = format!(
            "{:#}",
            plan_of(POSARGS, &["use-gen"], &[], &["ls"]).unwrap_err()
        );
        assert!(
            e.contains("gen") && e.contains("takes the command from the arguments after"),
            "{e}"
        );
    }

    #[test]
    fn unreached_tasks_are_not_resolved() {
        let g = plan_of(POSARGS, &["lint"], &[], &[]).unwrap();
        assert_eq!(g.tasks.keys().collect::<Vec<_>>(), ["lint"]);
    }

    const OPTS: &str = r#"
[tool.zox.tasks.lint]
options.check = { type = "flag" }
commands = [["ruff", "{opt.check}"]]

[tool.zox.tasks.test]
depends_on = ["lint"]
options.workers = { type = "int", default = [{ env = "W" }, 4] }
options.dir = { default = "d" }
cpus = "{opt.workers}"
cwd = "{opt.dir}"
env = { X = "{opt.dir}" }
commands = [["pytest", "-n", "{opt.workers}", "--dir", "{opt.dir}"]]
"#;

    fn cpus(n: usize) -> CpuBudget {
        CpuBudget::Fixed(NonZeroUsize::new(n).unwrap())
    }

    #[test]
    fn options_reach_placeholders() {
        let g = plan_with(OPTS, &[("test", &[])], &[]).unwrap();
        assert_eq!(g.tasks["test"].cpus, cpus(4));
        assert_eq!(argv(&g, "test"), ["pytest", "-n", "4", "--dir", "d"]);
        assert_eq!(opt(&g, "test", "workers"), pair("4", "default"));
        let g = plan_with(OPTS, &[("test", &[("workers", "2")])], &[]).unwrap();
        assert_eq!(g.tasks["test"].cpus, cpus(2));
        assert_eq!(argv(&g, "test"), ["pytest", "-n", "2", "--dir", "d"]);
        assert_eq!(opt(&g, "test", "workers"), pair("2", "cli"));
    }

    #[test]
    fn option_values_are_not_placeholders() {
        let g = plan_with(OPTS, &[("test", &[("dir", "a{b")])], &[]).unwrap();
        let t = &g.tasks["test"];
        assert_eq!(t.commands[0].argv[4], "a{{b");
        assert_eq!(t.env["X"], "a{{b");
        assert_eq!(t.cwd, Some(PathBuf::from("a{b")));
    }

    #[test]
    fn root_options_win_over_prerequisite_defaults() {
        let g = plan_with(OPTS, &[("test", &[]), ("lint", &[("check", "true")])], &[]).unwrap();
        assert_eq!(g.tasks.keys().collect::<Vec<_>>(), ["lint", "test"]);
        assert_eq!(opt(&g, "lint", "check"), pair("true", "cli"));
        assert_eq!(argv(&g, "lint"), ["ruff", "true"]);
    }

    #[test]
    fn prerequisite_keeps_defaults() {
        let g = plan_with(OPTS, &[("test", &[])], &[]).unwrap();
        assert_eq!(opt(&g, "lint", "check"), pair("false", "default"));
        assert_eq!(argv(&g, "lint"), ["ruff", "false"]);
    }

    #[test]
    fn family_named_twice_with_different_options_errors() {
        let twice = [
            ("test", &[("workers", "2")][..]),
            ("test", &[("workers", "3")][..]),
        ];
        let e = format!("{:#}", plan_with(OPTS, &twice, &[]).unwrap_err());
        assert!(e.contains("named twice with different options"), "{e}");
        let same = [
            ("test", &[("workers", "2")][..]),
            ("test", &[("workers", "2")][..]),
        ];
        assert!(plan_with(OPTS, &same, &[]).is_ok());
    }

    #[test]
    fn unknown_target_option_errors() {
        let e = format!(
            "{:#}",
            plan_with(OPTS, &[("lint", &[("nope", "1")])], &[]).unwrap_err()
        );
        assert!(e.contains("has no option --nope"), "{e}");
    }

    #[test]
    fn cpus_from_option_must_be_positive() {
        let e = format!(
            "{:#}",
            plan_with(OPTS, &[("test", &[("workers", "0")])], &[]).unwrap_err()
        );
        assert!(e.contains("cpus"), "{e}");
        let e = format!(
            "{:#}",
            plan_with(OPTS, &[("test", &[])], &[("W", "0")]).unwrap_err()
        );
        assert!(e.contains("cpus"), "{e}");
    }

    #[test]
    fn option_reads_are_provenance() {
        let g = plan_with(OPTS, &[("test", &[])], &[]).unwrap();
        assert_eq!(g.provenance.env["W"], None);
        let g = plan_with(OPTS, &[("test", &[])], &[("W", "3")]).unwrap();
        assert_eq!(g.provenance.env["W"], Some(crate::ir::sha256_hex(b"3")));
        assert_eq!(opt(&g, "test", "workers"), pair("3", "env:W"));
    }

    #[test]
    fn dependency_reading_an_option_is_checked_at_plan_time() {
        let toml = r#"
[tool.zox.tasks.build-b]
[tool.zox.tasks.use]
options.kind = { choices = ["a", "b"], default = "b" }
depends_on = ["build-{opt.kind}"]
"#;
        let g = plan_with(toml, &[("use", &[])], &[]).unwrap();
        assert!(g.tasks.contains_key("build-b"));
        let e = format!(
            "{:#}",
            plan_with(toml, &[("use", &[("kind", "a")])], &[]).unwrap_err()
        );
        assert!(e.contains("build-a"), "{e}");
    }

    #[test]
    fn option_dependent_executable_is_checked_at_plan_time() {
        let toml = r#"
[tool.zox.tasks.t]
options.runner = { choices = ["", "echo"], default = "echo" }
commands = [["{opt.runner}", "ok"]]
"#;
        let g = plan_with(toml, &[("t", &[])], &[]).unwrap();
        assert_eq!(argv(&g, "t"), ["echo", "ok"]);
        let e = format!(
            "{:#}",
            plan_with(toml, &[("t", &[("runner", "")])], &[]).unwrap_err()
        );
        assert!(e.contains("no executable"), "{e}");
        let bad = "[tool.zox.tasks.t]\ncommands = [[\"{opt.nope}\"]]\n";
        let e = format!("{:#}", plan_with(bad, &[("t", &[])], &[]).unwrap_err());
        assert!(e.contains("nope"), "{e}");
    }

    #[test]
    fn executable_from_an_option_after_an_empty_item_is_checked_at_plan_time() {
        let toml = r#"
[tool.zox.tasks.t]
options.runner = { choices = ["", "echo"], default = "echo" }
commands = [[{ add = [] }, "{opt.runner}", "ok"]]
"#;
        let g = plan_with(toml, &[("t", &[])], &[]).unwrap();
        assert_eq!(argv(&g, "t"), ["echo", "ok"]);
        let e = format!(
            "{:#}",
            plan_with(toml, &[("t", &[("runner", "")])], &[]).unwrap_err()
        );
        assert!(e.contains("no executable"), "{e}");
    }

    #[test]
    fn bad_cpus_from_an_option_names_its_source() {
        let toml = r#"
[tool.zox.tasks.t]
options.workers = { type = "int", default = [{ env = "W" }, 4] }
cpus = "{opt.workers}"
commands = [["echo"]]
"#;
        let e = format!(
            "{:#}",
            plan_with(toml, &[("t", &[])], &[("W", "0")]).unwrap_err()
        );
        assert!(e.contains("option workers from env:W"), "{e}");
    }

    #[test]
    fn cpus_note_names_only_the_options_it_reads() {
        let toml = r#"
[tool.zox.tasks.t]
options.w = { type = "str", default = "2" }
options.v = { type = "str", default = "3" }
cpus = "{opt.w}{{opt.v}}"
commands = [["echo"]]
"#;
        let e = format!("{:#}", plan_with(toml, &[("t", &[])], &[]).unwrap_err());
        assert!(e.contains("option w from default"), "{e}");
        assert!(!e.contains("option v"), "{e}");
    }

    #[test]
    fn gated_empty_item_parses_and_fails_at_plan_time() {
        let toml = r#"
[tool.zox.tasks.t]
options.a = { type = "flag" }
commands = [[{ add = [], when = { opt.a = true } }]]
"#;
        for opts in [&[][..], &[("a", "true")]] {
            let e = format!("{:#}", plan_with(toml, &[("t", opts)], &[]).unwrap_err());
            assert!(e.contains("command 1 has no executable: []"), "{e}");
        }
    }

    const EXAMPLE: &str = include_str!("../docs/examples/options-and-conditions.toml");

    /// Plans the dataeval example as `zox.toml`, with `files` written beside it.
    fn example(
        targets: &[(&str, Opts)],
        env: Opts,
        posargs: &[&str],
        files: Opts,
    ) -> (TempDir, TaskGraph) {
        planned(EXAMPLE, "", targets, env, posargs, files)
    }

    /// A project whose root and matrix values hold braces, with every templated field.
    const BRACES: &str = r#"
[env]
LIT = "{root}/{{lit}}"

[tasks.b]
env_mode = "resolved"
python = "{root}/bin/py{{x}}"
packages = ["{root}/pkg", "lit{{x}}"]
cwd = "{root}/sub{{d}}"
matrix = { k = ["a{b", "c}d"] }
env = { K = "{matrix.k}", L = "{{lit}}" }
commands = [
  ["echo", "{matrix.k}", "{root}", "{{posargs}}", "{posargs}", "x{cpus}"],
  { argv = ["ls"], cwd = "{root}/{matrix.k}" },
]
"#;

    /// Plans `toml` as the `zox.toml` of a project in `sub` of a new temp dir (`""`: the dir).
    fn planned(
        toml: &str,
        sub: &str,
        targets: &[(&str, Opts)],
        env: Opts,
        posargs: &[&str],
        files: Opts,
    ) -> (TempDir, TaskGraph) {
        let dir = TempDir::new().unwrap();
        let root = match sub {
            "" => dir.path().to_path_buf(),
            _ => dir.path().join(sub),
        };
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("pyproject.toml"), "[project]\nname = \"x\"\n").unwrap();
        std::fs::write(root.join("zox.toml"), toml).unwrap();
        for (name, text) in files {
            std::fs::write(root.join(name), text).unwrap();
        }
        let p = parse(&root).unwrap();
        let r = Request {
            targets: targets
                .iter()
                .map(|(n, opts)| Target {
                    name: n.to_string(),
                    options: opts
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                })
                .collect(),
            filters: Filters::new(),
            posargs: posargs.iter().map(|s| s.to_string()).collect(),
            help: None,
        };
        let g = plan(&p, &r, &host(env)).unwrap();
        (dir, g)
    }

    #[test]
    fn else_first_token_is_checked_at_plan_time() {
        let toml = r#"
[tool.zox.tasks.t]
options.a = { type = "flag" }
commands = [[{ add = ["echo"], when = { opt.a = true }, else = [""] }]]
"#;
        let e = format!("{:#}", plan_with(toml, &[("t", &[])], &[]).unwrap_err());
        assert!(e.contains("no executable"), "{e}");
        let g = plan_with(toml, &[("t", &[("a", "true")])], &[]).unwrap();
        assert_eq!(argv(&g, "t"), ["echo"]);
    }

    #[test]
    fn posargs_token_splices_but_literals_do_not() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[tool.zox.tasks.t]\noptions.p = { default = \"x\" }\n\
             commands = [[\"echo\", \"{posargs}\", \"{{posargs}}\", \"{opt.p}\"]]\n",
        )
        .unwrap();
        let p = parse(dir.path()).unwrap();
        let r = Request {
            targets: vec![Target {
                name: "t".into(),
                options: BTreeMap::from([("p".into(), "{posargs}".into())]),
            }],
            filters: Filters::new(),
            posargs: vec!["a{b".into()],
            help: None,
        };
        let g = plan(&p, &r, &host(&[])).unwrap();
        assert_eq!(
            argv(&g, "t"),
            ["echo", "a{{b", "{{posargs}}", "{{posargs}}"]
        );
    }

    /// Five plans of the dataeval example and one of `BRACES`, as JSON, with the temp dir as
    /// `<root>` and the CPU count as 1. A change that alters them must mean to.
    fn golden_graphs() -> String {
        let runs = [
            example(&[], &[], &[], &[]),
            example(
                &[("test", &[])],
                &[("CI", ""), ("TEST_WORKERS", "3")],
                &[],
                &[],
            ),
            example(
                &[("docs", &[("skip", "true")])],
                &[("NUMBA_CACHE_DIR", "")],
                &[],
                &[(".cuda-version", "cu130\n")],
            ),
            example(&[("doctest", &[])], &[], &["x", "{y}"], &[]),
            example(&[("lint", &[("check", "true")])], &[], &[], &[]),
            planned(BRACES, "r{o}t", &[("b", &[])], &[], &["p{q", "}"], &[]),
        ];
        let plans: Vec<String> = runs
            .into_iter()
            .map(|(dir, mut g)| {
                g.provenance.cpus = 1;
                let mut json = g.to_json().unwrap().trim_end().to_string();
                // The canonical path first: it can contain the given one (macOS /private/tmp).
                for root in [
                    crate::sys::real_path(dir.path()).unwrap(),
                    dir.path().into(),
                ] {
                    let quoted = serde_json::to_string(&root).unwrap();
                    json = json.replace(&quoted[1..quoted.len() - 1], "<root>");
                }
                // Windows joins paths with `\`; the fixture has none of its own.
                if cfg!(windows) {
                    json = json.replace(r"\\", "/");
                }
                json
            })
            .collect();
        plans.join("\n")
    }

    #[test]
    fn example_graphs_match_golden() {
        assert_eq!(
            golden_graphs(),
            include_str!("../tests/fixtures/golden.graphs.json")
        );
    }

    /// Rewrites the golden file: `cargo test --lib write_example_golden -- --ignored`.
    #[test]
    #[ignore]
    fn write_example_golden() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/golden.graphs.json"
        );
        std::fs::write(path, golden_graphs()).unwrap();
    }

    #[test]
    fn example_lint() {
        let (_d, g) = example(&[("lint", &[])], &[], &[], &[]);
        assert_eq!(argv(&g, "lint"), ["ruff", "format", "--preview", "."]);
        assert_eq!(opt(&g, "lint", "check"), pair("false", "default"));
        let (_d, g) = example(&[("lint", &[])], &[("CI", "1")], &[], &[]);
        assert_eq!(argv(&g, "lint"), ["ruff", "format", "--preview", "--check"]);
        assert_eq!(opt(&g, "lint", "check"), pair("true", "env:CI"));
    }

    #[test]
    fn example_test_dependency() {
        let (_d, g) = example(&[("test", &[])], &[], &[], &[]);
        let tests: Vec<&TaskSpec> = g.tasks.values().filter(|t| t.family == "test").collect();
        assert_eq!(tests.len(), 4);
        for t in tests {
            assert_eq!(
                t.depends_on,
                [DependencyRef::Family("lint".into())],
                "{}",
                t.id
            );
        }
        assert!(g.tasks.contains_key("lint"));
        // An empty `CI` is not CI, as `lint`'s `check` flag reads it: `lint` formats, so it runs first.
        let (_d, g) = example(&[("test", &[])], &[("CI", "")], &[], &[]);
        assert!(g.tasks.contains_key("lint"));
        let (_d, g) = example(&[("test", &[])], &[("CI", "1")], &[], &[]);
        assert!(g.tasks.values().all(|t| t.depends_on.is_empty()));
        assert!(!g.tasks.contains_key("lint"));
    }

    #[test]
    fn example_default_cell() {
        let (_d, g) = example(&[], &[], &[], &[]);
        let ids: BTreeSet<&str> = g.tasks.keys().map(String::as_str).collect();
        assert_eq!(
            ids,
            BTreeSet::from(["lint", "test[python=3.11]", "doctest"])
        );
    }

    #[test]
    fn example_docs() {
        let docs = |opts: Opts, env: Opts, files: Opts| example(&[("docs", opts)], env, &[], files);
        let (_d, g) = docs(&[], &[], &[]);
        let t = &g.tasks["docs"];
        assert_eq!(t.env_spec.extras, ["cpu", "opencv", "onnx"]);
        assert_eq!(t.commands[0].argv, ["bash", "docs/fetch-docs-cache.sh"]);
        assert!(!t.commands[1].env.contains_key("NB_EXECUTION_MODE_OVERRIDE"));
        let (_d, g) = docs(&[], &[("DOCS_CACHE_RESTORED", "1")], &[]);
        assert_eq!(argv(&g, "docs")[0], "sphinx-build");
        let (_d, g) = docs(&[], &[("DOCS_CACHE_RESTORED", "")], &[]);
        assert_eq!(argv(&g, "docs")[0], "bash");
        let (_d, g) = docs(&[("skip", "true")], &[], &[]);
        let t = &g.tasks["docs"];
        assert_eq!(t.commands.len(), 1);
        assert_eq!(t.commands[0].argv[0], "sphinx-build");
        assert_eq!(t.commands[0].env["NB_EXECUTION_MODE_OVERRIDE"], "off");
        let (_d, g) = docs(&[], &[], &[(".cuda-version", "cu126\n")]);
        assert_eq!(
            g.tasks["docs"].env_spec.extras,
            ["cu126", "opencv", "onnx-cu126"]
        );
        assert_eq!(
            opt(&g, "docs", "device"),
            pair("cu126", "file:.cuda-version")
        );
    }

    #[test]
    fn example_doctest_posargs() {
        let (_d, g) = example(&[("doctest", &[])], &[], &[], &[]);
        let want = ["pytest", "--doctest-modules", "src/dataeval", "docs/tests"];
        assert_eq!(argv(&g, "doctest"), want);
        let (_d, g) = example(&[("doctest", &[])], &[], &["x"], &[]);
        assert_eq!(argv(&g, "doctest"), ["pytest", "--doctest-modules", "x"]);
    }

    #[test]
    fn example_project_env() {
        let both = [("lint", &[][..]), ("docs", &[][..])];
        let (d, g) = example(&both, &[], &[], &[]);
        let want = format!("{}/.numba-cache", d.path().display());
        for t in g.tasks.values() {
            assert_eq!(t.env["NUMBA_CACHE_DIR"], want, "{}", t.id);
        }
        let (_d, g) = example(&both, &[("NUMBA_CACHE_DIR", "")], &[], &[]);
        assert!(
            g.tasks
                .values()
                .all(|t| !t.env.contains_key("NUMBA_CACHE_DIR"))
        );
    }

    #[test]
    fn example_records_condition_reads() {
        // CI is read by the dependency's condition; NUMBA_CACHE_DIR only by the project env's.
        let (_d, g) = example(&[("lint", &[]), ("test", &[])], &[], &[], &[]);
        assert!(g.provenance.env.contains_key("CI"));
        assert!(g.provenance.env.contains_key("NUMBA_CACHE_DIR"));
        let (_d, g) = example(&[("docs", &[])], &[], &[], &[]);
        assert!(g.provenance.env.contains_key("DOCS_CACHE_RESTORED"));
    }

    #[test]
    fn matrix_placeholders_in_extras_and_groups() {
        let toml = r#"
[tool.zox.tasks.t]
package = "editable"
matrix = { python = ["3.11", "3.12"] }
groups = ["test-{matrix.python}"]
extras = ["e-{matrix.python}"]
"#;
        let g = plan_with(toml, &[("t", &[])], &[]).unwrap();
        let t = &g.tasks["t[python=3.12]"];
        assert_eq!(t.env_spec.groups, ["test-3.12"]);
        assert_eq!(t.env_spec.extras, ["e-3.12"]);
    }

    #[test]
    fn gated_executable_is_checked_at_plan_time() {
        let toml = r#"
[tool.zox.tasks.t]
options.x = { type = "flag" }
commands = [[{ add = [""], when = { opt.x = true } }, "echo", "ok"]]
"#;
        let g = plan_with(toml, &[("t", &[])], &[]).unwrap();
        assert_eq!(argv(&g, "t"), ["echo", "ok"]);
        let e = format!(
            "{:#}",
            plan_with(toml, &[("t", &[("x", "true")])], &[]).unwrap_err()
        );
        assert!(e.contains("no executable"), "{e}");
    }

    #[test]
    fn task_env_overlays_project_env() {
        let toml = r#"
[tool.zox.env]
X = "p"
Y = "p"

[tool.zox.tasks.t]
options.o = { type = "flag" }
env = { X = "t", Y = { value = "t", when = { opt.o = true } } }
"#;
        let g = plan_with(toml, &[("t", &[])], &[]).unwrap();
        assert_eq!(g.tasks["t"].env["X"], "t");
        assert_eq!(g.tasks["t"].env["Y"], "p");
        let g = plan_with(toml, &[("t", &[("o", "true")])], &[]).unwrap();
        assert_eq!(g.tasks["t"].env["Y"], "t");
    }
}
