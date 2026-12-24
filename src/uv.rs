//! `uv` discovery, the exact `uv` invocations that provision a task venv or
//! build a wheel, and running them: provisioning under the lock, manifests,
//! and wheel builds. The invocation planners are pure functions.

use crate::ir::{
    BuildNode, EnvMode, EnvSpec, PackageMode, ResolutionStrategy, TaskSpec, sha256_hex, short_hash,
    slug,
};
use crate::proc::{Exit, Proc, Sink, Stop, host_env, run, which};
use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::sync::watch;

/// The oldest `uv` with every flag provisioning uses (`uv venv --clear` arrived in 0.8.0).
pub const MIN_UV: (u64, u64, u64) = (0, 8, 0);
/// Host variables removed from zox's own `uv` calls: each overrides a choice zox makes
/// with a flag or `UV_PROJECT_ENVIRONMENT`, such as `UV_NO_GROUP=test` dropping a group from
/// `--only-group test` with no error; `VIRTUAL_ENV` only draws a warning from every `uv sync`.
pub const SCRUB: [&str; 11] = [
    "UV_LOCKED",
    "UV_FROZEN",
    "UV_PYTHON",
    "UV_NO_GROUP",
    "UV_NO_DEV",
    "UV_NO_EDITABLE",
    "UV_NO_INSTALL_PROJECT",
    "UV_NO_INSTALL_WORKSPACE",
    "UV_PROJECT",
    "UV_WORKING_DIR",
    "VIRTUAL_ENV",
];
pub const INSTALL_URL: &str = "https://docs.astral.sh/uv/getting-started/installation/";

#[derive(Debug, Clone)]
pub struct Uv {
    pub bin: PathBuf,
    pub version: (u64, u64, u64),
}

/// One `uv` call. `argv[0]` is the `uv` binary; it runs with cwd = the project root, the host
/// environment minus `SCRUB`, plus `env`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl Invocation {
    /// The arguments before the first flag, such as `sync` or `pip install`.
    pub fn what(&self) -> String {
        let words: Vec<&str> = self.argv[1..]
            .iter()
            .map(String::as_str)
            .take_while(|a| !a.starts_with('-'))
            .collect();
        words.join(" ")
    }
}

/// Parses `uv 0.12.6 (x86_64-unknown-linux-gnu)`.
pub fn parse_version(stdout: &str) -> Option<(u64, u64, u64)> {
    let mut words = stdout.split_whitespace();
    if words.next()? != "uv" {
        return None;
    }
    let mut parts = words.next()?.split('.').map(|p| p.parse().ok());
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

/// `ZOX_UV_BIN`, else the `uv` beside zox's own executable (where `pip install 'zox[uv]'` puts
/// it), else `uv` on `PATH`, as an absolute path (uv runs from the project root, not the
/// caller's directory).
pub fn bin() -> anyhow::Result<PathBuf> {
    let named = std::env::var_os("ZOX_UV_BIN");
    if named.is_none()
        && let Some(uv) = beside_zox()
    {
        return Ok(uv);
    }
    let bin = named.map_or_else(|| "uv".into(), PathBuf::from);
    let cwd = std::env::current_dir()?;
    let path = std::env::var_os("PATH");
    which(&bin, path.as_deref(), &cwd).with_context(|| {
        format!(
            "uv not found ({}; set ZOX_UV_BIN or add it to PATH); install it from {INSTALL_URL} \
             or with `pip install 'zox[uv]'`",
            bin.display()
        )
    })
}

/// The `uv` in the directory of zox's own executable, through any link to it, as pipx and
/// `uv tool` make.
fn beside_zox() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    // Windows would give a `\\?\` path, and its pipx copies zox rather than linking it.
    #[cfg(unix)]
    let exe = exe.canonicalize().ok()?;
    let dir = exe.parent()?;
    let path = std::env::join_paths([dir]).ok()?;
    which(Path::new("uv"), Some(&path), dir)
}

/// `bin()`, checked against `MIN_UV`; `None` if cancelled first.
pub async fn discover(cancel: watch::Receiver<Stop>) -> anyhow::Result<Option<Uv>> {
    probe(bin()?, cancel).await
}

