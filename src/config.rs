//! Config: `zox.toml`, or `[tool.zox]` in `pyproject.toml`, parsed into a
//! validated `Project` whose cells `select::plan` resolves into the TaskGraph.

use crate::cond::{Facts, Gate, Host, Item, Scope, kept, list, one};
use crate::ir::{
    BuildNode, CommandSpec, ConfigSource, CpuBudget, DependencyRef, EnvMode, EnvSpec,
    InputProvenance, OptionValue, PackageMode, ResolutionStrategy, Runtime, SourceKind, TaskGraph,
    TaskSpec, short_hash,
};
use crate::options::{Kind, OptDecl, decls, literal};
use crate::scaffold::normalize;
use crate::template::{Mode, Template, Vars, escape};
use anyhow::{Context, bail};
use indexmap::IndexMap;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

/// Characters that would make canonical IDs ambiguous, or unprintable as one quoted line in
/// list, log, and DOT output. Control characters are rejected too.
const FORBIDDEN: [char; 6] = [',', '[', ']', '=', '"', '\\'];
/// The key of a conditional env value, `{ value, when, unless }`.
const VALUE: &str = "value";
/// The key of a conditional dependency, `{ task, when, unless }`.
const TASK: &str = "task";
/// Family name reserved for synthesized wheel build nodes.
pub(crate) const WHEEL: &str = "zox-wheel";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Zox {
    #[serde(default)]
    env: BTreeMap<String, toml::Value>,
    #[serde(default)]
    tasks: IndexMap<String, toml::Value>,
    dev: Option<toml::Value>,
}

/// `[dev]`: the keys of a task that `zox dev` uses. Read only to reject the rest, then read
/// again as a `RawTask`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct RawDev {
    python: Option<String>,
    groups: Option<Vec<toml::Value>>,
    #[serde(default)]
    extras: Vec<toml::Value>,
    #[serde(default)]
    env_mode: DevMode,
    #[serde(default)]
    commands: Vec<toml::Value>,
    #[serde(default)]
    options: IndexMap<String, toml::Value>,
}

/// `[dev]`'s `env_mode`: a dev env is a project env, so never `resolved`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum DevMode {
    #[default]
    Locked,
    Frozen,
}

/// Option names `zox dev` keeps for its own flags.
const DEV_RESERVED: [&str; 2] = ["path", "ask"];

/// The dev env `zox dev` builds, resolved like a task.
pub struct DevTask {
    pub spec: TaskSpec,
    /// `[dev]` names no `groups`, so uv installs its default groups.
    pub uv_default_groups: bool,
}

/// `[dev]`, parsed as a family with no matrix and no posargs.
struct Dev {
    family: Family,
    uv_default_groups: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTask {
    #[serde(default = "yes")]
    default: toml::Value,
    #[serde(default)]
    interactive: bool,
    cpus: Option<toml::Value>,
    #[serde(default)]
    runtime: Runtime,
    python: Option<String>,
    #[serde(default)]
    package: PackageMode,
    #[serde(default)]
    env_mode: RawMode,
    resolution: Option<ResolutionStrategy>,
    #[serde(default)]
    groups: Vec<toml::Value>,
    #[serde(default)]
    extras: Vec<toml::Value>,
    #[serde(default)]
    packages: Vec<toml::Value>,
    #[serde(default)]
    external: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, toml::Value>,
    #[serde(default)]
    depends_on: Vec<toml::Value>,
    #[serde(default)]
    commands: Vec<toml::Value>,
    cwd: Option<String>,
    #[serde(default)]
    options: IndexMap<String, toml::Value>,
    #[serde(default)]
    matrix: IndexMap<String, Vec<toml::Value>>,
    #[serde(default)]
    exclude: Vec<BTreeMap<String, String>>,
}

#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum RawMode {
    #[default]
    Locked,
    Frozen,
    Resolved,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommand {
    argv: Vec<toml::Value>,
    #[serde(default = "zero")]
    success_codes: Vec<i32>,
    #[serde(default)]
    env: BTreeMap<String, toml::Value>,
    cwd: Option<String>,
    #[serde(default)]
    allow_failure: bool,
}

/// Keys only a Python task takes. A key counts once written, even with its default value.
const PYTHON_KEYS: [&str; 8] = [
    "python",
    "package",
    "env_mode",
    "resolution",
    "groups",
    "extras",
    "packages",
    "external",
];

/// Checks that a host task, in its table as written, sets none of the Python-only keys.
fn runtime_keys(table: &toml::Table, runtime: Runtime) -> anyhow::Result<()> {
    if runtime == Runtime::Host
        && let Some(key) = PYTHON_KEYS.iter().find(|k| table.contains_key(**k))
    {
        bail!("{key} is not allowed with runtime = \"host\"");
    }
    Ok(())
}

fn yes() -> toml::Value {
    toml::Value::Boolean(true)
}

fn zero() -> Vec<i32> {
    vec![0]
}

pub(crate) fn read_toml(file: &Path) -> anyhow::Result<(String, toml::Table)> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?;
    let doc = toml::from_str(&text).with_context(|| format!("cannot parse {}", file.display()))?;
    Ok((text, doc))
}

fn zox_table(doc: &toml::Table) -> Option<&toml::Value> {
    doc.get("tool")?.get("zox")
}

/// The nearest directory at or above `start` with a `zox.toml`, or a `pyproject.toml` with a
/// `[tool.zox]` table; `None` if there is none.
pub fn locate(start: &Path) -> anyhow::Result<Option<PathBuf>> {
    for dir in start.ancestors() {
        let file = dir.join("pyproject.toml");
        if dir.join("zox.toml").is_file()
            || (file.is_file() && zox_table(&read_toml(&file)?.1).is_some())
        {
            return Ok(Some(dir.to_path_buf()));
        }
    }
    Ok(None)
}

/// `locate`, or an error that points a project without zox config at `zox init`.
pub fn find_root(start: &Path) -> anyhow::Result<PathBuf> {
    if let Some(root) = locate(start)? {
        return Ok(root);
    }
    let hint = match start
        .ancestors()
        .any(|d| d.join("pyproject.toml").is_file())
    {
        true => "; run `zox init` to add tasks for the tools in its dependency groups",
        false => "",
    };
    bail!(
        "no zox.toml, and no pyproject.toml with a [tool.zox] table, in {} or any parent \
         directory{hint}",
        start.display()
    )
}

/// Where the project's tasks are written: `zox.toml` (headers `[tasks.<family>]`), or else
/// `[tool.zox]` in `pyproject.toml` (headers `[tool.zox.tasks.<family>]`).
struct Tier1 {
    file: PathBuf,
    text: String,
    table: toml::Value,
    /// `"zox.toml "` or `""`: names the file in error context, since `[tasks.x]` alone is vague.
    label: &'static str,
    /// The task headers' prefix: `""` or `"tool.zox."`.
    prefix: &'static str,
}

/// Reads the tasks from `zox.toml` if it exists, else from `[tool.zox]`; both is an error, as
/// a reader of one would not know the other is ignored.
fn tier1(root: &Path) -> anyhow::Result<Tier1> {
    let pyproject = root.join("pyproject.toml");
    let (text, doc) = match pyproject.is_file() {
        true => read_toml(&pyproject)?,
        false => (String::new(), toml::Table::new()),
    };
    let standalone = root.join("zox.toml");
    match (standalone.is_file(), zox_table(&doc)) {
        (true, Some(_)) => bail!(
            "{} and [tool.zox] in {} both configure zox; keep one",
            standalone.display(),
            pyproject.display()
        ),
        (true, None) => {
            let (text, doc) = read_toml(&standalone)?;
            Ok(Tier1 {
                file: standalone,
                text,
                table: toml::Value::Table(doc),
                label: "zox.toml ",
                prefix: "",
            })
        }
        (false, Some(table)) => Ok(Tier1 {
            table: table.clone(),
            file: pyproject,
            text,
            label: "",
            prefix: "tool.zox.",
        }),
        (false, None) => bail!(
            "{} has no [tool.zox] table and there is no zox.toml beside it",
            pyproject.display()
        ),
    }
}

/// One matrix cell of a family: a task before its posargs are resolved.
#[derive(Debug, Clone)]
pub struct Cell {
    pub id: String,
    pub family: String,
    pub params: BTreeMap<String, String>,
}

/// A named set of tasks: `[tasks.NAME]` with only `tasks`. It runs its entries as if typed.
pub struct Set {
    pub entries: Vec<Entry>,
    header: String,
}

/// One entry of a set: a family, whole task ID or set, with the options it pins.
pub struct Entry {
    pub name: String,
    /// As the command line spells them: `"true"`/`"false"` for a flag, a decimal for `int`.
    pub options: BTreeMap<String, String>,
    gate: Gate,
}

impl Entry {
    /// Whether the entry's `when`/`unless` keep it on this host.
    pub fn applies(&self, host: &Host, seen: &mut InputProvenance) -> bool {
        let none = BTreeMap::new();
        self.gate.keeps(&mut Facts {
            host,
            seen,
            matrix: &none,
            options: &none,
            posargs: false,
        })
    }
}

/// A family or task ID a set reaches on this host, with its option values, and the set whose
/// entry named it.
pub struct Leaf {
    pub name: String,
    pub options: BTreeMap<String, OptionValue>,
    pub via: String,
}

/// A family as written, with its options and conditions parsed.
struct Family {
    raw: RawTask,
    options: IndexMap<String, OptDecl>,
    /// `None`: `default = false`.
    default: Option<Gate>,
    groups: Vec<Item>,
    extras: Vec<Item>,
    packages: Vec<Item>,
    env: BTreeMap<String, Item>,
    depends_on: Vec<Item>,
    commands: Vec<Command>,
    python: Option<Template>,
    cwd: Option<Template>,
    cpus: Cpus,
    /// Names the family in error context, e.g. `zox.toml [tasks.lint]`.
    header: String,
    line: usize,
}

struct Command {
    gate: Gate,
    argv: Vec<Item>,
    env: BTreeMap<String, Item>,
    success_codes: Vec<i32>,
    cwd: Option<Template>,
    allow_failure: bool,
}

/// A family's `cpus`: a budget as written, or a string such as `"{opt.workers}"` that resolves
/// to an integer or `"auto"` per task.
enum Cpus {
    Budget(CpuBudget),
    Text(Template),
}

/// The parsed and validated config: every family and its matrix cells, in declaration order.
pub struct Project {
    root: PathBuf,
    file: PathBuf,
    /// The top-level `[env]`, below every task's own.
    env: BTreeMap<String, Item>,
    families: IndexMap<String, Family>,
    cells: IndexMap<String, Cell>,
    sets: IndexMap<String, Set>,
    /// Every `[tasks]` key, families and sets, in declaration order.
    names: Vec<String>,
    dev: Dev,
}

