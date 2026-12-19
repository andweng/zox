//! The resolved task graph that every config tier compiles into.

use anyhow::{Context, bail};
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::path::PathBuf;

/// The version of `plan.json` and `zox graph --format json`, raised when their documented fields
/// change.
pub const PLAN_VERSION: u32 = 2;

/// The resolved, flat execution graph produced from the TOML config.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskGraph {
    /// Captured inputs used during config evaluation.
    pub provenance: InputProvenance,
    /// Explicit wheel build nodes synthesized for tasks with `package = "wheel"`.
    pub builds: IndexMap<String, BuildNode>,
    /// Executable task nodes keyed by stable canonical `id`.
    pub tasks: IndexMap<String, TaskSpec>,
}

/// Every input config evaluation read. Environment variable values are never stored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputProvenance {
    pub os: String,
    pub arch: String,
    pub cpus: usize,
    pub posargs: Vec<String>,
    /// Each `env()` read: key -> SHA-256 of the value, or `None` if unset.
    pub env: BTreeMap<String, Option<String>>,
    /// Each `file` source read: project-relative path -> SHA-256 of its content, empty when a
    /// flag only tested that it exists, or `None` if missing.
    pub files: BTreeMap<PathBuf, Option<String>>,
}

/// One wheel build per distinct (`python` request, `depends_on`, `sdist`) among `wheel`- and
/// `sdist`-mode tasks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildNode {
    /// `zox-wheel[python=<request>]`, `zox-wheel` when the request is `None`, with an
    /// `after=<hash>` parameter when the consumers have prerequisites and `via=sdist` for
    /// `sdist`-mode consumers.
    pub id: String,
    pub python: Option<String>,
    /// The consumers' prerequisites: the build reads the checkout only after they finish.
    pub depends_on: Vec<DependencyRef>,
    /// Builds the sdist, then the wheel from it, instead of the wheel from the checkout.
    pub sdist: bool,
}

/// A `depends_on` entry after placeholder resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DependencyRef {
    /// An exact task ID, e.g. `lint` or `test[python=3.12]`.
    Task(String),
    /// A family name: fan-in on every cell.
    Family(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSpec {
    /// Stable canonical ID: `family` or `family[k1=v1,k2=v2]` (params sorted by key).
    pub id: String,
    /// Logical task family name (e.g., `"test"`, `"lint"`).
    pub family: String,
    /// If false, skipped when running `zox` with no arguments.
    pub default: bool,
    /// If true, task runs solo and owns stdin.
    pub interactive: bool,
    /// Matrix coordinates for structural CLI filtering (`-m python=3.12`).
    pub params: BTreeMap<String, String>,
    /// Resolved option values, each with where it came from.
    pub options: BTreeMap<String, OptionValue>,
    /// CPU budget requested from the scheduler; injected into argv as `{cpus}`.
    pub cpus: CpuBudget,
    /// How the task's environment is prepared.
    #[serde(default)]
    pub runtime: Runtime,
    /// Passed verbatim to `uv`. `None` = `uv`'s default discovery.
    pub python: Option<String>,
    /// A Node task's exact Node version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// A Node task's packages, each `NAME@VERSION`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub npm: Vec<String>,
    pub package: PackageMode,
    pub env_spec: EnvSpec,
    /// Environment variables set for every command.
    pub env: BTreeMap<String, String>,
    pub depends_on: Vec<DependencyRef>,
    /// Synthesized wheel build node ID (set when the package mode builds one).
    pub build_dep: Option<String>,
    /// Sequential commands executed inside this task's environment.
    pub commands: Vec<CommandSpec>,
    /// Working directory for every command: relative to the project root, or absolute.
    pub cwd: Option<PathBuf>,
    /// File and span provenance for diagnostics.
    pub source: ConfigSource,
}

/// A task option's resolved value; a flag's is `true` or `false`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptionValue {
    pub value: String,
    /// `cli`, `env:NAME`, `file:PATH`, or `default`.
    pub source: String,
}

/// TOML spelling: an integer of at least 1, the string `"auto"`, or a string such as
/// `"{opt.workers}"` that resolves to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuBudget {
    /// Clamped to the pool size by the scheduler.
    Fixed(NonZeroUsize),
    /// Reserves the whole pool.
    Auto,
}

