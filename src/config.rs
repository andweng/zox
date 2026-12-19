//! Config: `zox.toml`, or `[tool.zox]` in `pyproject.toml`, parsed into a
//! validated `Project` whose cells `select::plan` resolves into the TaskGraph.

use crate::cond::{Facts, Gate, Host, Item, Scope, kept, list, one};
use crate::ir::{
    BuildNode, CommandSpec, ConfigSource, CpuBudget, DependencyRef, EnvMode, EnvSpec,
    InputProvenance, OptionValue, PackageMode, ResolutionStrategy, Runtime, SourceKind, TaskGraph,
    TaskSpec, short_hash,
};
use crate::options::{OptDecl, decls};
use crate::template::{Mode, Template, Vars, escape};
use anyhow::{Context, bail};
use indexmap::IndexMap;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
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
const WHEEL: &str = "zox-wheel";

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
    node: Option<String>,
    #[serde(default)]
    npm: Vec<toml::Value>,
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

/// Keys only a Python task takes, and keys only a Node task takes. A key counts once written,
/// even with its default value.
const PYTHON_KEYS: [&str; 7] = [
    "python",
    "package",
    "env_mode",
    "resolution",
    "groups",
    "extras",
    "packages",
];
const NODE_KEYS: [&str; 2] = ["node", "npm"];

/// Checks which keys a task of `runtime` writes, in its table as written.
fn runtime_keys(table: &toml::Table, runtime: Runtime) -> anyhow::Result<()> {
    let r = runtime.as_str();
    let foreign: &[&str] = match runtime {
        Runtime::Python => &[],
        Runtime::Node => &PYTHON_KEYS,
        Runtime::Host => &[PYTHON_KEYS.as_slice(), &NODE_KEYS].concat(),
    };
    if let Some(key) = foreign.iter().find(|k| table.contains_key(**k)) {
        bail!("{key} is not allowed with runtime = \"{r}\"");
    }
    match runtime {
        Runtime::Python => {
            if let Some(key) = NODE_KEYS.iter().find(|k| table.contains_key(**k)) {
                bail!("{key} needs runtime = \"node\"");
            }
        }
        Runtime::Node => {
            if !table.contains_key("node") {
                bail!("runtime = \"node\" needs node, an exact Node version such as \"24.24.0\"");
            }
            if table
                .get("npm")
                .and_then(toml::Value::as_array)
                .is_none_or(|a| a.is_empty())
            {
                bail!("runtime = \"node\" needs npm, the packages to install");
            }
        }
        Runtime::Host => {}
    }
    Ok(())
}

/// `MAJOR.MINOR.PATCH`, digits only.
fn is_triple(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn exact_node(v: &str) -> anyhow::Result<()> {
    if !is_triple(v) {
        bail!("node = {v:?} is not an exact Node version such as \"24.24.0\"");
    }
    Ok(())
}

/// A package name as npm allows it today: lowercase, an optional `@scope/`.
fn npm_name(n: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['.', '_'])
            && p.bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'~' | b'-'))
    };
    match n.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(s, p)| part(s) && part(p)),
        None => part(n),
    }
}