/// Parses a family's conditional fields. A task's elements may test its options, its matrix,
/// and `posargs`; `default` only its matrix (and, as everywhere, `env.*` and `host.*`).
fn family(
    raw: RawTask,
    matrix: &IndexMap<String, Vec<String>>,
    header: String,
    line: usize,
    posargs: bool,
) -> anyhow::Result<Family> {
    let options = decls(&raw.options)?;
    let task = Scope {
        options: Some(&options),
        matrix: Some(matrix),
        posargs,
    };
    let default = match &raw.default {
        toml::Value::Boolean(b) => b.then(Gate::default),
        v => {
            let s = Scope {
                options: None,
                matrix: Some(matrix),
                posargs: false,
            };
            Some(Gate::when(v, &s).context("in default")?)
        }
    };
    let items = |key: &str, v: &[toml::Value]| {
        list(v, &task, Mode::Final).with_context(|| format!("in {key}"))
    };
    let text = |key: &str, v: &Option<String>| {
        v.as_deref()
            .map(|x| Template::parse(x, Mode::Final, task.matrix, task.options))
            .transpose()
            .with_context(|| format!("in {key}"))
    };
    let (python, cwd) = (text("python", &raw.python)?, text("cwd", &raw.cwd)?);
    let cpus = match &raw.cpus {
        None => Cpus::Budget(CpuBudget::Fixed(NonZeroUsize::MIN)),
        Some(toml::Value::String(x)) => Cpus::Text(
            Template::parse(x, Mode::Final, task.matrix, task.options).context("in cpus")?,
        ),
        Some(v) => Cpus::Budget(v.clone().try_into().context("cpus")?),
    };
    let (groups, extras, packages) = (
        items("groups", &raw.groups)?,
        items("extras", &raw.extras)?,
        items("packages", &raw.packages)?,
    );
    let env = env_items(&raw.env, &task).context("in env")?;
    let depends_on = raw
        .depends_on
        .iter()
        .map(|v| one(v, TASK, &task, Mode::Final))
        .collect::<anyhow::Result<_>>()
        .context("in depends_on")?;
    let commands = raw
        .commands
        .iter()
        .enumerate()
        .map(|(i, v)| command(v, &task).with_context(|| format!("in command {}", i + 1)))
        .collect::<anyhow::Result<_>>()?;
    Ok(Family {
        raw,
        options,
        default,
        groups,
        extras,
        packages,
        env,
        depends_on,
        commands,
        python,
        cwd,
        cpus,
        header,
        line,
    })
}

fn env_items(
    m: &BTreeMap<String, toml::Value>,
    s: &Scope,
) -> anyhow::Result<BTreeMap<String, Item>> {
    m.iter()
        .map(|(k, v)| {
            let item = one(v, VALUE, s, Mode::Env).with_context(|| k.clone())?;
            Ok((k.clone(), item))
        })
        .collect()
}

/// Parses a set's table, less the check of its names and options, which needs every task.
/// Returns each entry's `options` table as written.
fn set(name: &str, t: &toml::Table, header: String) -> anyhow::Result<(Set, Vec<toml::Table>)> {
    check_name("set", name)?;
    if name == WHEEL {
        bail!("the name {WHEEL:?} is reserved for wheel build nodes");
    }
    if let Some(k) = t.keys().find(|k| *k != "tasks") {
        bail!("a set takes only tasks, not {k}");
    }
    let Some(list) = t["tasks"].as_array() else {
        bail!("tasks must be a list");
    };
    if list.is_empty() {
        bail!("tasks can't be empty");
    }
    // An entry may test only `env.*` and `host.*`: a set has no matrix or options of its own.
    let bare = Scope {
        options: None,
        matrix: None,
        posargs: false,
    };
    let mut entries = Vec::new();
    let mut pinned = Vec::new();
    for v in list {
        let shape = "a set entry must be a string or { task = ..., options, when, unless }";
        let mut t = match v {
            toml::Value::String(s) => toml::Table::from_iter([(TASK.into(), s.as_str().into())]),
            toml::Value::Table(t) => t.clone(),
            _ => bail!(shape),
        };
        let gate = Gate::take(&mut t, &bare).context("in tasks")?;
        if let Some(k) = t.keys().find(|k| *k != TASK && *k != "options") {
            bail!("unknown field {k:?}; expected task, options, when, or unless");
        }
        let (Some(name), options) = (t.get(TASK).and_then(|v| v.as_str()), t.get("options")) else {
            bail!(shape);
        };
        let Some(options) = options.map_or(Some(toml::Table::new()), |o| o.as_table().cloned())
        else {
            bail!("the options of {name} must be a table");
        };
        entries.push(Entry {
            name: name.into(),
            options: BTreeMap::new(),
            gate,
        });
        pinned.push(options);
    }
    Ok((Set { entries, header }, pinned))
}

/// A bare list is an argv; a table is a `RawCommand` with `when`/`unless`.
fn command(v: &toml::Value, s: &Scope) -> anyhow::Result<Command> {
    match v {
        toml::Value::Array(a) => Ok(Command {
            gate: Gate::default(),
            argv: list(a, s, Mode::Argv)?,
            env: BTreeMap::new(),
            success_codes: zero(),
            cwd: None,
            allow_failure: false,
        }),
        toml::Value::Table(t) => {
            let mut t = t.clone();
            let gate = Gate::take(&mut t, s)?;
            let raw: RawCommand = toml::Value::Table(t).try_into()?;
            Ok(Command {
                gate,
                argv: list(&raw.argv, s, Mode::Argv)?,
                env: env_items(&raw.env, s).context("in env")?,
                success_codes: raw.success_codes,
                cwd: raw
                    .cwd
                    .as_deref()
                    .map(|x| Template::parse(x, Mode::Final, s.matrix, s.options))
                    .transpose()
                    .context("in cwd")?,
                allow_failure: raw.allow_failure,
            })
        }
        other => bail!("commands entries must be lists or tables, not {other}"),
    }
}

/// Parses the project's tasks (`zox.toml` or `[tool.zox]`) and checks every family, whatever a
/// run selects: every placeholder as it is read, then each cell's dependencies, executables,
/// `cpus` and resolution, as far as they read no option.
pub fn parse(root: &Path) -> anyhow::Result<Project> {
    let Tier1 {
        file,
        text,
        table,
        label,
        prefix,
    } = tier1(root)?;
    let zox: Zox = table.try_into().with_context(|| match label {
        "" => "in [tool.zox]".to_string(),
        _ => format!("in {}", label.trim()),
    })?;
    // The project `[env]` may test only `env.*` and `host.*`.
    let bare = Scope {
        options: None,
        matrix: None,
        posargs: false,
    };
    let env = env_items(&zox.env, &bare)
        .and_then(|env| no_tmp(env.values()).map(|()| env))
        .with_context(|| format!("in {label}[{prefix}env]"))?;
    let header = format!("{label}[{prefix}dev]");
    let dev = dev(zox.dev, header.clone()).with_context(|| format!("in {header}"))?;
    let mut p = Project {
        root: root.to_path_buf(),
        file,
        env,
        families: IndexMap::new(),
        cells: IndexMap::new(),
        sets: IndexMap::new(),
        names: Vec::new(),
        dev,
    };
    let mut pinned = Vec::new();
    for (name, value) in zox.tasks {
        let header = format!("{label}[{prefix}tasks.{name}]");
        p.names.push(name.clone());
        if let Some(t) = value.as_table()
            && t.contains_key("tasks")
        {
            let (s, opts) =
                set(&name, t, header.clone()).with_context(|| format!("in {header}"))?;
            p.sets.insert(name.clone(), s);
            pinned.push((name, opts));
            continue;
        }
        let raw: RawTask = value
            .clone()
            .try_into()
            .with_context(|| format!("in {header}"))?;
        if let Some(table) = value.as_table() {
            runtime_keys(table, raw.runtime).with_context(|| format!("in {header}"))?;
        }
        let line = header_line(&text, prefix, &name);
        let (matrix, all) = cells(&name, &raw).with_context(|| format!("in {header}"))?;
        let fam = family(raw, &matrix, header.clone(), line, true)
            .with_context(|| format!("in {header}"))?;
        if let Some((o, n)) =
            dev_sources(&fam.options).find(|(_, n)| !p.dev.family.options.contains_key(*n))
        {
            bail!("in {header}: option {o}: {{ dev = {n:?} }} names no [dev] option");
        }
        let family = name;
        for params in all {
            let id = cell_id(&family, &params);
            p.cells.insert(
                id.clone(),
                Cell {
                    id,
                    family: family.clone(),
                    params,
                },
            );
        }
        p.families.insert(family, fam);
    }
    // Every family, cell and set is indexed first, so a set or dependency may name a later one.
    p.check_sets(pinned)?;
    for cell in p.cells.values() {
        let fam = &p.families[&cell.family];
        p.check_cell(cell, fam)
            .with_context(|| format!("in {}", fam.header))?;
    }
    Ok(p)
}

/// Parses `[dev]`, or an empty one: a family with no matrix, an editable install, no posargs,
/// and none of `zox dev`'s own flag names as an option.
fn dev(v: Option<toml::Value>, header: String) -> anyhow::Result<Dev> {
    let v = v.unwrap_or_else(|| toml::Value::Table(toml::Table::new()));
    let only: RawDev = v.clone().try_into()?;
    let mut raw: RawTask = v.try_into()?;
    raw.package = PackageMode::Editable;
    if let Some(n) = raw
        .options
        .keys()
        .find(|n| DEV_RESERVED.contains(&n.as_str()))
    {
        bail!("option name {n:?} is zox dev's own flag; pick another name");
    }
    let family = family(raw, &IndexMap::new(), header, 0, false)?;
    if let Some((o, _)) = dev_sources(&family.options).next() {
        bail!("option {o}: a [dev] option can't default to a dev answer");
    }
    for (i, cmd) in family.commands.iter().enumerate() {
        let mut tokens = cmd
            .argv
            .iter()
            .flat_map(|it| it.values.iter().chain(&it.otherwise));
        if tokens.any(Template::is_posargs) {
            bail!("zox dev takes no posargs: {{posargs}} in command {}", i + 1);
        }
    }
    let commands = &family.commands;
    let items = commands
        .iter()
        .flat_map(|c| c.argv.iter().chain(c.env.values()));
    no_tmp(items)?;
    Ok(Dev {
        family,
        uv_default_groups: only.groups.is_none(),
    })
}

/// Rejects `{tmp}` where `zox dev`'s commands read it, in `[dev]` and the project `[env]`: they
/// run in no task, so they have no temp directory.
fn no_tmp<'a>(items: impl IntoIterator<Item = &'a Item>) -> anyhow::Result<()> {
    items
        .into_iter()
        .flat_map(|it| it.values.iter().chain(&it.otherwise))
        .try_for_each(Template::check_no_tmp)
}

/// Each option's `{ dev = "NAME" }` sources, as (option, NAME).
fn dev_sources(options: &IndexMap<String, OptDecl>) -> impl Iterator<Item = (&str, &str)> {
    options.iter().flat_map(|(o, d)| {
        d.default.iter().filter_map(move |s| match s {
            crate::options::Source::Dev(n) => Some((o.as_str(), n.as_str())),
            _ => None,
        })
    })
}

/// Adds a wheel build node for each distinct (python request, prerequisites, sdist) among the
/// graph's `wheel` and `sdist` tasks, and points each task at its build.
pub fn add_builds(g: &mut TaskGraph) -> anyhow::Result<()> {
    // Wheel tasks share a build only when their python request and prerequisites match, so a
    // build never reads the checkout before a consumer's prerequisites (e.g. a fixer) finish.
    for task in g.tasks.values_mut().filter(|t| t.package.builds()) {
        let sdist = task.package == PackageMode::Sdist;
        let mut params: Vec<String> = Vec::new();
        if !task.depends_on.is_empty() {
            let deps = serde_json::to_string(&task.depends_on)?;
            params.push(format!("after={}", short_hash(&deps)));
        }
        if sdist {
            params.push("via=sdist".into());
        }
        // A request such as `>=3.11,<3.13` would make the ID ambiguous or unquotable.
        params.extend(task.python.iter().map(|p| match id_safe(p) {
            true => format!("python={p}"),
            false => format!("python-sha={}", short_hash(p)),
        }));
        let id = if params.is_empty() {
            WHEEL.to_string()
        } else {
            format!("{WHEEL}[{}]", params.join(","))
        };
        g.builds.entry(id.clone()).or_insert_with(|| BuildNode {
            id: id.clone(),
            python: task.python.clone(),
            depends_on: task.depends_on.clone(),
            sdist,
        });
        task.build_dep = Some(id);
    }
    Ok(())
}