/// Runs `bin --version` and checks it against `MIN_UV`; `None` if cancelled first, with the
/// probe torn down and reaped (a slow wrapper must not hold up a stop).
pub async fn probe(bin: PathBuf, cancel: watch::Receiver<Stop>) -> anyhow::Result<Option<Uv>> {
    let shown = bin.display();
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("--version");
    let Some(out) = crate::proc::output(cmd, cancel).await else {
        return Ok(None);
    };
    let out =
        out.with_context(|| format!("cannot run uv ({shown}); install it from {INSTALL_URL}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(version) = parse_version(&text).filter(|_| out.status.success()) else {
        bail!(
            "cannot read the uv version from `{shown} --version` ({:?}); install uv from {INSTALL_URL}",
            text.trim()
        );
    };
    if version < MIN_UV {
        let (a, b, c) = version;
        let (x, y, z) = MIN_UV;
        bail!(
            "uv {a}.{b}.{c} ({shown}) is older than the minimum {x}.{y}.{z}; upgrade it: {INSTALL_URL}"
        );
    }
    Ok(Some(Uv { bin, version }))
}

fn flags(flag: &str, values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|v| [flag.to_string(), v.clone()])
        .collect()
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A built wheel and its SHA-256, read once when it is built, for every task that installs it.
#[derive(Debug, Clone)]
pub struct Wheel {
    pub path: PathBuf,
    pub sha256: String,
}

/// The `uv sync` that builds `zox dev`'s environment at `venv`: the project editable, and uv's
/// default groups unless the `[dev]` table names its own.
pub fn dev_sync(uv: &Uv, t: &TaskSpec, uv_default_groups: bool, venv: &Path) -> Invocation {
    let es = &t.env_spec;
    let mode = match es.mode {
        EnvMode::Frozen => "--frozen",
        _ => "--locked",
    };
    let mut argv = vec![path(&uv.bin), "sync".into(), mode.into()];
    argv.extend(flags("--python", t.python.as_slice()));
    if !uv_default_groups {
        argv.push("--no-default-groups".into());
        argv.extend(flags("--group", &es.groups));
    }
    argv.extend(flags("--extra", &es.extras));
    Invocation {
        argv,
        env: vec![("UV_PROJECT_ENVIRONMENT".into(), path(venv))],
    }
}

/// The `uv` calls that reconcile `t`'s venv with its request. `wheel` is the built wheel
/// for a `wheel`-mode task, and `project` the `[project] name` it reinstalls.
pub fn provision_plan(
    uv: &Uv,
    t: &TaskSpec,
    venv: &Path,
    wheel: Option<&Path>,
    project: &str,
) -> Vec<Invocation> {
    let v = path(venv);
    let call = |args: Vec<String>| Invocation {
        argv: [vec![path(&uv.bin)], args].concat(),
        env: vec![("UV_PROJECT_ENVIRONMENT".into(), v.clone())],
    };
    let python = flags("--python", t.python.as_slice());
    let es = &t.env_spec;
    if t.is_empty_env() {
        // `--quiet`: `uv venv` otherwise prints "Activate with: source ..." on every run.
        let args = [
            vec!["venv".into(), "--quiet".into(), "--clear".into(), v.clone()],
            python,
        ]
        .concat();
        return vec![call(args)];
    }
    let wheel = || match (t.package, wheel) {
        (p, Some(w)) if p.builds() => path(w),
        _ => panic!("a wheel-mode task is provisioned with its built wheel"),
    };
    let mut args: Vec<String> = Vec::new();
    match es.mode {
        EnvMode::Locked | EnvMode::Frozen => {
            let locked = matches!(es.mode, EnvMode::Locked);
            args.extend([
                "sync".into(),
                if locked { "--locked" } else { "--frozen" }.into(),
            ]);
            if t.package == PackageMode::None {
                args.extend(python);
                args.extend(flags("--only-group", &es.groups));
                return vec![call(args)];
            }
            args.push("--no-default-groups".into());
            args.extend(python);
            if t.package.builds() {
                args.push("--no-install-project".into());
            }
            args.extend(flags("--group", &es.groups));
            args.extend(flags("--extra", &es.extras));
            let mut calls = vec![call(args)];
            if t.package.builds() {
                let install = [
                    "pip",
                    "install",
                    "--python",
                    &v,
                    "--no-deps",
                    "--reinstall-package",
                    project,
                ];
                calls.push(call(
                    [install.map(String::from).to_vec(), vec![wheel()]].concat(),
                ));
            }
            calls
        }
        EnvMode::Resolved { resolution } => {
            let venv_call = call(
                [
                    vec![
                        "venv".into(),
                        "--quiet".into(),
                        "--allow-existing".into(),
                        v.clone(),
                    ],
                    python,
                ]
                .concat(),
            );
            args.extend(
                ["pip", "install", "--python", &v, "--exact", "--upgrade"].map(String::from),
            );
            // Always explicit: a host `UV_RESOLUTION` or `[tool.uv] resolution` must not change
            // which versions a cell tests.
            let strategy = match resolution {
                ResolutionStrategy::Highest => "highest",
                ResolutionStrategy::LowestDirect => "lowest-direct",
            };
            args.extend(["--resolution".into(), strategy.into()]);
            if t.package != PackageMode::None {
                args.extend(["-r".into(), "pyproject.toml".into()]);
                args.extend(flags("--extra", &es.extras));
            }
            args.extend(flags("--group", &es.groups));
            args.extend(es.packages.iter().cloned());
            match t.package {
                PackageMode::None => {}
                PackageMode::Editable => args.extend(["-e".into(), ".".into()]),
                PackageMode::Wheel | PackageMode::Sdist => {
                    args.extend([wheel(), "--reinstall-package".into(), project.into()])
                }
            }
            vec![venv_call, call(args)]
        }
    }
}

/// The `uv build` call for one wheel build node; the caller empties `out_dir` first.
pub fn build_plan(uv: &Uv, n: &BuildNode, out_dir: &Path) -> Invocation {
    // Plain `uv build` makes the sdist, then the wheel from that sdist.
    let mut argv = vec![path(&uv.bin), "build".into()];
    if !n.sdist {
        argv.push("--wheel".into());
    }
    argv.extend(flags("--python", n.python.as_slice()));
    argv.extend(["--out-dir".into(), path(out_dir)]);
    Invocation {
        argv,
        env: Vec::new(),
    }
}

// Provisioning: runs the plans above and records what they produced.

/// What a task asked for; the manifest records it next to what it got.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub package: PackageMode,
    pub env: EnvSpec,
    pub python: Option<String>,
}

impl Request {
    pub fn of(t: &TaskSpec) -> Request {
        Request {
            package: t.package,
            env: t.env_spec.clone(),
            python: t.python.clone(),
        }
    }
}

/// The venv's interpreter, from `<venv>/pyvenv.cfg`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Interpreter {
    pub home: PathBuf,
    pub implementation: String,
    pub version: String,
}

/// `<venv>/zox-manifest.json`: a record of the provisioned env. It never gates reuse; its hash is
/// the run report's environment ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub request: Request,
    pub interpreter: Interpreter,
    pub uv_version: String,
    pub inventory: Vec<String>,
    pub wheel_sha256: Option<String>,
}

/// `<root>/.zox/`, created with a `.gitignore` of `*` (written only if absent).
pub fn ensure_zox_dir(root: &Path) -> anyhow::Result<PathBuf> {
    let dir = root.join(".zox");
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "*\n")
            .with_context(|| format!("cannot write {}", ignore.display()))?;
    }
    Ok(dir)
}

/// A task's venv: `<cache>/envs/<slug>`, where `cache` is the project's cache entry.
pub fn venv_dir(cache: &Path, id: &str) -> PathBuf {
    cache.join("envs").join(slug(id))
}