impl Serialize for CpuBudget {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            CpuBudget::Fixed(n) => s.serialize_u64(n.get() as u64),
            CpuBudget::Auto => s.serialize_str("auto"),
        }
    }
}

impl<'de> Deserialize<'de> for CpuBudget {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Int(i64),
            Str(String),
        }
        let bad = || serde::de::Error::custom("cpus must be an integer of at least 1, or \"auto\"");
        match Raw::deserialize(d)? {
            Raw::Str(s) if s == "auto" => Ok(CpuBudget::Auto),
            Raw::Int(n) => usize::try_from(n)
                .ok()
                .and_then(NonZeroUsize::new)
                .map(CpuBudget::Fixed)
                .ok_or_else(bad),
            Raw::Str(_) => Err(bad()),
        }
    }
}

/// How a task's environment is prepared: a venv by uv, Node and npm tools by pnpm, or nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    #[default]
    Python,
    Node,
    Host,
}

impl Runtime {
    /// The name written in the config and in plan and report JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Runtime::Python => "python",
            Runtime::Node => "node",
            Runtime::Host => "host",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageMode {
    #[default]
    None,
    Editable,
    Wheel,
    /// `wheel`, with the wheel built from the project's sdist.
    Sdist,
}

impl PackageMode {
    /// Installs a wheel from a build node: `wheel` and `sdist`.
    pub fn builds(self) -> bool {
        matches!(self, PackageMode::Wheel | PackageMode::Sdist)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnvSpec {
    pub mode: EnvMode,
    /// PEP 735 `[dependency-groups]`. Default groups are NOT installed unless explicitly listed.
    pub groups: Vec<String>,
    /// Project `[project.optional-dependencies]`.
    pub extras: Vec<String>,
    /// Ad-hoc PEP 508 requirements (`Resolved` mode only).
    pub packages: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EnvMode {
    Locked,
    Frozen,
    Resolved { resolution: ResolutionStrategy },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolutionStrategy {
    #[default]
    Highest,
    LowestDirect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandSpec {
    /// Executed without a shell: no globbing, no `$VAR` expansion.
    pub argv: Vec<String>,
    pub success_codes: Vec<i32>,
    pub env: BTreeMap<String, String>,
    /// Overrides the task `cwd` for this command: relative to the project root, or absolute.
    pub cwd: Option<PathBuf>,
    /// If true, a failing exit code is logged as a warning and the task continues.
    pub allow_failure: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigSource {
    pub kind: SourceKind,
    pub file: PathBuf,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Toml,
}

/// The on-disk name for a task or build ID: glob- and path-safe, unique via a hash suffix,
/// and short enough for the filesystem's name limit with a suffix such as `.lock` added.
pub fn slug(id: &str) -> String {
    let mut out = String::with_capacity(id.len() + 9);
    for c in id.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            c
        } else {
            '-'
        };
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    out.truncate(100); // ASCII only, so any byte index is a char boundary
    let trimmed = out.trim_end_matches('-').len();
    out.truncate(trimmed);
    format!("{out}-{}", short_hash(id))
}

/// The first 8 hex digits of the SHA-256 of `s`.
pub fn short_hash(s: &str) -> String {
    sha256_hex(s.as_bytes())[..8].to_string()
}

/// The SHA-256 of `bytes` as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl TaskSpec {
    /// A `none`-package env with nothing to install: created with `uv venv --clear` and
    /// never reads `uv.lock`.
    pub fn is_empty_env(&self) -> bool {
        self.package == PackageMode::None
            && self.env_spec.groups.is_empty()
            && self.env_spec.packages.is_empty()
    }
}

impl TaskGraph {
    /// The plan as `zox graph` prints it and `zox run` saves it: pretty JSON and a newline,
    /// with `version` first.
    pub fn to_json(&self) -> serde_json::Result<String> {
        #[derive(Serialize)]
        struct Versioned<'a> {
            version: u32,
            #[serde(flatten)]
            graph: &'a TaskGraph,
        }
        let v = Versioned {
            version: PLAN_VERSION,
            graph: self,
        };
        Ok(format!("{}\n", serde_json::to_string_pretty(&v)?))
    }

    /// Whether running the plan needs uv: for a Python task or a build.
    pub fn needs_uv(&self) -> bool {
        !self.builds.is_empty() || self.tasks.values().any(|t| t.runtime == Runtime::Python)
    }

    /// Whether running the plan needs pnpm: for a Node task.
    pub fn needs_pnpm(&self) -> bool {
        self.tasks.values().any(|t| t.runtime == Runtime::Node)
    }

    /// IDs a node waits for: its `depends_on` (families fan in on every cell), then its build node.
    pub fn deps(&self, id: &str) -> Vec<String> {
        let (depends_on, build_dep) = match (self.tasks.get(id), self.builds.get(id)) {
            (Some(t), _) => (&t.depends_on, t.build_dep.clone()),
            (None, Some(b)) => (&b.depends_on, None),
            (None, None) => return vec![],
        };
        let mut out: Vec<String> = Vec::new();
        for dep in depends_on {
            match dep {
                DependencyRef::Task(t) => out.push(t.clone()),
                DependencyRef::Family(f) => out.extend(
                    self.tasks
                        .values()
                        .filter(|t| &t.family == f)
                        .map(|t| t.id.clone()),
                ),
            }
        }
        out.extend(build_dep);
        let mut seen = BTreeSet::new();
        out.retain(|d| seen.insert(d.clone()));
        out
    }
}

/// Build IDs then task IDs, dependencies first; among ready nodes, the earliest declared wins.
pub fn topo_order(g: &TaskGraph) -> anyhow::Result<Vec<String>> {
    let ids: Vec<&String> = g.builds.keys().chain(g.tasks.keys()).collect();
    let index: BTreeMap<&str, usize> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut pending = vec![0usize; ids.len()];
    let mut dependents = vec![Vec::new(); ids.len()];
    for (i, id) in ids.iter().enumerate() {
        for dep in g.deps(id) {
            let d = *index
                .get(dep.as_str())
                .with_context(|| format!("{id} depends on unknown task {dep}"))?;
            pending[i] += 1;
            dependents[d].push(i);
        }
    }
    let mut ready: BTreeSet<usize> = (0..ids.len()).filter(|&i| pending[i] == 0).collect();
    let mut order = Vec::with_capacity(ids.len());
    while let Some(i) = ready.pop_first() {
        order.push(ids[i].clone());
        for &j in &dependents[i] {
            pending[j] -= 1;
            if pending[j] == 0 {
                ready.insert(j);
            }
        }
    }
    if order.len() < ids.len() {
        let mut stuck: Vec<&str> = (0..ids.len())
            .filter(|&i| pending[i] > 0)
            .map(|i| ids[i].as_str())
            .collect();
        stuck.sort_unstable();
        bail!("dependency cycle among: {}", stuck.join(", "));
    }
    Ok(order)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    pub(crate) fn task(id: &str, family: &str, depends_on: Vec<DependencyRef>) -> TaskSpec {
        TaskSpec {
            id: id.into(),
            family: family.into(),
            default: true,
            interactive: false,
            params: BTreeMap::new(),
            options: BTreeMap::new(),
            cpus: CpuBudget::Fixed(NonZeroUsize::new(1).unwrap()),
            runtime: Runtime::Python,
            python: None,
            node: None,
            npm: vec![],
            package: PackageMode::None,
            env_spec: EnvSpec {
                mode: EnvMode::Locked,
                groups: vec![],
                extras: vec![],
                packages: vec![],
            },
            env: BTreeMap::new(),
            depends_on,
            build_dep: None,
            commands: vec![],
            cwd: None,
            source: ConfigSource {
                kind: SourceKind::Toml,
                file: PathBuf::from("pyproject.toml"),
                line: 1,
            },
        }
    }

    fn graph(tasks: Vec<TaskSpec>) -> TaskGraph {
        TaskGraph {
            tasks: tasks.into_iter().map(|t| (t.id.clone(), t)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn needs_uv_follows_python_prerequisites() {
        let of = |id: &str, r: Runtime, deps: Vec<DependencyRef>| TaskSpec {
            runtime: r,
            ..task(id, id, deps)
        };
        let host = graph(vec![of("h", Runtime::Host, vec![])]);
        assert!(!host.needs_uv() && !host.needs_pnpm());
        let mixed = graph(vec![
            of("py", Runtime::Python, vec![]),
            of("h", Runtime::Host, vec![DependencyRef::Task("py".into())]),
        ]);
        assert!(mixed.needs_uv());
        let node = graph(vec![of("n", Runtime::Node, vec![])]);
        assert!(node.needs_pnpm() && !node.needs_uv());
        let mut built = host.clone();
        built.builds.insert(
            "zox-wheel".into(),
            BuildNode {
                id: "zox-wheel".into(),
                python: None,
                depends_on: vec![],
                sdist: false,
            },
        );
        assert!(built.needs_uv());
    }

    #[test]
    fn slug_examples() {
        let s = slug("test[python=3.12]");
        assert!(s.starts_with("test-python-3.12-"), "{s}");
        assert!(s.ends_with("-5cef6aa2"), "{s}");
        assert_eq!(s, "test-python-3.12-5cef6aa2");
        assert_eq!(slug("lint"), "lint-da966368");
        assert_ne!(slug("a/b"), slug("a-b"));
        assert!(slug("x[k=pypy3.11]").starts_with("x-k-pypy3.11-"));
        let long = "t".repeat(300);
        assert_eq!(
            slug(&long),
            format!("{}-{}", "t".repeat(100), short_hash(&long))
        );
        let cut = format!("{}[x]", "a".repeat(99));
        assert_eq!(
            slug(&cut),
            format!("{}-{}", "a".repeat(99), short_hash(&cut))
        );
    }

    #[test]
    fn topo_orders_dependencies_first() {
        let lint = vec![DependencyRef::Family("lint".into())];
        let g = graph(vec![
            task("test[python=3.11]", "test", lint.clone()),
            task("test[python=3.12]", "test", lint),
            task("lint", "lint", vec![]),
        ]);
        assert_eq!(
            topo_order(&g).unwrap(),
            ["lint", "test[python=3.11]", "test[python=3.12]"]
        );
    }

    #[test]
    fn topo_puts_build_nodes_before_dependent_tasks() {
        let mut t = task("verify", "verify", vec![]);
        t.build_dep = Some("zox-wheel".into());
        let mut g = graph(vec![task("lint", "lint", vec![]), t]);
        g.builds.insert(
            "zox-wheel".into(),
            BuildNode {
                id: "zox-wheel".into(),
                python: None,
                depends_on: vec![],
                sdist: false,
            },
        );
        assert_eq!(g.deps("verify"), ["zox-wheel"]);
        assert_eq!(topo_order(&g).unwrap(), ["zox-wheel", "lint", "verify"]);
    }

    #[test]
    fn topo_reports_cycle() {
        let g = graph(vec![
            task("a", "a", vec![DependencyRef::Task("b".into())]),
            task("b", "b", vec![DependencyRef::Task("a".into())]),
        ]);
        let err = topo_order(&g).unwrap_err().to_string();
        assert!(
            err.contains("cycle") && err.contains("a") && err.contains("b"),
            "{err}"
        );
    }

    #[test]
    fn cpus_serde() {
        #[derive(serde::Deserialize)]
        struct W {
            cpus: CpuBudget,
        }
        let parse = |s: &str| toml::from_str::<W>(s).map(|w| w.cpus);
        assert_eq!(
            parse("cpus = 2").unwrap(),
            CpuBudget::Fixed(NonZeroUsize::new(2).unwrap())
        );
        assert_eq!(parse("cpus = \"auto\"").unwrap(), CpuBudget::Auto);
        assert!(parse("cpus = 0").is_err());
        assert!(parse("cpus = \"many\"").is_err());
        let json = |c: CpuBudget| serde_json::to_string(&c).unwrap();
        assert_eq!(json(CpuBudget::Auto), "\"auto\"");
        assert_eq!(json(CpuBudget::Fixed(NonZeroUsize::new(3).unwrap())), "3");
    }
}
