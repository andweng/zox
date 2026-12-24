//! `zox init` and `zox add`: tasks for the tools a project already has, written into its
//! config without touching the rest of the file.

use anyhow::{Context, bail};
use indexmap::IndexMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// One entry of a dependency group: a package, by its normalized name, or a group it includes.
pub enum Entry {
    Package(String),
    Include(String),
}

/// What init and add read from a project's pyproject.toml.
pub struct Facts {
    /// Every dependency group, in file order; uv's legacy `dev-dependencies` count as `dev`.
    pub groups: IndexMap<String, Vec<Entry>>,
    /// The groups `uv run` installs, those that exist.
    pub default_groups: Vec<String>,
    pub build_system: bool,
    pub src_layout: bool,
    /// `[tool.mypy]` sets `files`, so a bare `mypy` knows what to check.
    pub mypy_files: bool,
    pub requires_python: Option<String>,
}

impl Facts {
    pub fn from_doc(doc: &toml::Table, root: &Path) -> Facts {
        let tool = |name| doc.get("tool").and_then(|t| t.get(name));
        let entries = |v: &toml::Value| -> Vec<Entry> {
            let entry = |e: &toml::Value| match e {
                toml::Value::String(r) => requirement_name(r).map(Entry::Package),
                toml::Value::Table(t) => {
                    Some(Entry::Include(t.get("include-group")?.as_str()?.into()))
                }
                _ => None,
            };
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(entry)
                .collect()
        };
        let mut groups: IndexMap<String, Vec<Entry>> = doc
            .get("dependency-groups")
            .and_then(|g| g.as_table())
            .into_iter()
            .flatten()
            .map(|(name, v)| (name.clone(), entries(v)))
            .collect();
        if let Some(legacy) = tool("uv").and_then(|uv| uv.get("dev-dependencies")) {
            groups
                .entry("dev".into())
                .or_default()
                .extend(entries(legacy));
        }
        let default_groups = match tool("uv").and_then(|uv| uv.get("default-groups")) {
            Some(v) if v.as_str() == Some("all") => groups.keys().cloned().collect(),
            Some(v) => v
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|g| g.as_str())
                .filter(|g| groups.contains_key(*g))
                .map(String::from)
                .collect(),
            None => groups
                .get_key_value("dev")
                .map(|(k, _)| k.clone())
                .into_iter()
                .collect(),
        };
        Facts {
            groups,
            default_groups,
            build_system: doc.contains_key("build-system"),
            src_layout: root.join("src").is_dir(),
            mypy_files: mypy_files(tool("mypy"), root),
            requires_python: doc
                .get("project")
                .and_then(|p| p.get("requires-python"))
                .and_then(|v| v.as_str())
                .map(String::from),
        }
    }

    /// The facts of the project at `root`, from its pyproject.toml.
    pub fn read(root: &Path) -> anyhow::Result<Facts> {
        let (_, doc) = crate::config::read_toml(&root.join("pyproject.toml"))?;
        Ok(Facts::from_doc(&doc, root))
    }

    /// Whether `group` lists `package`, or includes a group that reaches it.
    pub fn reaches(&self, group: &str, package: &str) -> bool {
        let (mut seen, mut todo) = (vec![], vec![group]);
        while let Some(g) = todo.pop() {
            if seen.contains(&g) {
                continue;
            }
            seen.push(g);
            for e in self.groups.get(g).into_iter().flatten() {
                match e {
                    Entry::Package(p) if p == package => return true,
                    Entry::Package(_) => {}
                    Entry::Include(i) => todo.push(i),
                }
            }
        }
        false
    }

    /// The group named `task` if it reaches `package`, else `dev` if it does, else the first
    /// group in file order that does.
    pub fn pick_group(&self, task: &str, package: &str) -> Option<String> {
        [task, "dev"]
            .into_iter()
            .chain(self.groups.keys().map(String::as_str))
            .find(|g| self.reaches(g, package))
            .map(String::from)
    }

    /// The groups `uv run` installs, if any of them reaches `package`.
    pub fn uv_run_groups(&self, package: &str) -> Option<Vec<String>> {
        let reached = self.default_groups.iter().any(|g| self.reaches(g, package));
        reached.then(|| self.default_groups.clone())
    }
}