/// Whether uv keeps its cache between calls, or `None` if cancelled first. uv serializes
/// concurrent builds of one source tree only through that cache; with `UV_NO_CACHE`,
/// `--no-cache`, or `no-cache = true` in its configuration, every call gets a fresh temporary
/// cache, so `uv cache dir` changes per call. A cancelled probe is torn down with its group.
pub async fn cache_persists(
    uv: &Uv,
    root: &Path,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<bool>> {
    let mut dirs = Vec::new();
    for _ in 0..2 {
        let mut cmd = tokio::process::Command::new(&uv.bin);
        cmd.args(["cache", "dir"])
            .current_dir(root)
            .env_clear()
            .envs(uv_env(host_env(), &[]));
        let Some(o) = crate::proc::output(cmd, cancel.clone()).await else {
            return Ok(None);
        };
        let o = o.with_context(|| format!("cannot run {}", uv.bin.display()))?;
        if !o.status.success() {
            bail!(
                "`uv cache dir` failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        dirs.push(String::from_utf8_lossy(&o.stdout).trim().to_string());
    }
    Ok(Some(dirs[0] == dirs[1]))
}

/// Opens the lock file `<root>/.zox/<name>`, creating it, without locking it.
pub fn lock_file(root: &Path, name: &str) -> anyhow::Result<(PathBuf, std::fs::File)> {
    let path = ensure_zox_dir(root)?.join(name);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    Ok((path, file))
}

/// Whether the venv must be deleted before reconciling: no manifest, a different python request,
/// or an interpreter whose `home` no longer exists (e.g. that Python was uninstalled).
pub fn must_recreate(prev: Option<&Manifest>, t: &TaskSpec) -> bool {
    prev.is_none_or(|m| m.request.python != t.python || !m.interpreter.home.exists())
}

/// Whether two interpreters share an implementation and a major.minor version: the venv is
/// pinned to the minor, so a patch upgrade alone keeps it.
fn same_python(a: &Interpreter, b: &Interpreter) -> bool {
    let minor = |v: &str| v.split('.').take(2).map(String::from).collect::<Vec<_>>();
    a.implementation == b.implementation && minor(&a.version) == minor(&b.version)
}

/// The environment ID: the SHA-256 of the manifest's JSON.
pub fn env_id(m: &Manifest) -> String {
    sha256_hex(
        serde_json::to_string(m)
            .expect("a manifest serializes")
            .as_bytes(),
    )
}

/// The environment for zox's own `uv` calls: the host's, minus `SCRUB`, plus `extra`.
pub(crate) fn uv_env(
    mut host: BTreeMap<String, String>,
    extra: &[(String, String)],
) -> BTreeMap<String, String> {
    for key in SCRUB {
        host.remove(key);
    }
    host.extend(extra.iter().cloned());
    host
}

/// A `uv` call that did not succeed; the task report keeps its exit code.
#[derive(Debug)]
pub struct UvFailed {
    pub what: String,
    pub exit: Exit,
}

impl std::fmt::Display for UvFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "`uv {}` failed ({}); see the task log",
            self.what, self.exit
        )
    }
}

impl std::error::Error for UvFailed {}

/// Runs one `uv` call from the project root; false if it was cancelled.
async fn run_uv(
    inv: &Invocation,
    root: &Path,
    sink: &Sink,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<bool> {
    let p = Proc {
        argv: inv.argv.clone(),
        shown_as: Some("uv"),
        env: uv_env(host_env(), &inv.env),
        cwd: root.to_path_buf(),
        interactive: false,
    };
    match run(&p, sink, cancel).await {
        Exit::Code(0) => Ok(true),
        Exit::Cancelled => Ok(false),
        exit => Err(UvFailed {
            what: inv.what(),
            exit,
        }
        .into()),
    }
}

pub(crate) fn interpreter(venv: &Path) -> anyhow::Result<Interpreter> {
    let file = venv.join("pyvenv.cfg");
    let cfg = std::fs::read_to_string(&file)
        .with_context(|| format!("cannot read {}", file.display()))?;
    let get = |key: &str| {
        cfg.lines()
            .find_map(|l| {
                l.split_once('=')
                    .filter(|(k, _)| k.trim() == key)
                    .map(|(_, v)| v.trim().to_string())
            })
            .with_context(|| format!("{} has no {key}", file.display()))
    };
    Ok(Interpreter {
        home: get("home")?.into(),
        implementation: get("implementation")?,
        version: get("version_info")?,
    })
}

/// `name==version` for each `*.dist-info` in the venv's `site-packages`, followed by its
/// `direct_url.json` when it has one, sorted: read from disk, so there is no process to wait on
/// or cancel.
fn inventory(venv: &Path) -> anyhow::Result<Vec<String>> {
    let lib = venv.join("lib");
    let mut libs = vec![lib.clone()]; // Windows: `Lib\site-packages`
    for dir in std::fs::read_dir(&lib).with_context(|| format!("cannot read {}", lib.display()))? {
        libs.push(dir?.path()); // elsewhere: `lib/pythonX.Y/site-packages`
    }
    let mut out = Vec::new();
    for dir in libs {
        let Ok(entries) = std::fs::read_dir(dir.join("site-packages")) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            let dist = path
                .file_name()
                .and_then(|n| n.to_str()?.strip_suffix(".dist-info"));
            let Some((name, version)) = dist.and_then(|d| d.split_once('-')) else {
                continue;
            };
            // PEP 610: an install from a path, URL, or VCS (and an editable one) records its
            // origin, so a same-version package from another source changes the env ID.
            let origin = match std::fs::read_to_string(path.join("direct_url.json")) {
                Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(json) => format!(" {json}"),
                    Err(_) => format!(" {}", text.trim()),
                },
                Err(_) => String::new(),
            };
            out.push(format!("{name}=={version}{origin}"));
        }
    }
    out.sort();
    Ok(out)
}

fn project_name(root: &Path) -> anyhow::Result<String> {
    let (_, doc) = crate::config::read_toml(&root.join("pyproject.toml"))?;
    let name = doc
        .get("project")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str());
    name.map(String::from)
        .context("package = \"wheel\" needs [project] name in pyproject.toml")
}