/// Checks a selected plan against the checkout, for the files uv reads. Checked after selection,
/// so a project without them can still list its tasks and run the ones that do not need them.
pub fn require_inputs(g: &TaskGraph, root: &Path) -> anyhow::Result<()> {
    require_pyproject(g, root)?;
    require_lock(g, root)
}

/// A Python task that installs the project or dependency groups needs `pyproject.toml`, which
/// must define the groups and extras the task names.
pub fn require_pyproject(g: &TaskGraph, root: &Path) -> anyhow::Result<()> {
    let pyproject = root.join("pyproject.toml");
    if pyproject.is_file() {
        return require_defined(g, root);
    }
    for t in g.tasks.values().filter(|t| t.runtime == Runtime::Python) {
        let what = match (t.package, t.env_spec.groups.is_empty()) {
            (PackageMode::None, true) => continue,
            (PackageMode::None, false) => "dependency groups",
            _ => "the project",
        };
        bail!(
            "task {} installs {what}, which needs {}",
            t.id,
            pyproject.display()
        );
    }
    Ok(())
}

/// Stops at a group or extra `pyproject.toml` doesn't define, which uv would reject only once
/// other tasks had started. Names it can't be sure of are left to uv.
fn require_defined(g: &TaskGraph, root: &Path) -> anyhow::Result<()> {
    let (_, doc) = read_toml(&root.join("pyproject.toml"))?;
    let project = doc.get("project");
    let workspace = doc.get("tool").and_then(|t| t.get("uv")?.get("workspace"));
    // At a workspace root with no `[project]`, uv also takes the members' groups and extras.
    let groups: Option<Vec<String>> = (project.is_some() || workspace.is_none()).then(|| {
        let facts = crate::scaffold::Facts::from_doc(&doc, root);
        facts.groups.into_keys().collect()
    });
    // Without a `[project]` that lists them all, the build backend may define extras.
    let dynamic = project
        .and_then(|p| p.get("dynamic")?.as_array())
        .is_some_and(|d| {
            d.iter()
                .any(|f| f.as_str() == Some("optional-dependencies"))
        });
    let extras: Option<Vec<String>> = project.filter(|_| !dynamic).map(|p| {
        p.get("optional-dependencies")
            .and_then(|e| e.as_table())
            .map(|e| e.keys().cloned().collect())
            .unwrap_or_default()
    });
    for t in g.tasks.values().filter(|t| t.runtime == Runtime::Python) {
        for (what, wanted, defined) in [
            ("group", &t.env_spec.groups, &groups),
            ("extra", &t.env_spec.extras, &extras),
        ] {
            let Some(defined) = defined else { continue };
            let known = |n: &String| defined.iter().any(|d| normalize(d) == normalize(n));
            if let Some(n) = wanted.iter().find(|n| !known(n)) {
                bail!(
                    "task {} installs {what} {n:?}, which pyproject.toml doesn't define; it has {}",
                    t.id,
                    match defined.is_empty() {
                        true => "none".into(),
                        false => defined.join(", "),
                    }
                );
            }
        }
    }
    Ok(())
}

/// A `locked` or `frozen` Python task that installs anything needs `uv.lock`.
pub fn require_lock(g: &TaskGraph, root: &Path) -> anyhow::Result<()> {
    let lock = root.join("uv.lock");
    if lock.is_file() {
        return Ok(());
    }
    for t in g.tasks.values().filter(|t| t.runtime == Runtime::Python) {
        if !matches!(t.env_spec.mode, EnvMode::Resolved { .. }) && !t.is_empty_env() {
            bail!(
                "task {} has env_mode = \"locked\" or \"frozen\", which needs {}; run `uv lock` or use env_mode = \"resolved\"",
                t.id,
                lock.display()
            );
        }
    }
    Ok(())
}

fn header_line(text: &str, prefix: &str, family: &str) -> usize {
    let plain = format!("[{prefix}tasks.{family}]");
    let quoted = format!("[{prefix}tasks.\"{family}\"]");
    text.lines()
        .position(|l| l.trim() == plain || l.trim() == quoted)
        .map_or(1, |i| i + 1)
}

/// Whether `s` can appear verbatim as a family name, matrix key, or value inside an ID.
fn id_safe(s: &str) -> bool {
    !s.is_empty() && !s.contains(FORBIDDEN) && !s.contains(char::is_control)
}

pub(crate) fn check_name(what: &str, name: &str) -> anyhow::Result<()> {
    if !id_safe(name) {
        bail!(
            "{what} {name:?} must be non-empty and must not contain , [ ] = \" \\ or control characters"
        );
    }
    Ok(())
}

/// Matrix keys and their values, in declaration order.
type Matrix = IndexMap<String, Vec<String>>;

/// Validates one family and expands its matrix, less `exclude`, into cells' parameters.
fn cells(family: &str, raw: &RawTask) -> anyhow::Result<(Matrix, Vec<BTreeMap<String, String>>)> {
    check_name("family", family)?;
    if family == WHEEL {
        bail!("the family name {WHEEL:?} is reserved for wheel build nodes");
    }
    let mut matrix = Matrix::new();
    for (key, values) in &raw.matrix {
        check_name("matrix key", key)?;
        if values.is_empty() {
            bail!("matrix.{key} is empty");
        }
        let mut strings = Vec::with_capacity(values.len());
        for v in values {
            let Some(s) = v.as_str() else {
                bail!("matrix.{key}: {v} is not a string; quote it as \"{v}\"");
            };
            check_name(&format!("matrix.{key} value"), s)?;
            strings.push(s.to_string());
        }
        matrix.insert(key.clone(), strings);
    }
    for entry in &raw.exclude {
        for (key, value) in entry {
            match matrix.get(key) {
                None => bail!("exclude key {key:?} is not a matrix key"),
                Some(values) if !values.contains(value) => {
                    bail!("exclude value {key} = {value:?} is not in matrix.{key}")
                }
                Some(_) => {}
            }
        }
    }
    // A host task's matrix key `resolution` is a plain value.
    if raw.runtime == Runtime::Python
        && raw.env_mode != RawMode::Resolved
        && (raw.resolution.is_some() || matrix.contains_key("resolution"))
    {
        bail!("resolution requires env_mode = \"resolved\"");
    }
    if raw.env_mode != RawMode::Resolved && !raw.packages.is_empty() {
        bail!(
            "packages requires env_mode = \"resolved\"; locked and frozen envs install only from uv.lock"
        );
    }
    if raw.package == PackageMode::None && !raw.extras.is_empty() {
        bail!("extras requires package = \"editable\" or \"wheel\"");
    }

    let mut cells: Vec<BTreeMap<String, String>> = vec![BTreeMap::new()];
    for (key, values) in &matrix {
        cells = cells
            .into_iter()
            .flat_map(|cell| {
                values.iter().map(move |v| {
                    let mut cell = cell.clone();
                    cell.insert(key.clone(), v.clone());
                    cell
                })
            })
            .collect();
    }
    cells.retain(|cell| {
        !raw.exclude
            .iter()
            .any(|e| e.iter().all(|(k, v)| cell.get(k) == Some(v)))
    });
    if cells.is_empty() {
        bail!("every matrix cell is excluded");
    }
    Ok((matrix, cells))
}

fn cell_id(family: &str, params: &BTreeMap<String, String>) -> String {
    if params.is_empty() {
        family.to_string()
    } else {
        let cell: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
        format!("{family}[{}]", cell.join(","))
    }
}

impl Project {
    /// Every cell, in declaration order.
    pub fn cells(&self) -> impl Iterator<Item = &Cell> {
        self.cells.values()
    }

    pub fn cell(&self, id: &str) -> Option<&Cell> {
        self.cells.get(id)
    }

    /// Whether a bare `zox` runs this cell: `default`, a bool or a condition.
    pub fn is_default(&self, id: &str, host: &Host, seen: &mut InputProvenance) -> bool {
        let cell = &self.cells[id];
        let none = BTreeMap::new();
        let mut f = Facts {
            host,
            seen,
            matrix: &cell.params,
            options: &none,
            posargs: false,
        };
        let fam = &self.families[&cell.family];
        fam.default.as_ref().is_some_and(|g| g.keeps(&mut f))
    }

    pub fn set(&self, name: &str) -> Option<&Set> {
        self.sets.get(name)
    }

    /// Every `[tasks]` key, families and sets, in declaration order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The family a family name or task ID names.
    fn family_of(&self, name: &str) -> Option<&str> {
        match self.cells.get(name) {
            Some(c) => Some(&c.family),
            None => self.families.get_key_value(name).map(|(k, _)| k.as_str()),
        }
    }