/// Whether the config mypy reads sets `files`: mypy.ini, else .mypy.ini, else `[tool.mypy]`,
/// else setup.cfg's `[mypy]`.
fn mypy_files(tool_mypy: Option<&toml::Value>, root: &Path) -> bool {
    // ponytail: a line scan of the INI files, not configparser; continuation lines and
    // `files` in a `[mypy-PATTERN]` section aren't told apart from the rest.
    let ini = |name: &str| {
        let text = std::fs::read_to_string(root.join(name)).ok()?;
        let (mut section, mut found, mut files) = ("", false, false);
        for line in text.lines().map(str::trim) {
            if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = s.trim();
                found |= section == "mypy";
            } else if section == "mypy" {
                files |= line
                    .split(['=', ':'])
                    .next()
                    .is_some_and(|k| k.trim() == "files");
            }
        }
        Some((found, files))
    };
    let first = |name| ini(name).map(|(_, files)| files);
    first("mypy.ini")
        .or_else(|| first(".mypy.ini"))
        .or_else(|| tool_mypy.map(|m| m.get("files").is_some()))
        .or_else(|| {
            ini("setup.cfg")
                .filter(|&(found, _)| found)
                .map(|(_, files)| files)
        })
        .unwrap_or(false)
}

/// A package name as PEP 503 compares it: lowercase, each run of `-`, `_` and `.` one `-`.
pub fn normalize(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        match c {
            '-' | '_' | '.' if out.ends_with('-') => {}
            '-' | '_' | '.' => out.push('-'),
            c => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// The package a requirement names: `"pytest-cov[toml]>=4"` → `pytest-cov`.
pub fn requirement_name(req: &str) -> Option<String> {
    let req = req.trim();
    let end = req
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(req.len());
    (end > 0).then(|| normalize(&req[..end]))
}

/// The CPython minors whose newest stable download satisfies `requires_python`, ascending, as
/// `X.Y`, from the JSON `uv python list --output-format json` prints; `Err` says why there
/// are none.
pub fn pythons(uv_json: &str, requires_python: Option<&str>) -> Result<Vec<String>, String> {
    #[derive(serde::Deserialize)]
    struct Download {
        version: String,
        version_parts: Parts,
        variant: String,
        implementation: String,
    }
    #[derive(serde::Deserialize)]
    struct Parts {
        major: u64,
        minor: u64,
        patch: u64,
    }
    let spec = requires_python.ok_or("the project sets no requires-python")?;
    // ponytail: only >=, <=, > and < clauses; `==3.12.*`, `~=` and `!=` leave Python unset.
    let clauses = spec
        .split(',')
        .map(|c| {
            let c = c.trim();
            clause(c)
                .ok_or_else(|| format!("requires-python has `{c}`, which zox init doesn't read"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let list: Vec<Download> = serde_json::from_str(uv_json)
        .map_err(|e| format!("can't read uv's list of Pythons: {e}"))?;
    let mut newest = std::collections::BTreeMap::new();
    for d in list.iter().filter(|d| {
        d.implementation == "cpython"
            && d.variant == "default"
            && d.version.chars().all(|c| c.is_ascii_digit() || c == '.')
    }) {
        let Parts {
            major,
            minor,
            patch,
        } = d.version_parts;
        let p = newest.entry((major, minor)).or_insert(patch);
        *p = patch.max(*p);
    }
    let allowed: Vec<String> = newest
        .into_iter()
        .filter(|&((major, minor), patch)| {
            let v = (major, minor, patch);
            clauses.iter().all(|&(op, bound)| match op {
                ">=" => v >= bound,
                "<=" => v <= bound,
                ">" => v > bound,
                _ => v < bound,
            })
        })
        .map(|((major, minor), _)| format!("{major}.{minor}"))
        .collect();
    match allowed.is_empty() {
        true => Err(format!(
            "uv offers no CPython that requires-python `{spec}` allows"
        )),
        false => Ok(allowed),
    }
}

/// `>=3.12` as `(">=", (3, 12, 0))`; `None` for any other operator or version.
fn clause(c: &str) -> Option<(&'static str, (u64, u64, u64))> {
    let op = [">=", "<=", ">", "<"]
        .into_iter()
        .find(|op| c.starts_with(op))?;
    let mut parts = c[op.len()..].trim().split('.').map(|p| p.parse().ok());
    let mut next = |required| {
        parts
            .next()
            .unwrap_or(if required { None } else { Some(0) })
    };
    let v = (next(true)?, next(false)?, next(false)?);
    parts.next().is_none().then_some((op, v))
}

/// `pythons` for the downloads the project's uv offers, read offline.
pub fn uv_pythons(root: &Path, requires_python: Option<&str>) -> Result<Vec<String>, String> {
    let uv = crate::uv::bin().map_err(|e| format!("{e:#}"))?;
    let out = std::process::Command::new(&uv)
        .args([
            "python",
            "list",
            "--only-downloads",
            "--output-format",
            "json",
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("can't run uv ({}): {e}", uv.display()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("`uv python list` failed: {}", err.trim()));
    }
    pythons(&String::from_utf8_lossy(&out.stdout), requires_python)
}

/// The Pythons a written task runs on.
pub enum Python {
    Unset,
    One(String),
    Matrix(Vec<String>),
}

/// A task to write, with only the settings that differ from zox's defaults.
pub struct NewTask {
    pub name: String,
    /// `runtime = "host"`.
    pub host: bool,
    /// `None` is zox's default, `"none"`.
    pub package: Option<&'static str>,
    pub groups: Vec<String>,
    pub python: Python,
    /// The command's tokens as they go into the TOML, braces already escaped.
    pub command: Vec<String>,
}

/// The tools init knows, by the task each gets.
// ponytail: one task per row, for the first tool a group reaches; a project with both mypy and
// pyright gets a `type` task for mypy only.
const KNOWN: [(&str, &[&str]); 3] = [
    ("lint", &["ruff"]),
    ("type", &["mypy", "pyright", "ty"]),
    ("test", &["pytest"]),
];

/// The task init writes for `tool`, in the known tools' row `task`, if a group reaches `tool`:
/// `type` and `test` get the groups `uv run` installs, so they see what `uv run mypy` and
/// `uv run pytest` see.
fn known_task(f: &Facts, task: &str, tool: &str) -> Option<NewTask> {
    let one = || f.pick_group(task, tool).map(|g| vec![g]);
    let groups = match task {
        "lint" => one()?,
        _ => f.uv_run_groups(tool).or_else(one)?,
    };
    let test = if f.build_system && f.src_layout {
        "wheel"
    } else {
        "editable"
    };
    let (package, command): (_, &[&str]) = match tool {
        "ruff" => (None, &["ruff", "check", "."]),
        "mypy" if f.mypy_files => (Some("editable"), &["mypy"]),
        "mypy" => (Some("editable"), &["mypy", "."]),
        "pyright" => (Some("editable"), &["pyright"]),
        "ty" => (Some("editable"), &["ty", "check"]),
        _ => (Some(test), &["pytest", "{posargs}"]),
    };
    Some(NewTask {
        name: task.to_string(),
        host: false,
        package,
        groups,
        python: Python::Unset,
        command: command.iter().map(|t| t.to_string()).collect(),
    })
}

/// The tasks init writes, `test` on `pythons`.
pub fn init_tasks(f: &Facts, pythons: &Result<Vec<String>, String>) -> Vec<NewTask> {
    let found = KNOWN
        .iter()
        .filter_map(|(task, tools)| tools.iter().find_map(|tool| known_task(f, task, tool)));
    found
        .map(|mut t| {
            if t.name == "test" {
                t.python = match pythons.as_deref() {
                    Ok([one]) => Python::One(one.clone()),
                    Ok([]) | Err(_) => Python::Unset,
                    Ok(all) => Python::Matrix(all.to_vec()),
                };
            }
            t
        })
        .collect()
}

/// `t` as one TOML table, in the docs examples' shape: `[{prefix}tasks.NAME]`, then one line
/// per setting.
pub fn render(t: &NewTask, prefix: &str) -> String {
    let s = |v: &str| toml::Value::String(v.to_string()).to_string();
    let list = |vs: &[String]| {
        format!(
            "[{}]",
            vs.iter().map(|v| s(v)).collect::<Vec<_>>().join(", ")
        )
    };
    let bare = !t.name.is_empty()
        && t.name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let key = if bare { t.name.clone() } else { s(&t.name) };
    let mut out = format!("[{prefix}tasks.{key}]\n");
    if t.host {
        out += "runtime = \"host\"\n";
    }
    if let Some(p) = t.package {
        out += &format!("package = {}\n", s(p));
    }
    if !t.groups.is_empty() {
        out += &format!("groups = {}\n", list(&t.groups));
    }
    match &t.python {
        Python::Unset => {}
        Python::One(v) => out += &format!("python = {}\n", s(v)),
        Python::Matrix(vs) => out += &format!("matrix = {{ python = {} }}\n", list(vs)),
    }
    out + &format!("commands = [{}]\n", list(&t.command))
}

/// `a`, `a and b`, `a, b and c`.
pub(crate) fn and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The file `name` in `dir`, as a path from `cwd`, which is `dir` or below it.
pub(crate) fn near(dir: &Path, cwd: &Path, name: &str) -> PathBuf {
    let up = cwd.strip_prefix(dir).map_or(0, |p| p.components().count());
    std::iter::repeat_n("..", up)
        .collect::<PathBuf>()
        .join(name)
}

/// For a project that has tasks to install and no `uv.lock`.
pub const LOCK_NOTE: &str = "zox installs from uv.lock; run `uv lock` first.\n";

/// `zox init`: tasks for the known tools the project's dependency groups reach, written to
/// `[tool.zox]` in pyproject.toml, or to a new zox.toml.
pub fn init(cwd: &Path, zox_toml: bool) -> anyhow::Result<ExitCode> {
    let Some(root) = cwd.ancestors().find(|d| d.join("pyproject.toml").is_file()) else {
        bail!("zox init needs a pyproject.toml; start one with `uv init`");
    };
    if let Some(r) = crate::config::locate(cwd)?
        && r.starts_with(root)
    {
        let name = if r.join("zox.toml").is_file() {
            "zox.toml"
        } else {
            "pyproject.toml"
        };
        bail!(
            "{} already configures zox; add a task with `zox add NAME -- COMMAND`",
            near(&r, cwd, name).display()
        );
    }
    let f = Facts::read(root)?;
    let found = init_tasks(&f, &Err(String::new()));
    if found.is_empty() {
        bail!(
            "found no tools zox knows in your dependency groups; add a task with \
             `zox add NAME -- COMMAND`"
        );
    }
    let pythons = match found.iter().any(|t| t.name == "test") {
        true => uv_pythons(root, f.requires_python.as_deref()),
        false => Err(String::new()),
    };
    let tasks = init_tasks(&f, &pythons);
    let (name, prefix) = if zox_toml {
        ("zox.toml", "")
    } else {
        ("pyproject.toml", "tool.zox.")
    };
    let file = root.join(name);
    let old = if zox_toml {
        String::new()
    } else {
        std::fs::read_to_string(&file)?
    };
    let mut text = old.clone();
    for t in &tasks {
        text = crate::edit::insert_task(&text, prefix, &t.name, &render(t, prefix))
            .with_context(|| format!("in {}", file.display()))?;
    }
    std::fs::write(&file, &text).with_context(|| format!("cannot write {}", file.display()))?;
    if let Err(e) = crate::config::parse(root) {
        match zox_toml {
            true => std::fs::remove_file(&file)?,
            false => std::fs::write(&file, &old)?,
        }
        bail!("zox init wrote a config it can't read, which is a bug: {e:#}");
    }

    let tools: Vec<String> = tasks.iter().map(|t| t.command[0].clone()).collect();
    let mut out = format!(
        "Found {} in your dependency groups.\nAdded to {}:\n",
        and(&tools),
        near(root, cwd, name).display()
    );
    let shown: Vec<String> = tasks.iter().map(|t| t.command.join(" ")).collect();
    let width = shown.iter().map(String::len).max().unwrap_or(0);
    for (t, cmd) in tasks.iter().zip(&shown) {
        let s = if t.groups.len() == 1 { "" } else { "s" };
        out += &format!(
            "  {:<4}  {cmd:<width$}  (group{s} {})",
            t.name,
            t.groups.join(", ")
        );
        match &t.python {
            Python::Unset => {}
            Python::One(v) => out += &format!(", on Python {v}"),
            Python::Matrix(vs) => out += &format!(", on Python {}", and(vs)),
        }
        out.push('\n');
    }
    if let Some(t) = tasks.iter().find(|t| t.name == "test") {
        if t.package == Some("wheel") {
            out += "test installs a wheel of your project, so it tests what your users install.\n";
        }
        match (&t.python, &pythons) {
            (Python::Matrix(_), _) => {
                out += "test runs on every Python requires-python allows; trim the list if you \
                        don't support one.\n"
            }
            (Python::Unset, Err(why)) => {
                out += &format!("test has no Python setting, so uv picks one: {why}.\n")
            }
            _ => {}
        }
    }
    if !root.join("uv.lock").is_file() {
        out += LOCK_NOTE;
    }
    out += "Add more with `zox add NAME -- COMMAND`. Run `zox` to run them, or `zox graph` to \
            see the plan.\n\
            `zox ci github` or `zox ci gitlab` writes a CI pipeline that runs them.\n";
    crate::emit(&out)?;
    Ok(ExitCode::SUCCESS)
}

/// The task `zox add` writes to run `command` from `root`, and a phrase saying which
/// environment it chose: a known tool's, a group's, `uv run`'s, or none (a host task).
pub fn add_task(
    f: Option<&Facts>,
    root: &Path,
    name: &str,
    command: &[String],
) -> anyhow::Result<(NewTask, String)> {
    let Some(program) = command.first() else {
        bail!("zox add needs a command after `--`: zox add NAME -- COMMAND");
    };
    let is_python = |p: &str| matches!(p, "python" | "python3");
    let tool = match command {
        [py, m, tool, ..] if is_python(py) && m == "-m" => normalize(tool),
        _ => normalize(program),
    };
    let venv = root
        .join(".venv")
        .join(if cfg!(windows) { "Scripts" } else { "bin" });
    let in_venv = Path::new(program).components().count() == 1
        && crate::proc::which(Path::new(program), Some(venv.as_os_str()), root).is_some();
    let known = KNOWN
        .iter()
        .find(|(_, tools)| tools.contains(&tool.as_str()))
        .and_then(|(row, _)| known_task(f?, row, &tool));
    let editable = Some("editable");
    let (host, package, groups) = if let Some(k) = known {
        // A group named like the task, with the tool in it, holds what this command needs:
        // `bench = ["pytest", "pytest-benchmark"]`.
        match f {
            Some(f) if f.reaches(name, &tool) => (false, k.package, vec![name.to_string()]),
            _ => (false, k.package, k.groups),
        }
    } else if let Some(f) = f
        && f.groups.contains_key(name)
    {
        (false, editable, vec![name.to_string()])
    } else if let Some(g) = f.and_then(|f| f.pick_group(name, &normalize(program))) {
        (false, editable, vec![g])
    } else if is_python(program) || in_venv {
        match f {
            Some(f) => (false, editable, f.default_groups.clone()),
            None => (false, None, vec![]),
        }
    } else {
        (true, None, vec![])
    };
    let s = if groups.len() == 1 { "" } else { "s" };
    let phrase = match (host, package) {
        (true, _) => "on the host, from PATH (its `runtime` setting)".to_string(),
        _ if !groups.is_empty() => {
            format!(
                "with the {} group{s} installed (its `groups` setting)",
                and(&groups)
            )
        }
        (_, Some(_)) => "with the project's dependencies installed (its `package` setting)".into(),
        (_, None) => "in a Python environment of its own (its `groups` setting)".into(),
    };
    let command = command.iter().map(|t| match t.as_str() {
        "{posargs}" => t.clone(),
        _ => crate::template::escape(t),
    });
    let task = NewTask {
        name: name.to_string(),
        host,
        package,
        groups,
        python: Python::Unset,
        command: command.collect(),
    };
    Ok((task, phrase))
}

/// `zox add NAME -- COMMAND`: one task, in the config `zox run` reads; with none, in a new
/// `[tool.zox]` in the nearest pyproject.toml, or else a new zox.toml here.
pub fn add(cwd: &Path, name: &str, command: &[String]) -> anyhow::Result<ExitCode> {
    // Inside a task, `uv run` would use .venv instead of the task's own environment.
    let dropped = matches!(command, [uv, run, ..] if uv == "uv" && run == "run");
    let command = if dropped { &command[2..] } else { command };
    if dropped && let Some(flag) = command.first().filter(|t| t.starts_with('-')) {
        bail!(
            "zox add can't keep `uv run {flag}`: a task's own settings choose its environment, so \
             give the command without `uv run` and set `groups` or `packages` in its table"
        );
    }
    let found = crate::config::locate(cwd)?;
    let (root, file_name, prefix) = match &found {
        Some(r) if r.join("zox.toml").is_file() => (r.clone(), "zox.toml", ""),
        Some(r) => (r.clone(), "pyproject.toml", "tool.zox."),
        None => match cwd.ancestors().find(|d| d.join("pyproject.toml").is_file()) {
            Some(r) => (r.to_path_buf(), "pyproject.toml", "tool.zox."),
            None => (cwd.to_path_buf(), "zox.toml", ""),
        },
    };
    let (file, shown) = (root.join(file_name), near(&root, cwd, file_name));
    crate::config::check_name("family", name)?;
    if name == crate::config::WHEEL {
        bail!("the family name {name:?} is reserved for wheel builds");
    }
    if found.is_some() {
        let p = crate::config::parse(&root)?;
        if p.set(name).is_some() {
            bail!("{} already has a set {name}", shown.display());
        }
        if p.cells().any(|c| c.family == name) {
            bail!("{} already has a task family {name}", shown.display());
        }
    }
    let f = match root.join("pyproject.toml").is_file() {
        true => Some(Facts::read(&root)?),
        false => None,
    };
    let (task, phrase) = add_task(f.as_ref(), &root, name, command)?;
    let old = match file.is_file() {
        true => Some(std::fs::read_to_string(&file)?),
        false => None,
    };
    let text = crate::edit::insert_task(
        old.as_deref().unwrap_or(""),
        prefix,
        name,
        &render(&task, prefix),
    )
    .with_context(|| format!("in {}", shown.display()))?;
    std::fs::write(&file, &text).with_context(|| format!("cannot write {}", file.display()))?;
    if let Err(e) = crate::config::parse(&root) {
        match &old {
            Some(old) => std::fs::write(&file, old)?,
            None => std::fs::remove_file(&file)?,
        }
        return Err(e);
    }

    let program = Path::new(&command[0]);
    if task.host
        && crate::proc::which(program, std::env::var_os("PATH").as_deref(), &root).is_none()
    {
        eprintln!(
            "zox: warning: {} is not on PATH; the task runs it from there",
            program.display()
        );
    }
    let mut out = format!(
        "Added {name} to {}: runs `{}` {phrase}.\n",
        shown.display(),
        command.join(" ")
    );
    if dropped {
        out += "zox left out the leading `uv run`: in a task it would run in .venv, not in the \
                task's own environment.\n";
    }
    if root != cwd {
        out += &format!(
            "Its commands run from the project root, {}.\n",
            root.display()
        );
    }
    let mut cli = <crate::cli::Cli as clap::CommandFactory>::command();
    cli.build();
    out += &match cli.get_subcommands().any(|c| c.get_name() == name) {
        true => format!(
            "`zox {name}` is zox's own command, so this task runs only as `zox run {name}`.\n"
        ),
        false => format!("Run it with `zox run {name}`.\n"),
    };
    crate::emit(&out)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(doc: &str) -> Facts {
        Facts::from_doc(&toml::from_str(doc).unwrap(), Path::new("no-such-dir"))
    }

    #[test]
    fn requirement_names() {
        let name = |r| requirement_name(r);
        assert_eq!(name("pytest>=8").as_deref(), Some("pytest"));
        assert_eq!(
            name("Pytest_Cov[toml]>=4; python_version>'3.9'").as_deref(),
            Some("pytest-cov")
        );
        assert_eq!(
            name("ruff @ https://example.com/ruff.whl").as_deref(),
            Some("ruff")
        );
        assert_eq!(name("mkdocs.material").as_deref(), Some("mkdocs-material"));
        assert_eq!(name("  "), None);
    }

    #[test]
    fn groups_follow_include_group() {
        let f = facts(
            r#"[dependency-groups]
dev = [{include-group = "lint"}, {include-group = "test"}]
lint = ["ruff"]
test = ["pytest"]
"#,
        );
        assert!(f.reaches("dev", "pytest"));
        assert!(!f.reaches("lint", "pytest"));
        let f = facts(
            r#"[dependency-groups]
a = [{include-group = "b"}]
b = [{include-group = "a"}]
"#,
        );
        assert!(!f.reaches("a", "x"));
    }

    #[test]
    fn default_groups_follow_uv() {
        let groups = "[dependency-groups]\ntest = [\"pytest\"]\ndev = [\"ruff\"]\n";
        assert_eq!(facts(groups).default_groups, ["dev"]);
        assert!(
            facts("[dependency-groups]\ntest = []\n")
                .default_groups
                .is_empty()
        );
        let listed = format!("{groups}[tool.uv]\ndefault-groups = [\"test\", \"missing\"]\n");
        assert_eq!(facts(&listed).default_groups, ["test"]);
        let all = format!("{groups}[tool.uv]\ndefault-groups = \"all\"\n");
        assert_eq!(facts(&all).default_groups, ["test", "dev"]);
    }

    #[test]
    fn legacy_dev_dependencies_count_as_dev() {
        let f = facts("[tool.uv]\ndev-dependencies = [\"pytest\"]\n");
        assert!(f.reaches("dev", "pytest"));
        assert_eq!(f.default_groups, ["dev"]);
    }

    #[test]
    fn pick_group_prefers_the_task_name_then_dev_then_file_order() {
        let all = "tools = [\"mypy\"]\ndev = [\"mypy\"]\ntype = [\"mypy\"]\n";
        let pick = |groups: &str| {
            facts(&format!("[dependency-groups]\n{groups}")).pick_group("type", "mypy")
        };
        assert_eq!(pick(all).as_deref(), Some("type"));
        assert_eq!(
            pick("tools = [\"mypy\"]\ndev = [\"mypy\"]\n").as_deref(),
            Some("dev")
        );
        assert_eq!(pick("tools = [\"mypy\"]\n").as_deref(), Some("tools"));
        assert_eq!(pick("tools = [\"ruff\"]\n"), None);
    }

    const UV_PYTHONS: &str = include_str!("../tests/fixtures/uv-pythons.json");

    #[test]
    fn pythons_from_uv_and_requires_python() {
        let list = |spec| pythons(UV_PYTHONS, Some(spec)).unwrap();
        assert_eq!(list(">=3.12"), ["3.12", "3.13", "3.14"]);
        assert_eq!(list(">=3.11,<3.14"), ["3.11", "3.12", "3.13"]);
        assert_eq!(list(">=3.12,<=3.13"), ["3.12"]);
        assert_eq!(list(" >= 3.12 , < 3.14 "), ["3.12", "3.13"]);
        assert_eq!(list(">3.12"), ["3.12", "3.13", "3.14"]);
        // No PyPy or GraalPy 3.10, and the newest 3.13 is 3.13.9, not the free-threaded 3.13.10.
        assert_eq!(list(">=3.10,<=3.13.9"), ["3.11", "3.12", "3.13"]);
    }

    #[test]
    fn pythons_say_why_there_are_none() {
        let e = pythons(UV_PYTHONS, Some("==3.12.*")).unwrap_err();
        assert!(e.contains("==3.12.*"), "{e}");
        let e = pythons(UV_PYTHONS, None).unwrap_err();
        assert!(e.contains("requires-python"), "{e}");
        assert!(pythons("not json", Some(">=3.12")).is_err());
    }

    #[test]
    fn mypy_files_follows_the_config_mypy_reads() {
        let files = |configs: &[(&str, &str)]| {
            let dir = tempfile::TempDir::new().unwrap();
            for (name, text) in configs {
                std::fs::write(dir.path().join(name), text).unwrap();
            }
            Facts::read(dir.path()).unwrap().mypy_files
        };
        let tool_mypy = ("pyproject.toml", "[tool.mypy]\nfiles = [\"src\"]\n");
        let no_tool = ("pyproject.toml", "[project]\nname = \"p\"\n");
        assert!(files(&[no_tool, ("mypy.ini", "[mypy]\nfiles = src\n")]));
        assert!(files(&[no_tool, (".mypy.ini", "[mypy]\nfiles: src\n")]));
        assert!(files(&[
            no_tool,
            ("setup.cfg", "[metadata]\nname = p\n\n[mypy]\nfiles = src\n")
        ]));
        // mypy reads mypy.ini first, and setup.cfg only when it has a [mypy] section.
        assert!(!files(&[
            tool_mypy,
            ("mypy.ini", "[mypy]\nstrict = True\n")
        ]));
        assert!(files(&[tool_mypy, ("setup.cfg", "[flake8]\nfiles = x\n")]));
        assert!(!files(&[no_tool, ("setup.cfg", "[flake8]\nfiles = x\n")]));
    }

    #[test]
    fn facts_read_build_system_layout_and_mypy_files() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"p\"\nrequires-python = \">=3.12\"\n\n\
             [build-system]\nrequires = [\"hatchling\"]\n\n[tool.mypy]\nfiles = [\"src\"]\n",
        )
        .unwrap();
        let f = Facts::read(dir.path()).unwrap();
        assert!(f.build_system && f.src_layout && f.mypy_files);
        assert_eq!(f.requires_python.as_deref(), Some(">=3.12"));
        let f = facts("");
        assert!(!f.build_system && !f.src_layout && !f.mypy_files);
        assert_eq!(f.requires_python, None);
    }
}