/// Removes `dir` and everything in it off the runtime thread: a large venv takes seconds, which
/// would stall every other task's output and the stop signals.
pub async fn remove_dir(dir: &Path) -> anyhow::Result<()> {
    let owned = dir.to_path_buf();
    tokio::task::spawn_blocking(move || crate::sys::remove_dir_all(&owned))
        .await?
        .with_context(|| format!("cannot remove {}{}", dir.display(), crate::sys::BUSY_HINT))
}

/// Reconciles `<cache>/envs/<slug>` with `t`'s request and writes its manifest, where `cache` is
/// the project's cache entry. Returns the environment ID, or `None` if cancelled; a failing `uv`
/// call is an error.
pub async fn provision(
    uv: &Uv,
    t: &TaskSpec,
    root: &Path,
    cache: &Path,
    wheel: Option<&Wheel>,
    sink: &Sink,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<String>> {
    let venv = venv_dir(cache, &t.id);
    let file = venv.join("zox-manifest.json");
    let prev: Option<Manifest> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let mut fresh = must_recreate(prev.as_ref(), t);
    if fresh && venv.exists() {
        remove_dir(&venv).await?;
    }
    let project = if t.package.builds() {
        project_name(root)?
    } else {
        String::new()
    };
    let interpreter = loop {
        for inv in provision_plan(uv, t, &venv, wheel.map(|w| w.path.as_path()), &project) {
            sink.stage(&format!("provisioning (uv {})", inv.what()));
            if !run_uv(&inv, root, sink, cancel.clone()).await? {
                return Ok(None);
            }
        }
        let now = interpreter(&venv)?;
        // With `python` unset, a changed `.python-version` switches the interpreter in place, and
        // `uv venv --allow-existing` keeps the old minor's scripts: start over once.
        match &prev {
            Some(m) if !fresh && !same_python(&m.interpreter, &now) => {
                remove_dir(&venv).await?;
                fresh = true;
            }
            _ => break now,
        }
    };
    let (a, b, c) = uv.version;
    let manifest = Manifest {
        request: Request::of(t),
        interpreter,
        uv_version: format!("{a}.{b}.{c}"),
        inventory: inventory(&venv)?,
        wheel_sha256: wheel.map(|w| w.sha256.clone()),
    };
    std::fs::write(&file, serde_json::to_string_pretty(&manifest)?)
        .with_context(|| format!("cannot write {}", file.display()))?;
    let json = serde_json::to_string(&manifest)?;
    Ok(Some(keep_manifest(cache, &short_hash(&t.id), &json)?))
}

/// Keeps a manifest's compact JSON at `<cache>/manifests/<env_id>.json` and returns the ID, which
/// equals `env_id` of the same manifest: the file's SHA-256 is its name. A kept file is
/// never rewritten; a new one goes through a temporary file named by `tag` (the task's
/// `short_hash`, not its slug, so the name stays short) and the process, so neither a
/// concurrent run nor another task with the same ID can read part of one.
pub fn keep_manifest(cache: &Path, tag: &str, json: &str) -> anyhow::Result<String> {
    let id = sha256_hex(json.as_bytes());
    let dir = cache.join("manifests");
    let file = dir.join(format!("{id}.json"));
    if !file.exists() {
        let tmp = dir.join(format!(".{id}.{tag}.{}.tmp", std::process::id()));
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&tmp, json))
            .and_then(|()| std::fs::rename(&tmp, &file))
            .with_context(|| format!("cannot write {}", file.display()))?;
    }
    Ok(id)
}