    /// The families a set's entries reach at any depth, whatever their conditions, each once,
    /// in the order first reached.
    pub fn members(&self, set: &str) -> Vec<&str> {
        fn walk<'a>(p: &'a Project, set: &str, sets: &mut Vec<&'a str>, out: &mut Vec<&'a str>) {
            for e in &p.sets[set].entries {
                if p.sets.contains_key(&e.name) {
                    if !sets.contains(&e.name.as_str()) {
                        sets.push(&e.name);
                        walk(p, &e.name, sets, out);
                    }
                } else if let Some(f) = p.family_of(&e.name)
                    && !out.contains(&f)
                {
                    out.push(f);
                }
            }
        }
        let mut out = Vec::new();
        walk(self, set, &mut vec![], &mut out);
        out
    }

    /// The declaration the members of `set` share for option `name`; `None` when no member
    /// declares it, an error when two declare it with a different type or choices.
    pub fn set_option(&self, set: &str, name: &str) -> anyhow::Result<Option<&OptDecl>> {
        let mut found: Option<(&str, &OptDecl)> = None;
        for f in self.members(set) {
            let Some(d) = self.families[f].options.get(name) else {
                continue;
            };
            match found {
                None => found = Some((f, d)),
                Some((a, first)) if first.kind != d.kind => bail!(
                    "--{name} means different things to {a} and {f}; give it to one of them, \
                     as `zox run {a} --{name}`"
                ),
                Some(_) => {}
            }
        }
        Ok(found.map(|(_, d)| d))
    }

    /// The options a target takes: a family's or task ID's family's, or for a set, those of
    /// every member (the first declaration of a name); `None` for anything else.
    pub fn target_options(&self, target: &str) -> Option<IndexMap<String, OptDecl>> {
        if let Some(f) = self.family_of(target) {
            return Some(self.families[f].options.clone());
        }
        self.sets.get(target)?;
        let mut all = IndexMap::new();
        for f in self.members(target) {
            for (k, d) in &self.families[f].options {
                all.entry(k.clone()).or_insert_with(|| d.clone());
            }
        }
        Some(all)
    }

    /// The families and task IDs `set` runs on this host, each with its options: the ones its
    /// entry pins, under the ones in `given` (the command line's, or an outer set's) that the
    /// entry's target declares. Nearest the command line wins.
    pub fn expand(
        &self,
        set: &str,
        given: &BTreeMap<String, OptionValue>,
        host: &Host,
        seen: &mut InputProvenance,
    ) -> Vec<Leaf> {
        let mut out = Vec::new();
        for e in &self.sets[set].entries {
            if !e.applies(host, seen) {
                continue;
            }
            let mut options: BTreeMap<_, _> = e
                .options
                .iter()
                .map(|(k, v)| {
                    let (value, source) = (v.clone(), format!("set:{set}"));
                    (k.clone(), OptionValue { value, source })
                })
                .collect();
            for (k, v) in given {
                if self.target_option(&e.name, k).is_ok_and(|d| d.is_some()) {
                    options.insert(k.clone(), v.clone());
                }
            }
            match self.sets.contains_key(&e.name) {
                true => out.extend(self.expand(&e.name, &options, host, seen)),
                false => out.push(Leaf {
                    name: e.name.clone(),
                    options,
                    via: set.into(),
                }),
            }
        }
        out
    }

    /// The declaration of option `name` for a target: a family, task ID or set.
    fn target_option(&self, target: &str, name: &str) -> anyhow::Result<Option<&OptDecl>> {
        match self.family_of(target) {
            Some(f) => Ok(self.families[f].options.get(name)),
            None => self.set_option(target, name),
        }
    }

    /// An entry as typed on the command line: `lint --no-fix --level=b`.
    pub fn typed(&self, e: &Entry) -> String {
        let mut out = e.name.clone();
        for (k, v) in &e.options {
            let flag = self
                .target_option(&e.name, k)
                .is_ok_and(|d| d.is_some_and(|d| d.kind == Kind::Flag));
            match (flag, v.as_str()) {
                (true, "true") => out += &format!(" --{k}"),
                (true, _) => out += &format!(" --no-{k}"),
                _ => out += &format!(" --{k}={v}"),
            }
        }
        out
    }

    /// Checks every set once every task is known: its entries name something, it doesn't
    /// include itself, and the options it pins are declared and well typed. `pinned` holds each
    /// set's entries' `options` as written; they are stored normalized.
    fn check_sets(&mut self, pinned: Vec<(String, Vec<toml::Table>)>) -> anyhow::Result<()> {
        for (name, s) in &self.sets {
            let unknown = s
                .entries
                .iter()
                .map(|e| &e.name)
                .find(|n| !self.sets.contains_key(*n) && self.family_of(n).is_none());
            if let Some(n) = unknown {
                let hint = if n.contains('[') {
                    " (it may be excluded from its matrix)"
                } else {
                    ""
                };
                bail!(
                    "in {}: set {name} lists {n:?}, which is not a task ID, family or set{hint}",
                    s.header
                );
            }
        }
        for (name, s) in &self.sets {
            if let Some(path) = self.cycle(name) {
                bail!("in {}: set {name} includes itself: {path}", s.header);
            }
        }
        for (name, tables) in pinned {
            let s = &self.sets[&name];
            let mut fixed = Vec::new();
            for (e, t) in s.entries.iter().zip(&tables) {
                let mut m = BTreeMap::new();
                for (k, v) in t {
                    let target = &e.name;
                    let d = self
                        .target_option(target, k)
                        .with_context(|| format!("in {}", s.header))?;
                    let Some(d) = d else {
                        let what = match self.sets.contains_key(target) {
                            true => format!("no task in set {target} has option {k}"),
                            false => format!("{target} has no option {k}"),
                        };
                        bail!("in {}: {what}", s.header);
                    };
                    let v = literal(&d.kind, v, "value")
                        .with_context(|| format!("in {}: {target} option {k}", s.header))?;
                    m.insert(k.clone(), v);
                }
                fixed.push(m);
            }
            let s = &mut self.sets[&name];
            for (e, m) in s.entries.iter_mut().zip(fixed) {
                e.options = m;
            }
        }
        Ok(())
    }

    /// The path by which `set` includes itself, as `a → b → a`, if it does.
    fn cycle(&self, set: &str) -> Option<String> {
        fn walk<'a>(p: &'a Project, path: &mut Vec<&'a str>, seen: &mut Vec<&'a str>) -> bool {
            let at = path[path.len() - 1];
            for e in &p.sets[at].entries {
                if e.name == path[0] {
                    path.push(&e.name);
                    return true;
                }
                if p.sets.contains_key(&e.name) && !seen.contains(&e.name.as_str()) {
                    seen.push(&e.name);
                    path.push(&e.name);
                    if walk(p, path, seen) {
                        return true;
                    }
                    path.pop();
                }
            }
            false
        }
        let (start, _) = self.sets.get_key_value(set)?;
        let mut path = vec![start.as_str()];
        walk(self, &mut path, &mut vec![]).then(|| path.join(" → "))
    }

    /// The options a family declares.
    pub fn options(&self, family: &str) -> &IndexMap<String, OptDecl> {
        &self.families[family].options
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The options `[dev]` declares; none without a `[dev]` table.
    pub fn dev_options(&self) -> &IndexMap<String, OptDecl> {
        &self.dev.family.options
    }

    /// Resolves `[dev]`, given its resolved options, into the env `zox dev` builds.
    pub fn dev_task(
        &self,
        options: BTreeMap<String, OptionValue>,
        host: &Host,
        seen: &mut InputProvenance,
    ) -> anyhow::Result<DevTask> {
        let cell = Cell {
            id: "dev".into(),
            family: "dev".into(),
            params: BTreeMap::new(),
        };
        let spec = self
            .resolve(&cell, &self.dev.family, options, &[], host, seen)
            .with_context(|| format!("in {}", self.dev.family.header))?;
        Ok(DevTask {
            spec,
            uv_default_groups: self.dev.uv_default_groups,
        })
    }

    /// Resolves one cell into its TaskSpec, given its resolved options. A root receives the
    /// posargs; a task reached only through `depends_on` receives `None`.
    pub fn task(
        &self,
        id: &str,
        options: BTreeMap<String, OptionValue>,
        posargs: Option<&[String]>,
        host: &Host,
        seen: &mut InputProvenance,
    ) -> anyhow::Result<TaskSpec> {
        let cell = self
            .cells
            .get(id)
            .with_context(|| format!("{id:?} is not a task ID"))?;
        let fam = &self.families[&cell.family];
        self.resolve(cell, fam, options, posargs.unwrap_or(&[]), host, seen)
            .with_context(|| format!("in {}", fam.header))
    }

    /// Parse's static check of one cell, against its matrix values and no options. It
    /// evaluates no condition and reads nothing, so it checks every element, kept or not, and
    /// leaves whatever reads an option, or sits behind a condition, to plan time.
    fn check_cell(&self, cell: &Cell, fam: &Family) -> anyhow::Result<()> {
        let none = BTreeMap::new();
        let vars = Vars {
            matrix: &cell.params,
            options: &none,
            root: &self.root,
        };
        for item in &fam.depends_on {
            for d in item.values.iter().filter(|d| !d.reads_option()) {
                self.dependency(&cell.id, d.render(&vars))?;
            }
        }
        for (i, cmd) in fam.commands.iter().enumerate() {
            // The first item that can add a token; with none, the command is always empty.
            match cmd
                .argv
                .iter()
                .find(|it| !it.gate.is_empty() || !it.values.is_empty())
            {
                None => bail!("command {} has no executable: []", i + 1),
                Some(it) if it.gate.is_empty() => {
                    let first = &it.values[0];
                    let known = !first.reads_option() && !first.is_posargs();
                    if known && first.render(&vars).is_empty() {
                        bail!("command {} has no executable: {:?}", i + 1, first.src());
                    }
                }
                Some(_) => {}
            }
        }
        if let Cpus::Text(t) = &fam.cpus
            && !t.reads_option()
        {
            let v = t.render(&vars);
            cpu_budget(&v).with_context(|| format!("cpus = {:?} resolved to {v:?}", t.src()))?;
        }
        if fam.raw.runtime == Runtime::Python {
            resolution(&fam.raw, &cell.params)?;
        }
        Ok(())
    }

    /// The task or family `name` refers to, in `from`'s `depends_on`. A family name wins over an
    /// equal task ID (a single-cell family): fan-in stays correct if the family later grows
    /// matrix cells.
    fn dependency(&self, from: &str, name: String) -> anyhow::Result<DependencyRef> {
        if self.sets.contains_key(&name) {
            bail!(
                "task {from} depends on {name:?}, which is a set; a prerequisite runs with its \
                 default options, so list {name}'s tasks instead"
            );
        }
        if self.families.contains_key(&name) {
            return Ok(DependencyRef::Family(name));
        }
        if self.cells.contains_key(&name) {
            return Ok(DependencyRef::Task(name));
        }
        let hint = if name.contains('[') {
            " (it may be excluded from its matrix)"
        } else {
            ""
        };
        bail!("task {from} depends on {name:?}, which is not a task ID or family{hint}")
    }

    /// Resolves one reached cell with its real options: its conditions, its templates, and the
    /// checks only real values decide (an executable, a `cpus` value, a dependency's name).
    fn resolve(
        &self,
        cell: &Cell,
        fam: &Family,
        options: BTreeMap<String, OptionValue>,
        posargs: &[String],
        host: &Host,
        seen: &mut InputProvenance,
    ) -> anyhow::Result<TaskSpec> {
        let (raw, params, family, line) = (&fam.raw, &cell.params, &cell.family, fam.line);
        let values: BTreeMap<String, String> = options
            .iter()
            .map(|(k, v)| (k.clone(), v.value.clone()))
            .collect();
        let vars = Vars {
            matrix: params,
            options: &values,
            root: &self.root,
        };
        let mut f = Facts {
            host,
            seen,
            matrix: params,
            options: &values,
            posargs: !posargs.is_empty(),
        };
        let fin = |t: &Template| t.render(&vars);
        let pick = |items: &[Item], f: &mut Facts| -> Vec<String> {
            kept(items, f).into_iter().map(fin).collect()
        };
        // A dropped entry leaves the value below it in place.
        let env = |m: &BTreeMap<String, Item>, vars: &Vars, f: &mut Facts| {
            let mut out = BTreeMap::new();
            for (k, item) in m {
                if item.gate.keeps(f) {
                    out.insert(k.clone(), item.values[0].render(vars));
                }
            }
            out
        };
        let default = fam.default.as_ref().is_some_and(|g| g.keeps(&mut f));
        let cpus = match &fam.cpus {
            Cpus::Budget(b) => *b,
            Cpus::Text(t) => {
                let (s, v) = (t.src(), fin(t));
                cpu_budget(&v).with_context(|| {
                    let from: Vec<String> = options
                        .iter()
                        .filter(|(k, _)| t.options().any(|o| o == k.as_str()))
                        .map(|(k, o)| format!("option {k} from {}", o.source))
                        .collect();
                    match from.is_empty() {
                        true => format!("cpus = {s:?} resolved to {v:?}"),
                        false => format!("cpus = {s:?} resolved to {v:?} ({})", from.join(", ")),
                    }
                })?
            }
        };
        let python = match (raw.runtime, &fam.python) {
            (Runtime::Python, Some(p)) => Some(fin(p)),
            (Runtime::Python, None) => params.get("python").cloned(),
            _ => None,
        };
        let mode = match raw.env_mode {
            RawMode::Locked => EnvMode::Locked,
            RawMode::Frozen => EnvMode::Frozen,
            RawMode::Resolved => EnvMode::Resolved {
                resolution: resolution(raw, params)?,
            },
        };
        let mut commands = Vec::with_capacity(fam.commands.len());
        for (i, cmd) in fam.commands.iter().enumerate() {
            if !cmd.gate.keeps(&mut f) {
                continue;
            }
            let tokens = kept(&cmd.argv, &mut f);
            let argv: Vec<String> = tokens.iter().map(|t| fin(t)).collect();
            // An empty first token can never run. `[["{posargs}"]]` without posargs is left for
            // selection to reject, so it fails only when that task is actually selected.
            if argv.first().is_none_or(|a| a.is_empty()) {
                bail!("command {} has no executable: {argv:?}", i + 1);
            }
            // Only the `{posargs}` token splices; each argument is escaped once, never scanned.
            let argv = tokens
                .iter()
                .zip(argv)
                .flat_map(|(t, a)| match t.is_posargs() {
                    true => posargs.iter().map(|p| escape(p)).collect(),
                    false => vec![a],
                })
                .collect();
            commands.push(CommandSpec {
                argv,
                success_codes: cmd.success_codes.clone(),
                env: env(&cmd.env, &vars, &mut f),
                cwd: cmd.cwd.as_ref().map(fin).map(PathBuf::from),
                allow_failure: cmd.allow_failure,
            });
        }
        // The project `[env]` was parsed with no matrix or options, so `vars` renders it as is.
        let mut task_env = env(&self.env, &vars, &mut f);
        task_env.extend(env(&fam.env, &vars, &mut f));
        let task = TaskSpec {
            id: cell.id.clone(),
            family: family.to_string(),
            default,
            interactive: raw.interactive,
            params: params.clone(),
            options,
            cpus,
            runtime: raw.runtime,
            python,
            package: raw.package,
            env_spec: EnvSpec {
                mode,
                groups: pick(&fam.groups, &mut f),
                extras: pick(&fam.extras, &mut f),
                packages: pick(&fam.packages, &mut f),
            },
            external: raw.external.clone(),
            env: task_env,
            depends_on: Vec::new(),
            build_dep: None,
            commands,
            cwd: fam.cwd.as_ref().map(fin).map(PathBuf::from),
            source: ConfigSource {
                kind: SourceKind::Toml,
                file: self.file.clone(),
                line,
            },
        };
        let mut depends_on = Vec::with_capacity(fam.depends_on.len());
        for item in &fam.depends_on {
            if !item.gate.keeps(&mut f) {
                continue;
            }
            depends_on.push(self.dependency(&cell.id, fin(&item.values[0]))?);
        }
        Ok(TaskSpec { depends_on, ..task })
    }
}