/// An exact version: `1.2.3`, or a prerelease such as `1.2.3-rc.1`.
fn npm_version(v: &str) -> bool {
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    is_triple(core)
        && pre.is_none_or(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
}

/// Each item is `NAME@VERSION` with an exact version, and no name is listed twice.
fn npm_pins(items: &[String]) -> anyhow::Result<()> {
    let mut seen = HashSet::new();
    for item in items {
        let Some((name, _)) = item
            .rsplit_once('@')
            .filter(|(n, v)| npm_name(n) && npm_version(v))
        else {
            bail!(
                "npm: {item:?} is not NAME@VERSION with an exact version, such as \"markdownlint-cli2@0.25.0\""
            );
        };
        if !seen.insert(name) {
            bail!("npm: {name} is listed twice");
        }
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
/// `[tool.zox]` table.
pub fn find_root(start: &Path) -> anyhow::Result<PathBuf> {
    for dir in start.ancestors() {
        let file = dir.join("pyproject.toml");
        if dir.join("zox.toml").is_file()
            || (file.is_file() && zox_table(&read_toml(&file)?.1).is_some())
        {
            return Ok(dir.to_path_buf());
        }
    }
    bail!(
        "no zox.toml, and no pyproject.toml with a [tool.zox] table, in {} or any parent \
         directory",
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

/// A family as written, with its options and conditions parsed.
struct Family {
    raw: RawTask,
    options: IndexMap<String, OptDecl>,
    /// `None`: `default = false`.
    default: Option<Gate>,
    groups: Vec<Item>,
    extras: Vec<Item>,
    packages: Vec<Item>,
    npm: Vec<Item>,
    env: BTreeMap<String, Item>,
    depends_on: Vec<Item>,
    commands: Vec<Command>,
    python: Option<Template>,
    node: Option<Template>,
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
    let (python, node, cwd) = (
        text("python", &raw.python)?,
        text("node", &raw.node)?,
        text("cwd", &raw.cwd)?,
    );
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
    let npm = items("npm", &raw.npm)?;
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
        npm,
        env,
        depends_on,
        commands,
        python,
        node,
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
    let header = format!("{label}[{prefix}dev]");
    let dev = dev(zox.dev, header.clone()).with_context(|| format!("in {header}"))?;
    let mut p = Project {
        root: root.to_path_buf(),
        file,
        env: env_items(&zox.env, &bare).with_context(|| format!("in {label}[{prefix}env]"))?,
        families: IndexMap::new(),
        cells: IndexMap::new(),
        dev,
    };
    for (name, value) in zox.tasks {
        let header = format!("{label}[{prefix}tasks.{name}]");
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
    // Every family and cell is indexed first, so a dependency may name a later family.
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
    Ok(Dev {
        family,
        uv_default_groups: only.groups.is_none(),
    })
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

/// Checks a selected plan against the checkout, for the files uv reads: a Python task that
/// installs the project or dependency groups needs `pyproject.toml`, and a `locked` or `frozen`
/// one that installs anything needs `uv.lock`. Checked after selection, so a project without
/// them can still list its tasks and run the ones that do not need them.
pub fn require_inputs(g: &TaskGraph, root: &Path) -> anyhow::Result<()> {
    let (pyproject, lock) = (root.join("pyproject.toml"), root.join("uv.lock"));
    for t in g.tasks.values().filter(|t| t.runtime == Runtime::Python) {
        let reads = match (t.package, t.env_spec.groups.is_empty()) {
            (PackageMode::None, true) => None,
            (PackageMode::None, false) => Some("dependency groups"),
            _ => Some("the project"),
        };
        if let Some(what) = reads
            && !pyproject.is_file()
        {
            bail!(
                "task {} installs {what}, which needs {}",
                t.id,
                pyproject.display()
            );
        }
        if !matches!(t.env_spec.mode, EnvMode::Resolved { .. })
            && !t.is_empty_env()
            && !lock.is_file()
        {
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

fn check_name(what: &str, name: &str) -> anyhow::Result<()> {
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
    // A Node or host task's matrix key `resolution` is a plain value.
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
        if let Some(t) = fam.node.as_ref().filter(|t| !t.reads_option()) {
            exact_node(&t.render(&vars))?;
        }
        // Every value alone, then the items every run keeps together, for a name listed twice.
        let fixed = |t: &&Template| !t.reads_option();
        let mut always = Vec::new();
        for item in &fam.npm {
            for t in item.values.iter().chain(&item.otherwise).filter(fixed) {
                npm_pins(&[t.render(&vars)])?;
            }
            if item.gate.is_empty() {
                always.extend(item.values.iter().filter(fixed).map(|t| t.render(&vars)));
            }
        }
        npm_pins(&always)?;
        Ok(())
    }

    /// The task or family `name` refers to, in `from`'s `depends_on`. A family name wins over an
    /// equal task ID (a single-cell family): fan-in stays correct if the family later grows
    /// matrix cells.
    fn dependency(&self, from: &str, name: String) -> anyhow::Result<DependencyRef> {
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
        // `t` resolved to `v`: what it was, and the options it read, for an error's context.
        let resolved = |key: &str, t: &Template, v: &str| {
            let from: Vec<String> = options
                .iter()
                .filter(|(k, _)| t.options().any(|o| o == k.as_str()))
                .map(|(k, o)| format!("option {k} from {}", o.source))
                .collect();
            let s = t.src();
            match from.is_empty() {
                true => format!("{key} = {s:?} resolved to {v:?}"),
                false => format!("{key} = {s:?} resolved to {v:?} ({})", from.join(", ")),
            }
        };
        let default = fam.default.as_ref().is_some_and(|g| g.keeps(&mut f));
        let cpus = match &fam.cpus {
            Cpus::Budget(b) => *b,
            Cpus::Text(t) => {
                let v = fin(t);
                cpu_budget(&v).with_context(|| resolved("cpus", t, &v))?
            }
        };
        let python = match (raw.runtime, &fam.python) {
            (Runtime::Python, Some(p)) => Some(fin(p)),
            (Runtime::Python, None) => params.get("python").cloned(),
            _ => None,
        };
        let node = match &fam.node {
            Some(t) => {
                let v = fin(t);
                exact_node(&v).with_context(|| resolved("node", t, &v))?;
                Some(v)
            }
            None => None,
        };
        let mut npm = Vec::new();
        for t in kept(&fam.npm, &mut f) {
            let v = fin(t);
            npm_pins(std::slice::from_ref(&v)).with_context(|| resolved("npm", t, &v))?;
            npm.push(v);
        }
        npm_pins(&npm)?;
        if raw.runtime == Runtime::Node && npm.is_empty() {
            bail!("npm installs nothing: a condition dropped every item");
        }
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
            node,
            npm,
            package: raw.package,
            env_spec: EnvSpec {
                mode,
                groups: pick(&fam.groups, &mut f),
                extras: pick(&fam.extras, &mut f),
                packages: pick(&fam.packages, &mut f),
            },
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
             [tool.zox.tasks.t]\ngroups = [\"test\"]\n",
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

    /// A Node task `md` in `zox.toml`, with `extra` lines after its keys.
    fn node_toml(extra: &str) -> String {
        format!(
            "[tasks.md]\nruntime = \"node\"\nnode = \"24.24.0\"\nnpm = [\"markdownlint-cli2@0.25.0\"]\n\
             commands = [[\"markdownlint-cli2\", \"x.md\"]]\n{extra}\n"
        )
    }

    fn standalone_err(zox: &str) -> String {
        format!(
            "{:#}",
            parse(standalone(zox).path()).err().expect("an error")
        )
    }

    #[test]
    fn node_task_parses() {
        let g = all(standalone(&node_toml("")).path(), &[]);
        let t = &g.tasks["md"];
        assert_eq!(t.runtime, Runtime::Node);
        assert_eq!(t.node.as_deref(), Some("24.24.0"));
        assert_eq!(t.npm, ["markdownlint-cli2@0.25.0"]);
        assert_eq!(t.python, None);
    }

    #[test]
    fn runtime_rejects_foreign_keys() {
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
        ];
        for line in python_only {
            let key = line.split(' ').next().unwrap();
            for (r, e) in [
                ("node", standalone_err(&node_toml(line))),
                ("host", standalone_err(&host(line))),
            ] {
                let want = format!("{key} is not allowed with runtime = \"{r}\"");
                assert!(e.contains("[tasks.md]") && e.contains(&want), "{line}: {e}");
            }
        }
        for line in ["node = \"24.24.0\"", "npm = []"] {
            let key = line.split(' ').next().unwrap();
            let e = standalone_err(&format!("[tasks.md]\ncommands = [[\"true\"]]\n{line}\n"));
            assert!(
                e.contains(&format!("{key} needs runtime = \"node\"")),
                "{line}: {e}"
            );
            let e = standalone_err(&host(line));
            let want = format!("{key} is not allowed with runtime = \"host\"");
            assert!(e.contains("[tasks.md]") && e.contains(&want), "{line}: {e}");
        }
    }

    #[test]
    fn node_task_needs_node_and_npm() {
        let e = standalone_err(
            "[tasks.md]\nruntime = \"node\"\nnpm = [\"x@1.0.0\"]\ncommands = [[\"x\"]]\n",
        );
        assert!(e.contains("needs node"), "{e}");
        for npm in ["", "npm = []\n"] {
            let e = standalone_err(&format!(
                "[tasks.md]\nruntime = \"node\"\nnode = \"24.24.0\"\ncommands = [[\"x\"]]\n{npm}"
            ));
            assert!(e.contains("needs npm"), "{npm:?}: {e}");
        }
    }

    #[test]
    fn node_needs_exact_version() {
        for v in ["24", "24.1", "^24.0.0", "lts", "24.0.0-rc.1", "v24.0.0"] {
            let e = standalone_err(&node_toml("").replace("\"24.24.0\"", &format!("{v:?}")));
            assert!(e.contains("is not an exact Node version"), "{v}: {e}");
        }
        parse(standalone(&node_toml("")).path()).unwrap();
    }

    #[test]
    fn npm_needs_exact_pins() {
        let with = |pins: &str| node_toml("").replace("[\"markdownlint-cli2@0.25.0\"]", pins);
        for pin in [
            "is-number",
            "is-number@^7.0.0",
            "is-number@latest",
            "is-number@7",
            "npm:is-number@7.0.0",
            "git+https://x/y.git",
            "./local",
            "Is-Number@7.0.0",
        ] {
            let e = standalone_err(&with(&format!("[{pin:?}]")));
            assert!(e.contains("is not NAME@VERSION"), "{pin}: {e}");
        }
        let e = standalone_err(&with("[\"is-number@7.0.0\", \"is-number@6.0.0\"]"));
        assert!(e.contains("is-number is listed twice"), "{e}");
        let g = all(
            standalone(&with("[\"@scope/x@1.2.3\", \"x@1.2.3-rc.1\"]")).path(),
            &[],
        );
        assert_eq!(g.tasks["md"].npm, ["@scope/x@1.2.3", "x@1.2.3-rc.1"]);
    }

    #[test]
    fn npm_from_option_is_checked_at_plan_time() {
        let toml = node_toml("options.v = { type = \"str\", default = \"^7.0.0\" }")
            .replace("[\"markdownlint-cli2@0.25.0\"]", "[\"is-number@{opt.v}\"]");
        let dir = standalone(&toml);
        let p = parse(dir.path()).unwrap();
        let e = plan(&p, &request(vec!["md".into()], &[]), &Host::current()).unwrap_err();
        let e = format!("{e:#}");
        assert!(
            e.contains("is not NAME@VERSION") && e.contains("option v"),
            "{e}"
        );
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
    fn node_from_matrix_placeholder() {
        let toml = node_toml("matrix = { node = [\"22.21.0\", \"24.24.0\"] }")
            .replace("node = \"24.24.0\"", "node = \"{matrix.node}\"");
        let g = all(standalone(&toml).path(), &[]);
        let nodes: Vec<_> = g.tasks.values().map(|t| t.node.clone().unwrap()).collect();
        assert_eq!(nodes, ["22.21.0", "24.24.0"]);
    }

    #[test]
    fn plan_json_carries_runtime() {
        let toml = format!("{}[tasks.py]\ncommands = [[\"python\"]]\n", node_toml(""));
        let json = all(standalone(&toml).path(), &[]).to_json().unwrap();
        assert!(json.starts_with("{\n  \"version\": 2,"), "{json}");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let tasks = &v["tasks"];
        assert_eq!(tasks["py"]["runtime"], "python");
        assert!(tasks["py"].get("node").is_none() && tasks["py"].get("npm").is_none());
        assert_eq!(tasks["md"]["runtime"], "node");
        assert_eq!(tasks["md"]["node"], "24.24.0");
        assert_eq!(tasks["md"]["npm"][0], "markdownlint-cli2@0.25.0");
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
    fn require_inputs_without_pyproject() {
        let dir = lone(&format!(
            "[tasks.tool]\nenv_mode = \"resolved\"\npackage = \"none\"\n\
             packages = [\"ruff==0.15.0\"]\ncommands = [[\"ruff\"]]\n\
             [tasks.empty]\ncommands = [[\"python\"]]\n\
             [tasks.host]\nruntime = \"host\"\ncommands = [[\"true\"]]\n\
             [tasks.ed]\npackage = \"editable\"\ncommands = [[\"python\"]]\n\
             [tasks.grp]\nenv_mode = \"resolved\"\ngroups = [\"dev\"]\ncommands = [[\"python\"]]\n\
             {}",
            node_toml("")
        ));
        let p = parse(dir.path()).unwrap();
        let host = Host::current();
        let pick = |t: &str| plan(&p, &request(vec![t.into()], &[]), &host).unwrap();
        for t in ["tool", "empty", "host", "md"] {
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