/// Builds `n`'s wheel into an emptied `<wheels>/<slug>/` and returns it with its hash, or
/// `None` if cancelled. `wheels` belongs to one run, so another run cannot replace a wheel this one has
/// yet to install.
pub async fn build_wheel(
    uv: &Uv,
    n: &BuildNode,
    root: &Path,
    wheels: &Path,
    sink: &Sink,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<Wheel>> {
    sink.stage("building");
    let out = wheels.join(slug(&n.id));
    if out.exists() {
        remove_dir(&out).await?;
    }
    std::fs::create_dir_all(&out).with_context(|| format!("cannot create {}", out.display()))?;
    if !run_uv(&build_plan(uv, n, &out), root, sink, cancel).await? {
        return Ok(None);
    }
    let wheels: Vec<PathBuf> = std::fs::read_dir(&out)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "whl"))
        .collect();
    let [wheel] = wheels.as_slice() else {
        bail!(
            "expected one wheel in {}, found {}",
            out.display(),
            wheels.len()
        );
    };
    // Off the runtime thread, as `remove_dir` is: a platform wheel can be hundreds of MB.
    let path = wheel.clone();
    let sha256 = tokio::task::spawn_blocking(move || std::fs::read(path).map(|b| sha256_hex(&b)))
        .await?
        .with_context(|| format!("cannot read {}", wheel.display()))?;
    Ok(Some(Wheel {
        path: wheel.clone(),
        sha256,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::TaskSpec;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    const U: &str = "/opt/uv/bin/uv";
    const V: &str = "/cache/envs/t-1a2b3c4d";
    const W: &str = "/cache/wheels/w/demo-1.0-py3-none-any.whl";
    const O: &str = "/cache/wheels/w";

    fn uv() -> Uv {
        Uv {
            bin: U.into(),
            version: (0, 12, 6),
        }
    }

    fn task(body: &str) -> TaskSpec {
        let dir = TempDir::new().unwrap();
        let toml = format!("[project]\nname = \"demo\"\n[tool.zox.tasks.t]\n{body}\n");
        std::fs::write(dir.path().join("pyproject.toml"), toml).unwrap();
        std::fs::write(dir.path().join("uv.lock"), "").unwrap();
        crate::config::all(dir.path(), &[]).tasks["t"].clone()
    }

    /// Every provisioning call targets the task venv through `UV_PROJECT_ENVIRONMENT`.
    fn plan(body: &str, wheel: Option<&str>) -> Vec<String> {
        let invs = provision_plan(
            &uv(),
            &task(body),
            Path::new(V),
            wheel.map(Path::new),
            "demo",
        );
        for inv in &invs {
            assert_eq!(inv.argv[0], U);
            assert!(
                inv.env
                    .contains(&("UV_PROJECT_ENVIRONMENT".into(), V.into())),
                "{inv:?}"
            );
        }
        invs.iter().map(|i| i.argv[1..].join(" ")).collect()
    }

    #[test]
    fn dev_sync_argv() {
        let argv = |body: &str, defaults: bool| {
            let inv = dev_sync(&uv(), &task(body), defaults, Path::new(V));
            assert_eq!(
                inv.env,
                [("UV_PROJECT_ENVIRONMENT".to_string(), V.to_string())]
            );
            inv.argv
        };
        let body = "package = \"editable\"\nenv_mode = \"frozen\"\npython = \"3.12\"\n\
                    groups = [\"dev\"]\nextras = [\"a\"]";
        assert_eq!(
            argv(body, false),
            [
                U,
                "sync",
                "--frozen",
                "--python",
                "3.12",
                "--no-default-groups",
                "--group",
                "dev",
                "--extra",
                "a"
            ]
        );
        assert_eq!(
            argv("package = \"editable\"", true),
            [U, "sync", "--locked"]
        );
    }

    #[test]
    fn locked_editable() {
        let body =
            "package = \"editable\"\npython = \"3.12\"\ngroups = [\"test\"]\nextras = [\"cpu\"]";
        assert_eq!(
            plan(body, None),
            ["sync --locked --no-default-groups --python 3.12 --group test --extra cpu"]
        );
    }

    #[test]
    fn frozen_none_uses_only_group() {
        let body = "env_mode = \"frozen\"\ngroups = [\"lint\", \"lock\"]";
        assert_eq!(
            plan(body, None),
            ["sync --frozen --only-group lint --only-group lock"]
        );
    }

    #[test]
    fn locked_wheel_syncs_then_installs_wheel() {
        let body = "package = \"wheel\"\ngroups = [\"verify\"]";
        assert_eq!(
            plan(body, Some(W)),
            [
                "sync --locked --no-default-groups --no-install-project --group verify".to_string(),
                format!("pip install --python {V} --no-deps --reinstall-package demo {W}"),
            ]
        );
    }

    #[test]
    fn resolved_lowest_direct_editable() {
        let body = "env_mode = \"resolved\"\nresolution = \"lowest-direct\"\npackage = \"editable\"\n\
                    extras = [\"cpu\"]\ngroups = [\"test\"]\npackages = [\"pytest>=7.3.1\"]";
        assert_eq!(
            plan(body, None),
            [
                format!("venv --quiet --allow-existing {V}"),
                format!(
                    "pip install --python {V} --exact --upgrade --resolution lowest-direct \
                     -r pyproject.toml --extra cpu --group test pytest>=7.3.1 -e ."
                ),
            ]
        );
    }

    #[test]
    fn resolved_wheel() {
        let body = "env_mode = \"resolved\"\npackage = \"wheel\"\npython = \"3.11\"";
        assert_eq!(
            plan(body, Some(W)),
            [
                format!("venv --quiet --allow-existing {V} --python 3.11"),
                format!(
                    "pip install --python {V} --exact --upgrade --resolution highest -r pyproject.toml {W} --reinstall-package demo"
                ),
            ]
        );
    }

    #[test]
    fn resolved_none_packages() {
        let body = "env_mode = \"resolved\"\npackages = [\"ruff\"]";
        assert_eq!(
            plan(body, None),
            [
                format!("venv --quiet --allow-existing {V}"),
                format!("pip install --python {V} --exact --upgrade --resolution highest ruff")
            ]
        );
    }

    #[test]
    fn empty_env_is_recreated_in_every_mode() {
        for mode in ["locked", "frozen", "resolved"] {
            let body = format!("env_mode = \"{mode}\"\npython = \"3.13\"");
            assert_eq!(
                plan(&body, None),
                [format!("venv --quiet --clear {V} --python 3.13")],
                "{mode}"
            );
        }
    }

    #[test]
    fn build_plan_args() {
        let node = |python: Option<&str>| BuildNode {
            id: "b".into(),
            python: python.map(Into::into),
            depends_on: vec![],
            sdist: false,
        };
        let inv = build_plan(&uv(), &node(Some("3.12")), Path::new(O));
        assert_eq!(
            inv.argv,
            [U, "build", "--wheel", "--python", "3.12", "--out-dir", O]
        );
        let inv = build_plan(&uv(), &node(None), Path::new(O));
        assert_eq!(inv.argv, [U, "build", "--wheel", "--out-dir", O]);
        // From the sdist: plain `uv build` makes the sdist, then the wheel from it.
        let sdist = BuildNode {
            sdist: true,
            ..node(Some("3.12"))
        };
        let inv = build_plan(&uv(), &sdist, Path::new(O));
        assert_eq!(inv.argv, [U, "build", "--python", "3.12", "--out-dir", O]);
    }

    #[test]
    fn parse_version_examples() {
        assert_eq!(
            parse_version("uv 0.12.6 (x86_64-unknown-linux-gnu)\n"),
            Some((0, 12, 6))
        );
        assert_eq!(parse_version("uv 0.7.0"), Some((0, 7, 0)));
        assert_eq!(
            parse_version("uv 1.2.3 (Homebrew 2026-01-01)"),
            Some((1, 2, 3))
        );
        assert_eq!(parse_version("ruff 0.7.0"), None);
        assert_eq!(parse_version("uv 0.7"), None);
        assert_eq!(parse_version(""), None);
    }

    #[cfg(unix)]
    fn fake_uv(dir: &TempDir, version: &str) -> PathBuf {
        fake_uv_at(&dir.path().join("uv"), version)
    }

    #[cfg(unix)]
    fn fake_uv_at(bin: &Path, version: &str) -> PathBuf {
        std::fs::write(bin, format!("#!/bin/sh\necho 'uv {version} (fake)'\n")).unwrap();
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A test thread forking right now can hold a copy of our write fd until it execs, so
        // running a fresh script may briefly fail with ETXTBSY. Wait until it runs once.
        for _ in 0..200 {
            match std::process::Command::new(bin).output() {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                _ => break,
            }
        }
        bin.to_path_buf()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_old_uv() {
        let dir = TempDir::new().unwrap();
        let e = format!(
            "{:#}",
            probe(fake_uv(&dir, "0.7.20"), watch::channel(Stop::Run).1)
                .await
                .unwrap_err()
        );
        assert!(
            e.contains("0.7.20") && e.contains("0.8.0") && e.contains(INSTALL_URL),
            "{e}"
        );
        let uv = probe(fake_uv(&dir, "0.8.0"), watch::channel(Stop::Run).1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(uv.version, (0, 8, 0));
    }

    #[tokio::test]
    async fn missing_uv_errors_with_install_url() {
        let e = format!(
            "{:#}",
            probe("/nonexistent/uv".into(), watch::channel(Stop::Run).1)
                .await
                .unwrap_err()
        );
        assert!(
            e.contains("/nonexistent/uv") && e.contains(INSTALL_URL),
            "{e}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolves_relative_bin_against_cwd() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(sub.join("bin")).unwrap();
        let uv = fake_uv_at(&sub.join("bin/uv"), "0.8.0");
        assert_eq!(which(Path::new("bin/uv"), None, &sub), Some(uv.clone()));
        assert_eq!(
            which(Path::new("./bin/uv"), None, &sub).map(|p| p.is_absolute()),
            Some(true)
        );
        assert_eq!(which(&uv, None, Path::new("/elsewhere")), Some(uv));
    }

    #[cfg(unix)]
    #[test]
    fn resolves_bare_name_on_path() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(sub.join("bin")).unwrap();
        std::fs::create_dir_all(sub.join("noexec")).unwrap();
        std::fs::write(sub.join("noexec/uv"), "").unwrap();
        let uv = fake_uv_at(&sub.join("bin/uv"), "0.8.0");
        let path = std::ffi::OsString::from("/nonexistent:noexec:bin");
        assert_eq!(which(Path::new("uv"), Some(&path), &sub), Some(uv));
        assert_eq!(
            which(
                Path::new("uv"),
                Some(std::ffi::OsStr::new("/nonexistent")),
                &sub
            ),
            None
        );
        assert_eq!(which(Path::new("uv"), None, &sub), None);
    }
}

#[cfg(test)]
mod provision_tests {
    use super::*;
    use crate::ir::{EnvMode, ResolutionStrategy};
    use crate::output::Printer;
    use crate::proc::Sink;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::sync::watch;

    /// `p` as a `file:` URL, as uv records it: `file:///C:/x` on Windows.
    fn file_url(p: &Path) -> String {
        match cfg!(windows) {
            true => format!("file:///{}", p.display().to_string().replace('\\', "/")),
            false => format!("file://{}", p.display()),
        }
    }

    const PYPROJECT: &str = r#"[project]
name = "demo"
version = "1.0"
requires-python = ">=3.10"

[dependency-groups]
t = ["iniconfig"]

[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"
"#;

    /// A temp project with `tasks` appended as `[tool.zox.tasks.*]` TOML. Its `.python-version`
    /// pins the Python uv picks while `python` stays unset: uv prefers a managed Python once one
    /// is installed, so a test that installs one would otherwise switch the others' venvs midway.
    fn project(tasks: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src/demo")).unwrap();
        std::fs::write(dir.path().join("src/demo/__init__.py"), "").unwrap();
        std::fs::write(dir.path().join(".python-version"), "3.12\n").unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            format!("{PYPROJECT}\n{tasks}"),
        )
        .unwrap();
        dir
    }

    fn task(dir: &TempDir, id: &str) -> TaskSpec {
        crate::config::all(dir.path(), &[]).tasks[id].clone()
    }

    fn sink(dir: &TempDir) -> Sink {
        let log = std::fs::File::create(dir.path().join("zox-test.log")).unwrap();
        Sink {
            id: "t".into(),
            log: Arc::new(Mutex::new(log)),
            printer: Arc::new(Printer::new(&["t".into()], false)),
            log_error: Default::default(),
            whole_from: Default::default(),
        }
    }

    fn go() -> watch::Receiver<Stop> {
        watch::channel(Stop::Run).1
    }

    /// The cache entry the tests provision into: inside the temp project, so it goes with it.
    fn cache(dir: &TempDir) -> PathBuf {
        dir.path().join("zox-cache")
    }

    fn manifest(dir: &TempDir, id: &str) -> Manifest {
        let file = venv_dir(&cache(dir), id).join("zox-manifest.json");
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    #[test]
    fn gitignore_written_once() {
        let dir = TempDir::new().unwrap();
        let zox = ensure_zox_dir(dir.path()).unwrap();
        assert_eq!(zox, dir.path().join(".zox"));
        assert_eq!(
            std::fs::read_to_string(zox.join(".gitignore")).unwrap(),
            "*\n"
        );
        std::fs::write(zox.join(".gitignore"), "custom\n").unwrap();
        ensure_zox_dir(dir.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(zox.join(".gitignore")).unwrap(),
            "custom\n"
        );
    }

    #[test]
    fn uv_env_scrubs_host_choices() {
        let host: BTreeMap<String, String> = [
            ("UV_LOCKED", "1"),
            ("UV_FROZEN", "1"),
            ("UV_PYTHON", "3.9"),
            ("UV_NO_GROUP", "test"),
            ("UV_PROJECT", "/elsewhere"),
            ("VIRTUAL_ENV", "/p/.venv"),
            ("UV_CACHE_DIR", "/c"),
            ("HOME", "/h"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        let env = uv_env(host, &[("UV_PROJECT_ENVIRONMENT".into(), "/v".into())]);
        assert_eq!(
            env.keys().collect::<Vec<_>>(),
            ["HOME", "UV_CACHE_DIR", "UV_PROJECT_ENVIRONMENT"]
        );
    }

    #[test]
    fn recreates_when_python_request_or_interpreter_changes() {
        let dir = project(
            "[tool.zox.tasks.r]\nenv_mode = \"resolved\"\npython = \"3.12\"\npackages = [\"x\"]\n",
        );
        let t = task(&dir, "r");
        let mut m = Manifest {
            request: Request::of(&t),
            interpreter: Interpreter {
                home: dir.path().into(),
                implementation: "CPython".into(),
                version: "3.12.1".into(),
            },
            uv_version: "0.12.6".into(),
            inventory: vec![],
            wheel_sha256: None,
        };
        assert!(must_recreate(None, &t));
        assert!(!must_recreate(Some(&m), &t));
        m.request.python = Some("3.11".into());
        assert!(must_recreate(Some(&m), &t));
        m.request.python = Some("3.12".into());
        m.interpreter.home = dir.path().join("gone");
        assert!(must_recreate(Some(&m), &t));
    }

    #[tokio::test]
    async fn resolved_provision_installs_group() {
        let dir = project("[tool.zox.tasks.r]\nenv_mode = \"resolved\"\ngroups = [\"t\"]\n");
        let uv = discover(go()).await.unwrap().unwrap();
        let t = task(&dir, "r");
        let id = provision(&uv, &t, dir.path(), &cache(&dir), None, &sink(&dir), go())
            .await
            .unwrap()
            .unwrap();
        let m = manifest(&dir, "r");
        assert!(
            m.inventory.iter().any(|l| l.starts_with("iniconfig==")),
            "{:?}",
            m.inventory
        );
        assert_eq!(m.interpreter.implementation.to_lowercase(), "cpython");
        assert_eq!(id, env_id(&m));
        let again = provision(&uv, &t, dir.path(), &cache(&dir), None, &sink(&dir), go())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again, id);
    }

    #[tokio::test]
    async fn lowest_direct_downgrades_existing() {
        let dir = project(
            "[tool.zox.tasks.r]\nenv_mode = \"resolved\"\npackages = [\"iniconfig>=1.0\"]\n",
        );
        let uv = discover(go()).await.unwrap().unwrap();
        let mut t = task(&dir, "r");
        provision(&uv, &t, dir.path(), &cache(&dir), None, &sink(&dir), go())
            .await
            .unwrap()
            .unwrap();
        assert!(
            !manifest(&dir, "r")
                .inventory
                .contains(&"iniconfig==1.0.0".to_string())
        );
        t.env_spec.mode = EnvMode::Resolved {
            resolution: ResolutionStrategy::LowestDirect,
        };
        provision(&uv, &t, dir.path(), &cache(&dir), None, &sink(&dir), go())
            .await
            .unwrap()
            .unwrap();
        assert!(
            manifest(&dir, "r")
                .inventory
                .contains(&"iniconfig==1.0.0".to_string())
        );
    }

    #[tokio::test]
    async fn frozen_provision_installs_only_the_group() {
        let dir = project("[tool.zox.tasks.f]\nenv_mode = \"frozen\"\ngroups = [\"t\"]\n");
        let uv = discover(go()).await.unwrap().unwrap();
        let status = std::process::Command::new(&uv.bin)
            .args(["lock", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        provision(
            &uv,
            &task(&dir, "f"),
            dir.path(),
            &cache(&dir),
            None,
            &sink(&dir),
            go(),
        )
        .await
        .unwrap()
        .unwrap();
        let inventory = manifest(&dir, "f").inventory;
        assert!(
            inventory.iter().any(|l| l.starts_with("iniconfig==")),
            "{inventory:?}"
        );
        assert!(
            !inventory.iter().any(|l| l.contains("demo")),
            "{inventory:?}"
        );
    }

    #[tokio::test]
    async fn build_wheel_leaves_one_wheel() {
        let dir = project("");
        let uv = discover(go()).await.unwrap().unwrap();
        let node = BuildNode {
            id: "zox-wheel".into(),
            python: None,
            depends_on: vec![],
            sdist: false,
        };
        let first = build_wheel(
            &uv,
            &node,
            dir.path(),
            &cache(&dir).join("wheels"),
            &sink(&dir),
            go(),
        )
        .await
        .unwrap()
        .unwrap();
        let out = first.path.parent().unwrap().to_path_buf();
        std::fs::write(out.join("stale-0.0-py3-none-any.whl"), "").unwrap();
        let second = build_wheel(
            &uv,
            &node,
            dir.path(),
            &cache(&dir).join("wheels"),
            &sink(&dir),
            go(),
        )
        .await
        .unwrap()
        .unwrap();
        let wheels: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "whl"))
            .collect();
        assert_eq!(wheels, std::slice::from_ref(&second.path));
        assert!(
            second
                .path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("demo-1.0-")
        );
    }

    #[tokio::test]
    async fn wheel_provision_records_wheel_sha() {
        let dir = project(
            "[tool.zox.tasks.w]\nenv_mode = \"resolved\"\npackage = \"wheel\"\ngroups = [\"t\"]\n",
        );
        let uv = discover(go()).await.unwrap().unwrap();
        let node = BuildNode {
            id: "zox-wheel".into(),
            python: None,
            depends_on: vec![],
            sdist: false,
        };
        let wheel = build_wheel(
            &uv,
            &node,
            dir.path(),
            &cache(&dir).join("wheels"),
            &sink(&dir),
            go(),
        )
        .await
        .unwrap()
        .unwrap();
        provision(
            &uv,
            &task(&dir, "w"),
            dir.path(),
            &cache(&dir),
            Some(&wheel),
            &sink(&dir),
            go(),
        )
        .await
        .unwrap()
        .unwrap();
        let m = manifest(&dir, "w");
        let url = format!("\"url\":\"{}\"", file_url(&wheel.path));
        let line = m
            .inventory
            .iter()
            .find(|l| l.starts_with("demo==1.0 "))
            .unwrap();
        assert!(line.contains(&url), "{line}");
        let sha = sha256_hex(&std::fs::read(&wheel.path).unwrap());
        assert_eq!(m.wheel_sha256, Some(sha));
    }

    #[tokio::test]
    async fn cancelled_provision_returns_none() {
        let dir = project("[tool.zox.tasks.r]\nenv_mode = \"resolved\"\ngroups = [\"t\"]\n");
        let (_tx, cancelled) = watch::channel(Stop::Cancel);
        let t = task(&dir, "r");
        let uv = discover(go()).await.unwrap().unwrap();
        assert_eq!(
            provision(
                &uv,
                &t,
                dir.path(),
                &cache(&dir),
                None,
                &sink(&dir),
                cancelled
            )
            .await
            .unwrap(),
            None
        );
    }

    #[test]
    fn same_python_ignores_patch_only() {
        let at = |implementation: &str, version: &str| Interpreter {
            home: "/py".into(),
            implementation: implementation.into(),
            version: version.into(),
        };
        assert!(same_python(
            &at("CPython", "3.12"),
            &at("CPython", "3.12.4")
        ));
        assert!(same_python(
            &at("CPython", "3.12.3"),
            &at("CPython", "3.12.4")
        ));
        assert!(!same_python(&at("CPython", "3.12"), &at("CPython", "3.14")));
        assert!(!same_python(&at("CPython", "3.12"), &at("PyPy", "3.12")));
    }

    #[tokio::test]
    async fn implicit_python_change_recreates() {
        // python unset: .python-version picks the interpreter, and `uv venv --allow-existing`
        // alone would switch it in place and keep the old venv's scripts.
        let dir = project("[tool.zox.tasks.r]\nenv_mode = \"resolved\"\ngroups = [\"t\"]\n");
        let uv = discover(go()).await.unwrap().unwrap();
        let t = task(&dir, "r");
        let venv = venv_dir(&cache(&dir), "r");
        std::fs::write(dir.path().join(".python-version"), "3.12\n").unwrap();
        provision(&uv, &t, dir.path(), &cache(&dir), None, &sink(&dir), go())
            .await
            .unwrap()
            .unwrap();
        assert!(manifest(&dir, "r").interpreter.version.starts_with("3.12"));
        std::fs::write(
            venv.join(crate::sys::VENV_BIN).join("oldtool"),
            "#!/bin/sh\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(".python-version"), "3.14\n").unwrap();
        provision(&uv, &t, dir.path(), &cache(&dir), None, &sink(&dir), go())
            .await
            .unwrap()
            .unwrap();
        assert!(manifest(&dir, "r").interpreter.version.starts_with("3.14"));
        assert!(
            !venv.join(crate::sys::VENV_BIN).join("oldtool").exists(),
            "scripts from the 3.12 venv survived"
        );
    }

    #[tokio::test]
    async fn same_version_from_another_source_changes_env_id() {
        let dir = project("[tool.zox.tasks.r]\nenv_mode = \"resolved\"\npackages = [\"dep\"]\n");
        // Two different projects that both build dep==1.0.
        let deps: Vec<PathBuf> = ["a", "b"]
            .iter()
            .map(|which| {
                let d = dir.path().join(which);
                std::fs::create_dir_all(d.join("src/dep")).unwrap();
                std::fs::write(d.join("src/dep/__init__.py"), format!("WHICH = {which:?}\n")).unwrap();
                let pyproject = "[project]\nname = \"dep\"\nversion = \"1.0\"\n\
                                 [build-system]\nrequires = [\"hatchling\"]\nbuild-backend = \"hatchling.build\"\n";
                std::fs::write(d.join("pyproject.toml"), pyproject).unwrap();
                d
            })
            .collect();
        let uv = discover(go()).await.unwrap().unwrap();
        let mut t = task(&dir, "r");
        let mut ids = Vec::new();
        for dep in &deps {
            t.env_spec.packages = vec![format!("dep @ {}", file_url(dep))];
            ids.push(
                provision(&uv, &t, dir.path(), &cache(&dir), None, &sink(&dir), go())
                    .await
                    .unwrap()
                    .unwrap(),
            );
            let inventory = manifest(&dir, "r").inventory;
            let line = inventory
                .iter()
                .find(|l| l.starts_with("dep==1.0"))
                .unwrap();
            assert!(line.contains(&file_url(dep)), "{line}");
        }
        assert_ne!(
            ids[0], ids[1],
            "switching dep==1.0 to another source must change the env ID"
        );
    }

    #[tokio::test]
    async fn editable_install_is_marked_in_inventory() {
        let dir = project("[tool.zox.tasks.e]\nenv_mode = \"resolved\"\npackage = \"editable\"\n");
        let uv = discover(go()).await.unwrap().unwrap();
        provision(
            &uv,
            &task(&dir, "e"),
            dir.path(),
            &cache(&dir),
            None,
            &sink(&dir),
            go(),
        )
        .await
        .unwrap()
        .unwrap();
        let inventory = manifest(&dir, "e").inventory;
        let line = inventory
            .iter()
            .find(|l| l.starts_with("demo==1.0"))
            .unwrap();
        assert!(line.contains("\"editable\":true"), "{line}");
    }

    #[tokio::test]
    async fn removing_a_large_venv_does_not_stall_the_runtime() {
        let dir = TempDir::new().unwrap();
        let big = dir.path().join("venv");
        for i in 0..200 {
            let sub = big.join(i.to_string());
            std::fs::create_dir_all(&sub).unwrap();
            for j in 0..100 {
                std::fs::write(sub.join(j.to_string()), "").unwrap();
            }
        }
        // A ticker on the same (current-thread) runtime records its longest gap between ticks:
        // the time the runtime, and with it every other task's output and Ctrl+C, was stalled.
        let worst = Arc::new(Mutex::new(Duration::ZERO));
        let ticker = tokio::spawn({
            let worst = worst.clone();
            async move {
                let mut last = std::time::Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    let mut w = worst.lock().unwrap();
                    *w = (*w).max(last.elapsed());
                    last = std::time::Instant::now();
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let start = std::time::Instant::now();
        remove_dir(&big).await.unwrap();
        let took = start.elapsed();
        tokio::time::sleep(Duration::from_millis(20)).await;
        ticker.abort();
        assert!(!big.exists());
        assert!(
            took > Duration::from_millis(40),
            "too fast to measure: {took:?}"
        );
        let worst = *worst.lock().unwrap();
        assert!(worst * 4 < took, "runtime stalled {worst:?} of {took:?}");
    }
}