/// A `cpus` string's value once its placeholders resolve: an integer or `"auto"`.
fn cpu_budget(v: &str) -> anyhow::Result<CpuBudget> {
    let value = v
        .parse::<i64>()
        .map_or_else(|_| toml::Value::String(v.into()), toml::Value::Integer);
    Ok(value.try_into()?)
}

/// The resolution a cell asks for: the task's own, else its `matrix.resolution` value.
fn resolution(
    raw: &RawTask,
    params: &BTreeMap<String, String>,
) -> anyhow::Result<ResolutionStrategy> {
    Ok(match (raw.resolution, params.get("resolution")) {
        (Some(r), _) => r,
        (None, Some(r)) => toml::Value::String(r.clone()).try_into().map_err(|_| {
            anyhow::anyhow!("matrix.resolution: {r:?} is not \"highest\" or \"lowest-direct\"")
        })?,
        (None, None) => ResolutionStrategy::Highest,
    })
}

/// Test helper: the plan with every family named, so every task resolves.
#[cfg(test)]
pub(crate) fn all(root: &Path, posargs: &[&str]) -> TaskGraph {
    let p = parse(root).unwrap();
    let mut targets: Vec<crate::select::Target> = Vec::new();
    for c in p.cells() {
        if !targets.iter().any(|t| t.name == c.family) {
            targets.push(crate::select::Target {
                name: c.family.clone(),
                options: BTreeMap::new(),
            });
        }
    }
    let r = crate::select::Request {
        targets,
        filters: crate::select::Filters::new(),
        posargs: posargs.iter().map(|s| s.to_string()).collect(),
        help: None,
    };
    crate::select::plan(&p, &r, &crate::cond::Host::current()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{DependencyRef, EnvMode, ResolutionStrategy};
    use crate::options::Kind;
    use crate::select::{Filters, Request, Target, plan};
    use std::fs;
    use tempfile::TempDir;

    const SPEC_EXAMPLE: &str = include_str!("../tests/fixtures/spec-example.toml");

    fn fixture(toml: &str, lockfile: bool) -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("pyproject.toml"), toml).unwrap();
        if lockfile {
            fs::write(dir.path().join("uv.lock"), "").unwrap();
        }
        dir
    }

    fn load_err(toml: &str) -> String {
        let dir = fixture(toml, false);
        format!("{:#}", parse(dir.path()).err().unwrap())
    }

    const SETS: &str = r#"
    [tool.zox.tasks.lint]
    options.fix = { type = "flag" }
    options.level = { choices = ["a", "b"], default = "a" }
    commands = [["ruff"]]

    [tool.zox.tasks.test]
    matrix = { python = ["3.12", "3.13"] }
    options.cov = { type = "flag" }
    options.workers = { type = "int", default = 1 }
    commands = [["pytest"]]

    [tool.zox.tasks.fix]
    tasks = [{ task = "lint", options = { fix = true } }]

    [tool.zox.tasks.check]
    tasks = ["fix", "test[python=3.13]", "later"]

    [tool.zox.tasks.later]
    commands = [["x"]]

    [tool.zox.tasks.docs]
    tasks = [{ task = "later", unless = { host.os = "windows" } }]
    "#;

    #[test]
    fn sets_parse_with_entries_in_order() {
        let p = parse(fixture(SETS, false).path()).unwrap();
        assert_eq!(p.names(), ["lint", "test", "fix", "check", "later", "docs"]);
        let check: Vec<_> = p
            .set("check")
            .unwrap()
            .entries
            .iter()
            .map(|e| &e.name)
            .collect();
        assert_eq!(check, ["fix", "test[python=3.13]", "later"]);
        assert_eq!(p.set("fix").unwrap().entries[0].options["fix"], "true");
        assert!(p.cells().all(|c| c.family != "check" && c.family != "fix"));
        assert!(p.set("lint").is_none());
        assert_eq!(p.members("check"), ["lint", "test", "later"]);
    }

    #[test]
    fn set_option_finds_one_meaning() {
        let p = parse(fixture(SETS, false).path()).unwrap();
        assert_eq!(
            p.set_option("check", "cov").unwrap().unwrap().kind,
            Kind::Flag
        );
        assert!(p.set_option("check", "nope").unwrap().is_none());
        let two = format!(
            "{SETS}\n[tool.zox.tasks.bench]\noptions.cov = {{ default = \"x\" }}\n\
            commands = [[\"b\"]]\n[tool.zox.tasks.both]\ntasks = [\"test\", \"bench\"]\n"
        );
        let p = parse(fixture(&two, false).path()).unwrap();
        let e = format!("{:#}", p.set_option("both", "cov").unwrap_err());
        assert!(
            e.contains("--cov means different things to test and bench"),
            "{e}"
        );
    }

    #[test]
    fn entries_render_as_typed_and_test_the_host() {
        let toml = format!(
            "{SETS}\n[tool.zox.tasks.more]\ntasks = [\
            {{ task = \"lint\", options = {{ fix = false, level = \"b\" }} }}, \
            {{ task = \"test\", options = {{ workers = 8 }} }}, \"later\"]\n"
        );
        let p = parse(fixture(&toml, false).path()).unwrap();
        let shown: Vec<_> = p
            .set("more")
            .unwrap()
            .entries
            .iter()
            .map(|e| p.typed(e))
            .collect();
        assert_eq!(
            shown,
            ["lint --no-fix --level=b", "test --workers=8", "later"]
        );
        let docs = &p.set("docs").unwrap().entries[0];
        let mut seen = InputProvenance::default();
        let on = |os: &str| Host {
            env: Default::default(),
            os: os.into(),
            arch: "x86_64".into(),
        };
        assert!(docs.applies(&on("linux"), &mut seen));
        assert!(!docs.applies(&on("windows"), &mut seen));
    }

    #[test]
    fn bad_sets_are_config_errors() {
        let lint = "[tool.zox.tasks.lint]\noptions.fix = { type = \"flag\" }\ncommands = [[\"r\"]]\n\
            [tool.zox.tasks.test]\nmatrix = { python = [\"3.12\"] }\ncommands = [[\"p\"]]\n";
        for (set, needle) in [
            ("[tool.zox.tasks.s]\ntasks = []", "tasks can't be empty"),
            (
                "[tool.zox.tasks.s]\ntasks = [\"lint\"]\ncommands = [[\"x\"]]",
                "a set takes only tasks, not commands",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [\"nope\"]",
                "set s lists \"nope\", which is not a task ID, family or set",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [\"test[python=3.9]\"]",
                "may be excluded from its matrix",
            ),
            (
                "[tool.zox.tasks.a]\ntasks = [\"b\"]\n[tool.zox.tasks.b]\ntasks = [\"a\"]",
                "set a includes itself: a → b → a",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [{ task = \"lint\", when = { opt.fix = true } }]",
                "not allowed here",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [{ task = \"lint\", options = { nope = true } }]",
                "lint has no option nope",
            ),
            (
                "[tool.zox.tasks.t]\ntasks = [\"lint\"]\n\
                 [tool.zox.tasks.s]\ntasks = [{ task = \"t\", options = { nope = true } }]",
                "no task in set t has option nope",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [{ task = \"lint\", options = { fix = \"yes\" } }]",
                "a flag's value must be true or false",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [{ task = \"lint\", extra = 1 }]",
                "unknown field \"extra\"; expected task, options, when, or unless",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [3]",
                "a set entry must be a string or { task = ..., options, when, unless }",
            ),
            (
                "[tool.zox.tasks.s]\ntasks = [{ options = { fix = true } }]",
                "a set entry must be a string or { task = ..., options, when, unless }",
            ),
            (
                "[tool.zox.tasks.\"a=b\"]\ntasks = [\"lint\"]",
                "set \"a=b\" must be non-empty",
            ),
            ("[tool.zox.tasks.zox-wheel]\ntasks = [\"lint\"]", "reserved"),
            (
                "[tool.zox.tasks.s]\ntasks = [\"lint\"]\n[tool.zox.tasks.r]\ndepends_on = [\"s\"]\n\
              commands = [[\"x\"]]",
                "task r depends on \"s\", which is a set; a prerequisite runs with its default \
              options, so list s's tasks instead",
            ),
        ] {
            let e = load_err(&format!("{lint}{set}\n"));
            assert!(e.contains(needle), "{set}\n=> {e}");
        }
    }

    fn request(targets: Vec<String>, posargs: &[&str]) -> Request {
        Request {
            targets: targets
                .into_iter()
                .map(|name| Target {
                    name,
                    options: BTreeMap::new(),
                })
                .collect(),
            filters: Filters::new(),
            posargs: posargs.iter().map(|s| s.to_string()).collect(),
            help: None,
        }
    }

    #[test]
    fn spec_example_loads() {
        let dir = fixture(SPEC_EXAMPLE, true);
        let g = all(dir.path(), &[]);
        let ids: Vec<&str> = g.tasks.keys().map(|s| s.as_str()).collect();
        assert_eq!(ids.first(), Some(&"lint"));
        assert_eq!(ids.iter().filter(|i| i.starts_with("test[")).count(), 14);
        assert_eq!(&ids[ids.len() - 2..], ["docs", "docs-serve"]);
        assert!(!ids.contains(&"test[django=5.0,python=3.11,resolution=highest]"));

        let t = &g.tasks["test[django=4.2,python=3.12,resolution=lowest-direct]"];
        assert_eq!(t.python.as_deref(), Some("3.12"));
        assert_eq!(
            t.env_spec.mode,
            EnvMode::Resolved {
                resolution: ResolutionStrategy::LowestDirect
            }
        );
        assert_eq!(t.env_spec.packages, ["django~=4.2.0"]);
        assert_eq!(t.commands[0].argv, ["pytest", "-n", "{cpus}"]);
        assert_eq!(t.commands[0].success_codes, [0, 5]);
        assert_eq!(t.depends_on, [DependencyRef::Family("lint".into())]);
        assert_eq!(t.params["django"], "4.2");

        let g = all(dir.path(), &["-x"]);
        let t = &g.tasks["test[django=4.2,python=3.12,resolution=lowest-direct]"];
        assert_eq!(t.commands[0].argv.last().map(|s| s.as_str()), Some("-x"));
        assert_eq!(g.provenance.posargs, ["-x"]);
        assert!(g.provenance.cpus >= 1);
    }

    #[test]
    fn rejects_unknown_field() {
        let e = load_err("[tool.zox.tasks.lint]\nfoo = 1\n");
        assert!(e.contains("foo") && e.contains("lint"), "{e}");
    }

    #[test]
    fn rejects_unknown_command_field() {
        let e = load_err(
            "[tool.zox.tasks.lint]\ncommands = [{ argv = [\"x\"], sucess_codes = [1] }]\n",
        );
        assert!(e.contains("sucess_codes"), "{e}");
    }

    #[test]
    fn rejects_non_string_matrix_value() {
        let e = load_err("[tool.zox.tasks.t]\nmatrix = { python = [3.11] }\n");
        assert!(e.contains("matrix.python") && e.contains("3.11"), "{e}");
    }

    #[test]
    fn rejects_forbidden_characters() {
        let e = load_err("[tool.zox.tasks.t]\nmatrix = { k = [\"a,b\"] }\n");
        assert!(e.contains("a,b"), "{e}");
        let e = load_err("[tool.zox.tasks.\"a=b\"]\n");
        assert!(e.contains("a=b"), "{e}");
        // DOT quoted strings cannot carry a trailing `\` or `\`+newline.
        let e = load_err("[tool.zox.tasks.t]\nmatrix = { k = ['a\\'] }\n");
        assert!(e.contains("matrix.k value"), "{e}");
        let e = load_err("[tool.zox.tasks.'a\"b']\n");
        assert!(e.contains("family"), "{e}");
        let e = load_err("[tool.zox.tasks.t]\nmatrix = { \"k\\nx\" = [\"a\"] }\n");
        assert!(e.contains("matrix key"), "{e}");
    }

    #[test]
    fn rejects_packages_with_locked() {
        let e = load_err("[tool.zox.tasks.t]\npackages = [\"ruff\"]\n");
        assert!(e.contains("packages"), "{e}");
    }

    #[test]
    fn rejects_extras_without_package() {
        let e = load_err("[tool.zox.tasks.t]\nenv_mode = \"resolved\"\nextras = [\"cpu\"]\n");
        assert!(e.contains("extras"), "{e}");
    }

    #[test]
    fn rejects_resolution_without_resolved() {
        let e = load_err("[tool.zox.tasks.t]\nresolution = \"lowest-direct\"\n");
        assert!(e.contains("resolution"), "{e}");
        let e = load_err("[tool.zox.tasks.t]\nmatrix = { resolution = [\"highest\"] }\n");
        assert!(e.contains("resolution"), "{e}");
    }

    #[test]
    fn rejects_zero_cpus() {
        let e = load_err("[tool.zox.tasks.t]\ncpus = 0\n");
        assert!(e.contains("cpus"), "{e}");
    }

    #[test]
    fn rejects_unknown_dependency() {
        let e = load_err("[tool.zox.tasks.t]\ndepends_on = [\"nope\"]\n");
        assert!(e.contains("nope"), "{e}");
    }

    #[test]
    fn rejects_excluded_dependency() {
        let e = load_err(
            "[tool.zox.tasks.a]\nmatrix = { python = [\"3.11\", \"3.12\"] }\nexclude = [{ python = \"3.11\" }]\n\
             [tool.zox.tasks.b]\ndepends_on = [\"a[python=3.11]\"]\n",
        );
        assert!(e.contains("a[python=3.11]"), "{e}");
    }

    #[test]
    fn rejects_unknown_exclude_key() {
        let e = load_err(
            "[tool.zox.tasks.a]\nmatrix = { python = [\"3.11\"] }\nexclude = [{ pyhton = \"3.11\" }]\n",
        );
        assert!(e.contains("pyhton"), "{e}");
    }

    #[test]
    fn rejects_reserved_family() {
        let e = load_err("[tool.zox.tasks.zox-wheel]\n");
        assert!(e.contains("zox-wheel"), "{e}");
    }

    #[test]
    fn lockfile_is_required_only_by_selected_locked_tasks() {
        let dir = fixture(
            "[tool.zox.tasks.lint]\nenv_mode = \"resolved\"\npackages = [\"ruff\"]\n\
             [tool.zox.tasks.t]\ngroups = [\"test\"]\n\
             [dependency-groups]\ntest = []\n",
            false,
        );
        let p = parse(dir.path()).expect("a missing uv.lock is not a config error");
        let host = crate::cond::Host::current();
        let pick = |target: &str| plan(&p, &request(vec![target.to_string()], &[]), &host).unwrap();
        assert!(require_inputs(&pick("lint"), dir.path()).is_ok());
        let e = format!("{:#}", require_inputs(&pick("t"), dir.path()).unwrap_err());
        assert!(e.contains("uv lock") && e.contains("t"), "{e}");
    }

    #[test]
    fn rejects_posargs_in_env() {
        let e = load_err("[tool.zox.tasks.t]\nenv = { X = \"{posargs}\" }\n");
        assert!(e.contains("{posargs}"), "{e}");
    }

    #[test]
    fn empty_locked_env_needs_no_lockfile() {
        let dir = fixture("[tool.zox.tasks.t]\ncommands = [[\"true\"]]\n", false);
        assert!(parse(dir.path()).is_ok());
    }

    #[test]
    fn wheel_tasks_share_build_nodes() {
        let dir = fixture(
            "[tool.zox.tasks.a]\npackage = \"wheel\"\npython = \"3.12\"\n\
             [tool.zox.tasks.b]\npackage = \"wheel\"\npython = \"3.12\"\n\
             [tool.zox.tasks.c]\npackage = \"wheel\"\n",
            true,
        );
        let g = all(dir.path(), &[]);
        assert_eq!(
            g.tasks["a"].build_dep.as_deref(),
            Some("zox-wheel[python=3.12]")
        );
        assert_eq!(
            g.tasks["b"].build_dep.as_deref(),
            Some("zox-wheel[python=3.12]")
        );
        assert_eq!(g.tasks["c"].build_dep.as_deref(), Some("zox-wheel"));
        let builds: Vec<&str> = g.builds.keys().map(|s| s.as_str()).collect();
        assert_eq!(builds, ["zox-wheel[python=3.12]", "zox-wheel"]);
    }

    #[test]
    fn sdist_tasks_build_apart_from_wheel_tasks() {
        let dir = fixture(
            "[tool.zox.tasks.a]\npackage = \"wheel\"\npython = \"3.12\"\n\
             [tool.zox.tasks.b]\npackage = \"sdist\"\npython = \"3.12\"\n",
            true,
        );
        let g = all(dir.path(), &[]);
        let b = g.tasks["b"].build_dep.as_deref().unwrap();
        assert_eq!(b, "zox-wheel[via=sdist,python=3.12]");
        assert!(g.builds[b].sdist);
        assert!(!g.builds["zox-wheel[python=3.12]"].sdist);
    }

    /// A project whose tasks live in `zox.toml`, beside a `pyproject.toml` without `[tool.zox]`.
    fn standalone(zox: &str) -> TempDir {
        let dir = fixture("[project]\nname = \"demo\"\n", false);
        fs::write(dir.path().join("zox.toml"), zox).unwrap();
        dir
    }

    #[test]
    fn zox_toml_holds_the_tasks() {
        let dir = standalone("# tasks\n[tasks.lint]\ncommands = [[\"ruff\", \"check\"]]\n");
        let sub = dir.path().join("src");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(find_root(&sub).unwrap(), dir.path());
        let g = all(dir.path(), &[]);
        let src = &g.tasks["lint"].source;
        assert_eq!(src.file, dir.path().join("zox.toml"));
        assert_eq!(src.line, 2);
    }

    #[test]
    fn zox_toml_and_tool_zox_conflict() {
        let dir = fixture("[tool.zox.tasks.a]\n", false);
        fs::write(dir.path().join("zox.toml"), "[tasks.b]\n").unwrap();
        let e = format!("{:#}", parse(dir.path()).err().unwrap());
        assert!(e.contains("both configure zox"), "{e}");
    }

    #[test]
    fn zox_toml_errors_name_the_file() {
        let e = format!(
            "{:#}",
            parse(standalone("[tasks.t]\ncpus = 0\n").path())
                .err()
                .unwrap()
        );
        assert!(e.contains("in zox.toml [tasks.t]"), "{e}");
        // The [tool.zox] spelling does not belong in zox.toml.
        let e = format!(
            "{:#}",
            parse(standalone("[tool.zox.tasks.t]\n").path())
                .err()
                .unwrap()
        );
        assert!(e.contains("in zox.toml") && e.contains("tool"), "{e}");
    }

    #[test]
    fn find_root_walks_up() {
        let dir = fixture("[tool.zox.tasks.t]\n", false);
        let sub = dir.path().join("a/b");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("pyproject.toml"), "[project]\nname = \"inner\"\n").unwrap();
        assert_eq!(find_root(&sub).unwrap(), dir.path());
    }

    #[test]
    fn wheel_build_waits_for_consumer_deps() {
        let dir = fixture(
            "[tool.zox.tasks.lint]\n\
             [tool.zox.tasks.a]\npackage = \"wheel\"\npython = \"3.12\"\ndepends_on = [\"lint\"]\n\
             [tool.zox.tasks.b]\npackage = \"wheel\"\npython = \"3.12\"\n",
            true,
        );
        let g = all(dir.path(), &[]);
        let build_a = g.tasks["a"].build_dep.clone().unwrap();
        let build_b = g.tasks["b"].build_dep.clone().unwrap();
        assert_ne!(build_a, build_b);
        assert_eq!(build_b, "zox-wheel[python=3.12]");
        assert!(build_a.starts_with("zox-wheel[after="), "{build_a}");
        assert_eq!(g.deps(&build_a), ["lint"]);
        let order = crate::ir::topo_order(&g).unwrap();
        let pos = |id: &str| order.iter().position(|o| o == id).unwrap();
        assert!(pos("lint") < pos(&build_a));
    }

    #[test]
    fn rejects_command_without_executable() {
        for cmds in ["[[]]", "[[\"\"]]", "[{ argv = [] }]", "[[{ add = [] }]]"] {
            for default in ["", "default = false\n"] {
                let e = load_err(&format!("[tool.zox.tasks.t]\n{default}commands = {cmds}\n"));
                assert!(e.contains("executable"), "{cmds}: {e}");
            }
        }
    }

    #[test]
    fn bad_matrix_resolution_fails_at_parse() {
        let e = load_err(
            "[tool.zox.tasks.t]\ndefault = false\nenv_mode = \"resolved\"\n\
             matrix = { resolution = [\"newest\"] }\n",
        );
        assert!(
            e.contains("matrix.resolution") && e.contains("newest"),
            "{e}"
        );
    }

    #[test]
    fn dependency_on_a_later_family_parses() {
        let dir = fixture(
            "[tool.zox.tasks.a]\ndepends_on = [\"b\"]\n[tool.zox.tasks.b]\ncommands = [[\"x\"]]\n",
            false,
        );
        parse(dir.path()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn parse_reads_no_option_sources() {
        let (dir, outside) = (
            fixture(
                "[tool.zox.tasks.t]\noptions.d = { default = [{ file = \"f\" }, \"x\"] }\n",
                false,
            ),
            TempDir::new().unwrap(),
        );
        fs::write(outside.path().join("secret"), "a").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("f")).unwrap();
        let p = parse(dir.path()).unwrap();
        let e = plan(&p, &request(vec!["t".into()], &[]), &Host::current()).unwrap_err();
        assert!(format!("{e:#}").contains("outside the project"), "{e:#}");
    }

    #[test]
    fn posargs_only_command_loads_without_posargs() {
        let dir = fixture("[tool.zox.tasks.t]\ncommands = [[\"{posargs}\"]]\n", false);
        let p = parse(dir.path()).unwrap();
        let host = Host::current();
        let mut seen = InputProvenance::default();
        let t = p
            .task("t", BTreeMap::new(), None, &host, &mut seen)
            .unwrap();
        assert!(t.commands[0].argv.is_empty());
    }

    #[test]
    fn wheel_ids_encode_unsafe_python_requests() {
        let dir = fixture(
            "[tool.zox.tasks.a]\npackage = \"wheel\"\npython = '/tmp/back\\\"quote/python'\n\
             [tool.zox.tasks.b]\npackage = \"wheel\"\npython = \">=3.11,<3.13\"\n",
            true,
        );
        let g = all(dir.path(), &[]);
        for (task, python) in [("a", "/tmp/back\\\"quote/python"), (("b"), ">=3.11,<3.13")] {
            let id = g.tasks[task].build_dep.clone().unwrap();
            assert_eq!(
                id,
                format!("zox-wheel[python-sha={}]", crate::ir::short_hash(python))
            );
            assert_eq!(g.builds[&id].python.as_deref(), Some(python));
        }
    }

    #[test]
    fn unselected_errors_fail_parse() {
        for bad in [
            "commands = [[\"x\", \"{matrix.nope}\"]]",
            "depends_on = [\"lnit\"]",
        ] {
            let e = load_err(&format!(
                "[tool.zox.tasks.lint]\n[tool.zox.tasks.docs]\ndefault = false\n{bad}\n"
            ));
            assert!(e.contains("docs"), "{bad}: {e}");
        }
    }

    #[test]
    fn unknown_option_placeholder_fails_parse() {
        let e = load_err(
            "[tool.zox.tasks.lint]\n[tool.zox.tasks.docs]\ndefault = false\ncommands = [[\"x\", \"{opt.nope}\"]]\n",
        );
        assert!(e.contains("nope") && e.contains("docs"), "{e}");
    }

    #[test]
    fn option_dependent_cpus_are_checked_at_plan_time() {
        let dir = fixture(
            "[tool.zox.tasks.t]\noptions.workers = { default = \"auto\" }\ncpus = \"{opt.workers}\"\n",
            false,
        );
        assert_eq!(all(dir.path(), &[]).tasks["t"].cpus, CpuBudget::Auto);
        let e = load_err("[tool.zox.tasks.t]\ndefault = false\ncpus = \"{opt.nope}\"\n");
        assert!(e.contains("nope"), "{e}");
    }

    #[test]
    fn option_dependent_dependencies_still_check_placeholders() {
        for dep in ["build-{opt.nope}", "build-{opt.kind}-{matrix.nope}"] {
            let e = load_err(&format!(
                "[tool.zox.tasks.lint]\n[tool.zox.tasks.docs]\ndefault = false\n\
                 options.kind = {{ default = \"a\" }}\ndepends_on = [\"{dep}\"]\n"
            ));
            assert!(e.contains("nope") && e.contains("docs"), "{dep}: {e}");
        }
    }

    #[test]
    fn scope_errors() {
        let task = "[tool.zox.tasks.t]\nmatrix = { python = [\"3.11\"] }\noptions.x = { type = \"flag\" }\n";
        for (extra, fragment) in [
            ("default = { opt.x = true }\n", "not allowed here"),
            ("default = { posargs = true }\n", "not allowed here"),
        ] {
            let e = load_err(&format!("{task}{extra}"));
            assert!(e.contains(fragment), "{extra}: {e}");
        }
        for (env, fragment) in [
            (
                "X = { value = \"1\", when = { matrix.python = \"3.11\" } }\n",
                "not allowed here",
            ),
            ("X = \"{matrix.python}\"\n", "unknown"),
        ] {
            let e = load_err(&format!("[tool.zox.env]\n{env}{task}"));
            assert!(e.contains(fragment), "{env}: {e}");
        }
    }

    #[test]
    fn else_values_are_checked_at_parse() {
        let e = load_err(
            "[tool.zox.tasks.t]\ndefault = false\npackage = \"editable\"\noptions.x = { type = \"flag\" }\n\
             extras = [{ add = [\"a\"], when = { opt.x = true }, else = [\"{opt.nope}\"] }]\n",
        );
        assert!(e.contains("nope"), "{e}");
    }

    #[test]
    fn else_package_under_a_braced_root_parses() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("checkout{");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("pyproject.toml"),
            "[tool.zox.tasks.t]\nenv_mode = \"resolved\"\n\
             packages = [{ add = [], when = { env.CI = true }, else = [\"{root}/w.whl\"] }]\n",
        )
        .unwrap();
        parse(&root).unwrap();
    }

    #[test]
    fn braced_root_with_posargs_renders_once() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("checkout{");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("pyproject.toml"),
            "[tool.zox.tasks.t]\nenv_mode = \"resolved\"\ncwd = \"{root}/w\"\n\
             packages = [\"{root}/w.whl\"]\ncommands = [[\"echo\", \"{root}\", \"{posargs}\"]]\n",
        )
        .unwrap();
        let g = all(&root, &["y"]);
        let t = &g.tasks["t"];
        let r = root.to_str().unwrap();
        assert_eq!(t.commands[0].argv, ["echo", &r.replace('{', "{{"), "y"]);
        assert_eq!(t.cwd, Some(root.join("w")));
        assert_eq!(t.env_spec.packages, [format!("{r}/w.whl")]);
    }

    #[test]
    fn placeholder_errors_name_their_field() {
        let e = load_err(
            "[tool.zox.tasks.t]\ndefault = false\ncommands = [[\"echo\", \"{opt.nope}\"]]\n",
        );
        assert!(e.contains("command 1") && e.contains("nope"), "{e}");
        let e = load_err("[tool.zox.tasks.t]\ndefault = false\nenv = { X = \"{matrix.nope}\" }\n");
        assert!(e.contains("env") && e.contains("nope"), "{e}");
    }

    #[test]
    fn escaped_option_text_in_a_dependency_is_checked_at_parse() {
        let e =
            load_err("[tool.zox.tasks.t]\ndefault = false\ndepends_on = [\"build-{{opt.x}}\"]\n");
        assert!(
            e.contains("build-{opt.x}") && e.contains("not a task ID or family"),
            "{e}"
        );
    }

    #[test]
    fn escaped_option_text_in_cpus_is_checked_at_parse() {
        let e = load_err("[tool.zox.tasks.t]\ndefault = false\ncpus = \"{{opt.x}}\"\n");
        assert!(e.contains("cpus"), "{e}");
    }

    #[test]
    fn else_argv_checks_posargs_placement_at_parse() {
        let e = load_err(
            "[tool.zox.tasks.t]\ndefault = false\noptions.x = { type = \"flag\" }\n\
             commands = [[\"echo\", { add = [\"ok\"], when = { opt.x = false }, else = [\"prefix{posargs}\"] }]]\n",
        );
        assert!(e.contains("whole argv token"), "{e}");
    }

    /// The backticked names after "expected" in a serde error: a struct's fields, or an enum's
    /// variants.
    fn expected(err: impl std::fmt::Display) -> Vec<String> {
        let e = err.to_string();
        let tail = &e[e.find("expected").expect("serde says what it expected")..];
        tail.split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    fn fields<T: serde::de::DeserializeOwned>() -> Vec<String> {
        expected(toml::from_str::<T>("zzz_unknown = 0").err().unwrap())
    }

    fn variants<T: serde::de::DeserializeOwned>() -> Vec<String> {
        #[derive(Deserialize)]
        struct W<T> {
            #[allow(dead_code)]
            v: T,
        }
        expected(toml::from_str::<W<T>>("v = \"zzz\"").err().unwrap())
    }

    #[test]
    fn dev_table_resolves_like_a_task() {
        let dir = fixture(
            "[tool.zox.dev]\npython = \"{opt.py}\"\ngroups = [\"dev\"]\n\
             extras = [\"{opt.flavor}\", { add = [\"x\"], when = { opt.flavor = \"a\" } }]\n\
             commands = [[\"echo\", \"{opt.flavor}\"]]\n\
             options.py = { default = \"3.12\" }\n\
             options.flavor = { choices = [\"a\", \"b\"], default = \"a\" }\n",
            true,
        );
        let p = parse(dir.path()).unwrap();
        let (host, mut seen) = (Host::current(), Default::default());
        let opts = crate::options::resolve(
            p.dev_options(),
            &BTreeMap::new(),
            dir.path(),
            &host,
            &mut seen,
        )
        .unwrap();
        let d = p.dev_task(opts, &host, &mut seen).unwrap();
        assert_eq!(d.spec.python.as_deref(), Some("3.12"));
        assert_eq!(d.spec.env_spec.groups, ["dev"]);
        assert_eq!(d.spec.env_spec.extras, ["a", "x"]);
        assert_eq!(d.spec.commands[0].argv, ["echo", "a"]);
        assert!(!d.uv_default_groups);
        assert_eq!(d.spec.env_spec.mode, EnvMode::Locked);
    }

    #[test]
    fn no_dev_table_keeps_uv_defaults() {
        let dir = fixture("[tool.zox.tasks.t]\n", true);
        let p = parse(dir.path()).unwrap();
        assert!(p.dev_options().is_empty());
        let d = p
            .dev_task(BTreeMap::new(), &Host::current(), &mut Default::default())
            .unwrap();
        assert_eq!(d.spec.python, None);
        assert!(d.spec.env_spec.extras.is_empty() && d.spec.commands.is_empty());
        assert!(d.uv_default_groups);
    }

    #[test]
    fn dev_rejects_task_only_keys() {
        for bad in [
            "matrix = { python = [\"3.12\"] }",
            "depends_on = [\"t\"]",
            "env_mode = \"resolved\"",
            "packages = [\"x\"]",
        ] {
            let e = load_err(&format!("[tool.zox.dev]\n{bad}\n"));
            assert!(e.contains("[tool.zox.dev]"), "{bad}: {e}");
        }
    }

    #[test]
    fn dev_rejects_posargs_and_reserved_names() {
        let e = load_err("[tool.zox.dev]\ncommands = [[\"echo\", \"{posargs}\"]]\n");
        assert!(e.contains("zox dev takes no posargs"), "{e}");
        for n in ["path", "ask"] {
            let e = load_err(&format!(
                "[tool.zox.dev]\noptions.{n} = {{ default = \"x\" }}\n"
            ));
            assert!(e.contains(n), "{n}: {e}");
        }
    }

    #[test]
    fn tmp_is_only_for_tasks() {
        for (toml, table) in [
            ("[tool.zox.env]\nA = \"{tmp}\"\n", "[tool.zox.env]"),
            (
                "[tool.zox.env]\nA = { value = \"{tmp}\", when = { env.CI = true } }\n",
                "[tool.zox.env]",
            ),
            (
                "[tool.zox.dev]\ncommands = [[\"echo\", \"{tmp}\"]]\n",
                "[tool.zox.dev]",
            ),
            (
                "[tool.zox.dev]\ncommands = [[\"echo\", { add = [\"x\"], when = { env.CI = true }, else = [\"{tmp}\"] }]]\n",
                "[tool.zox.dev]",
            ),
            (
                "[tool.zox.dev]\ncommands = [{ argv = [\"echo\"], env = { A = \"{tmp}\" } }]\n",
                "[tool.zox.dev]",
            ),
            (
                "[tool.zox.tasks.t]\ncwd = \"{tmp}\"\n",
                "[tool.zox.tasks.t]",
            ),
        ] {
            let e = load_err(toml);
            let want = "{tmp} is only allowed in a task's argv and env values";
            assert!(e.contains(want) && e.contains(table), "{toml}: {e}");
        }
    }

    #[test]
    fn dev_errors_name_the_dev_table() {
        let dir = fixture("[tool.zox.dev]\ncommands = [[]]\n", true);
        let p = parse(dir.path()).unwrap();
        let e = p
            .dev_task(BTreeMap::new(), &Host::current(), &mut Default::default())
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("[tool.zox.dev]"), "{e:#}");
    }

    #[test]
    fn dev_source_must_name_a_dev_option() {
        let e =
            load_err("[tool.zox.tasks.t.options]\nd = { default = [{ dev = \"nope\" }, \"x\"] }\n");
        assert!(
            e.contains("names no [dev] option") && e.contains("tasks.t"),
            "{e}"
        );
        let dir = fixture(
            "[tool.zox.dev.options]\nd = { default = \"x\" }\n\
             [tool.zox.tasks.t.options]\nd = { default = [{ dev = \"d\" }, \"x\"] }\n",
            true,
        );
        parse(dir.path()).unwrap();
    }

    #[test]
    fn dev_options_cannot_read_dev_answers() {
        let e = load_err("[tool.zox.dev.options]\nd = { default = [{ dev = \"d\" }, \"x\"] }\n");
        assert!(e.contains("can't default to a dev answer"), "{e}");
    }

    /// Every name the config language accepts has an entry in its section of the reference.
    #[test]
    fn configuration_page_names_everything() {
        let page = include_str!("../docs/reference/configuration.md");
        let section = |h: &str| -> &str {
            let start = page
                .find(&format!("\n## {h}\n"))
                .unwrap_or_else(|| panic!("configuration.md has no `## {h}`"))
                + 1;
            let rest = &page[start..];
            &rest[..rest[3..].find("\n## ").map_or(rest.len(), |i| i + 3)]
        };
        let strs =
            |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
        let conditions = [
            strs(&crate::cond::GROUPS),
            crate::cond::HOST_KEYS
                .iter()
                .map(|k| format!("host.{k}"))
                .collect(),
            strs(&[crate::cond::POSARGS, VALUE, TASK]),
            strs(&crate::cond::ITEM_KEYS),
            strs(&crate::cond::OSES),
            strs(&crate::cond::ARCHES),
        ]
        .concat();
        let placeholders: Vec<String> = crate::template::VARS
            .iter()
            .map(|v| format!("{{{v}}}"))
            .chain(
                crate::template::PREFIXES
                    .iter()
                    .zip(["KEY", "NAME"])
                    .map(|(p, n)| format!("{{{p}{n}}}")),
            )
            .collect();
        let want = [
            (
                "Tasks",
                [
                    fields::<RawTask>(),
                    variants::<Runtime>(),
                    variants::<PackageMode>(),
                    variants::<RawMode>(),
                    variants::<ResolutionStrategy>(),
                ]
                .concat(),
            ),
            ("Commands", fields::<RawCommand>()),
            (
                "Dev environment",
                [fields::<RawDev>(), variants::<DevMode>()].concat(),
            ),
            (
                "Options",
                [
                    fields::<crate::options::RawOpt>(),
                    variants::<crate::options::RawKind>(),
                    fields::<crate::options::RawSource>(),
                ]
                .concat(),
            ),
            ("Conditions", conditions),
            ("Placeholders", placeholders),
        ];
        let mut missing = vec![];
        for (h, names) in want {
            assert!(!names.is_empty(), "no names found for {h}");
            for n in names {
                if !section(h).contains(&format!("`{n}`")) {
                    missing.push(format!("{h}: `{n}`"));
                }
            }
        }
        for n in fields::<Zox>() {
            if !page.contains(&format!("`{n}`")) {
                missing.push(format!("the page: `{n}`"));
            }
        }
        assert!(
            missing.is_empty(),
            "docs/reference/configuration.md lacks:\n{}",
            missing.join("\n")
        );
    }

    fn standalone_err(zox: &str) -> String {
        format!(
            "{:#}",
            parse(standalone(zox).path()).err().expect("an error")
        )
    }

    #[test]
    fn host_task_rejects_python_keys() {
        let host = |line: &str| {
            format!("[tasks.md]\nruntime = \"host\"\ncommands = [[\"true\"]]\n{line}\n")
        };
        let python_only = [
            "python = \"3.12\"",
            "package = \"none\"",
            "env_mode = \"locked\"",
            "resolution = \"highest\"",
            "groups = []",
            "extras = []",
            "packages = []",
            "external = []",
        ];
        for line in python_only {
            let key = line.split(' ').next().unwrap();
            let e = standalone_err(&host(line));
            let want = format!("{key} is not allowed with runtime = \"host\"");
            assert!(e.contains("[tasks.md]") && e.contains(&want), "{line}: {e}");
        }
        let g = all(standalone(&host("")).path(), &[]);
        assert_eq!(g.tasks["md"].runtime, Runtime::Host);
    }

    #[test]
    fn matrix_python_is_plain_on_host() {
        let dir = standalone(
            "[tasks.h]\nruntime = \"host\"\n\
             matrix = { python = [\"3.12\"], resolution = [\"lowest-direct\"] }\n\
             commands = [[\"true\"]]\n",
        );
        let g = all(dir.path(), &[]);
        let t = g.tasks.values().next().unwrap();
        assert_eq!(t.python, None);
        assert_eq!(t.params["resolution"], "lowest-direct");
    }

    #[test]
    fn plan_json_carries_runtime() {
        let toml = "[tasks.h]\nruntime = \"host\"\ncommands = [[\"true\"]]\n\
                    [tasks.py]\ncommands = [[\"python\"]]\n";
        let json = all(standalone(toml).path(), &[]).to_json().unwrap();
        assert!(json.starts_with("{\n  \"version\": 3,"), "{json}");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let tasks = &v["tasks"];
        assert_eq!(tasks["py"]["runtime"], "python");
        assert_eq!(tasks["h"]["runtime"], "host");
        assert!(tasks["h"]["python"].is_null());
    }

    /// A project with only a `zox.toml`.
    fn lone(zox: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("zox.toml"), zox).unwrap();
        dir
    }

    #[test]
    fn find_root_takes_a_lone_zox_toml() {
        let dir = lone("[tasks.t]\n");
        let sub = dir.path().join("a/b");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(find_root(&sub).unwrap(), dir.path());
    }

    #[test]
    fn lone_zox_toml_below_a_project_is_its_own_root() {
        let dir = standalone("[tasks.t]\n");
        let child = dir.path().join("tools");
        fs::create_dir_all(&child).unwrap();
        fs::write(child.join("zox.toml"), "[tasks.u]\n").unwrap();
        assert_eq!(find_root(&child).unwrap(), child);
    }

    #[test]
    fn find_root_fails_without_config() {
        let dir = TempDir::new().unwrap();
        let e = format!("{:#}", find_root(dir.path()).unwrap_err());
        let want = "no zox.toml, and no pyproject.toml with a [tool.zox] table";
        assert!(e.contains(want), "{e}");
    }

    #[test]
    fn lone_zox_toml_parses() {
        let g = all(lone("[tasks.t]\ncommands = [[\"true\"]]\n").path(), &[]);
        assert!(g.tasks.contains_key("t"));
    }

    #[test]
    fn undefined_groups_and_extras_are_rejected() {
        let check = |pyproject: &str, task: &str| {
            let dir = fixture(pyproject, true);
            fs::write(
                dir.path().join("zox.toml"),
                format!("[tasks.t]\ncommands = [[\"python\"]]\n{task}\n"),
            )
            .unwrap();
            let p = parse(dir.path()).unwrap();
            let g = plan(&p, &request(vec!["t".into()], &[]), &Host::current()).unwrap();
            require_inputs(&g, dir.path()).map_err(|e| format!("{e:#}"))
        };
        let project = "[project]\nname = \"p\"\n";
        let both = format!(
            "{project}[project.optional-dependencies]\nfast = []\nFull_X = []\n\
             [dependency-groups]\ntest = []\nDocs_Build = []\n"
        );
        let legacy = format!("{project}[tool.uv]\ndev-dependencies = []\n");
        let dynamic = format!("{project}dynamic = [\"optional-dependencies\"]\n");
        let bare = "[dependency-groups]\nlint = []\n";
        let workspace = format!("{bare}[tool.uv.workspace]\nmembers = [\"m\"]\n");
        let member = format!("{project}{workspace}");
        let group = |n: &str| format!("groups = [{n:?}]");
        let extra = |n: &str| format!("package = \"editable\"\nextras = [{n:?}]");

        for (pyproject, task) in [
            (both.as_str(), group("test")),
            (&both, group("docs.build")),
            (&both, extra("full-x")),
            (&legacy, group("dev")),
            (bare, group("lint")),
            // Only uv can tell: a build backend or a workspace member may define these.
            (&dynamic, extra("fats")),
            (bare, extra("fats")),
            (&workspace, group("tset")),
            (&workspace, extra("fats")),
        ] {
            check(pyproject, &task).unwrap_or_else(|e| panic!("{pyproject}\n{task}: {e}"));
        }
        let no = "which pyproject.toml doesn't define; it has";
        for (pyproject, task, want) in [
            (
                both.as_str(),
                group("tset"),
                format!("task t installs group \"tset\", {no} test, Docs_Build"),
            ),
            (
                &both,
                extra("fats"),
                format!("task t installs extra \"fats\", {no} fast, Full_X"),
            ),
            (
                &legacy,
                group("test"),
                format!("task t installs group \"test\", {no} dev"),
            ),
            (
                project,
                group("dev"),
                format!("task t installs group \"dev\", {no} none"),
            ),
            (
                bare,
                group("dev"),
                format!("task t installs group \"dev\", {no} lint"),
            ),
            (
                &member,
                group("dev"),
                format!("task t installs group \"dev\", {no} lint"),
            ),
            (
                &dynamic,
                group("dev"),
                format!("task t installs group \"dev\", {no} none"),
            ),
        ] {
            assert_eq!(check(pyproject, &task), Err(want), "{pyproject}\n{task}");
        }
    }

    #[test]
    fn require_inputs_without_pyproject() {
        let dir = lone(
            "[tasks.tool]\nenv_mode = \"resolved\"\npackage = \"none\"\n\
             packages = [\"ruff==0.15.0\"]\ncommands = [[\"ruff\"]]\n\
             [tasks.empty]\ncommands = [[\"python\"]]\n\
             [tasks.host]\nruntime = \"host\"\ncommands = [[\"true\"]]\n\
             [tasks.ed]\npackage = \"editable\"\ncommands = [[\"python\"]]\n\
             [tasks.grp]\nenv_mode = \"resolved\"\ngroups = [\"dev\"]\ncommands = [[\"python\"]]\n",
        );
        let p = parse(dir.path()).unwrap();
        let host = Host::current();
        let pick = |t: &str| plan(&p, &request(vec![t.into()], &[]), &host).unwrap();
        for t in ["tool", "empty", "host"] {
            require_inputs(&pick(t), dir.path()).unwrap_or_else(|e| panic!("{t}: {e:#}"));
        }
        for t in ["ed", "grp"] {
            let e = format!("{:#}", require_inputs(&pick(t), dir.path()).unwrap_err());
            assert!(
                e.contains(&format!("task {t} ")) && e.contains("pyproject.toml"),
                "{e}"
            );
        }
    }
}
