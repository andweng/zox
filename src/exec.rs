//! `zox run`: dispatches the plan through the scheduler, provisions each task's
//! venv under the provisioning lock, runs its commands in the command environment, and writes one log
//! per node plus the run's reports.

use crate::ir::{
    BuildNode, CommandSpec, PackageMode, Runtime, TaskGraph, TaskSpec, slug, topo_order,
};
use crate::output::{Printer, color};
use crate::proc::{self, Exit, Proc, Sink, Stop, host_env};
use crate::sched::{Outcome, RunStop, Scheduler};
use crate::sys::{self, CtrlZ, Signals, StopCause};
use crate::tui::{Finish, Recap, Summary};
use crate::uv::{self, Uv};
use crate::{report, template, term};
use anyhow::Context;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::task::JoinSet;

pub struct RunOpts {
    pub pool: usize,
    /// The most nodes running at once (`--parallel`).
    pub limit: usize,
    pub fail_fast: bool,
    /// Draw the live block, in place of the plain stream.
    pub live: bool,
    /// Output lines under each running node in the live block (`--tail`).
    pub tail: usize,
    /// The project's cache entry (`cache::entry`), which holds its envs, temp dirs and wheels.
    pub cache: PathBuf,
    /// Where a GitHub job wants the run's table (`report::table`).
    pub step_summary: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct TaskReport {
    pub id: String,
    /// The task's runtime; `python` for a build.
    pub runtime: Runtime,
    pub outcome: Outcome,
    pub seconds: f64,
    /// The exit code of the last command, or of the `uv` call that failed (127 if the program
    /// was not found); `None` if it was killed by a signal or cancelled, or nothing ran.
    pub exit_code: Option<i32>,
    pub env_id: Option<String>,
    /// Time in `uv` provisioning the task's venv, after any lock waits; `None` for a build node, or
    /// when provisioning did not finish.
    pub provision_seconds: Option<f64>,
    /// Each command that ran, in order: `seconds` minus these and `provision_seconds` is time in
    /// lock waits and in `zox` itself.
    pub command_seconds: Vec<f64>,
    pub log: PathBuf,
    /// The prerequisite that did not pass, for a blocked task.
    pub blocked_by: Option<String>,
    /// Why the task's log is incomplete: its first failed write.
    pub log_error: Option<String>,
    /// `Sink::whole_from`.
    #[serde(skip)]
    pub whole_from: u64,
}

/// A stop signal that ended the run before anything ran: `main` ends by it.
#[derive(Debug)]
pub struct Interrupted(pub StopCause);

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "stopped by {}", self.0.label())
    }
}

impl std::error::Error for Interrupted {}

/// The version of `report.json`, raised when its fields change.
pub const REPORT_VERSION: u32 = 2;

#[derive(Serialize)]
pub struct Report {
    pub version: u32,
    pub run_id: String,
    /// The run's wall-clock time, up to its report.
    pub seconds: f64,
    /// What stopped the run early, if anything: the first fail-fast failure or stop signal.
    pub stop: Option<RunStop>,
    /// Every node of the plan, builds included, in plan order.
    pub tasks: Vec<TaskReport>,
    /// The first stop signal received, if one stopped the run: `main` ends by it.
    #[serde(skip)]
    pub signal: Option<StopCause>,
}

/// What a node that ran reports back.
#[derive(Default)]
struct Ran {
    outcome: Option<Outcome>,
    seconds: f64,
    exit_code: Option<i32>,
    env_id: Option<String>,
    provision_seconds: Option<f64>,
    command_seconds: Vec<f64>,
    wheel: Option<uv::Wheel>,
    /// Why it failed, for its row: `exit 3`, `error`, `log write failed`.
    why: Option<String>,
    /// The programs its environment lacked, and the ones from `PATH` it ran instead.
    outside: Vec<(String, PathBuf)>,
}

impl Ran {
    fn of(outcome: Outcome) -> Ran {
        Ran {
            outcome: Some(outcome),
            ..Ran::default()
        }
    }
}

/// What every node of one run shares.
struct Shared {
    /// Found only when the plan has a Python task or a build.
    uv: Option<Uv>,
    root: PathBuf,
    /// This run's side of the source-tree lock: a wheel build takes it alone, provisioning
    /// shares it.
    tree: Arc<tokio::sync::RwLock<()>>,
    /// `.zox/tree.lock`, held exclusively while any step of this run holds `tree`: runs may use
    /// different uv caches, which do not coordinate their builds, so runs take turns.
    tree_file: tokio::sync::Mutex<Weak<std::fs::File>>,
    /// Whether uv's cache persists, asked once (`caches`).
    uv_caches: tokio::sync::OnceCell<bool>,
    /// Builds dispatched that have not yet taken their turn at `tree` (or stopped): provisioning
    /// waits for none to be left before it queues.
    queued: Arc<watch::Sender<usize>>,
    /// The project's cache entry.
    cache: PathBuf,
    /// `<cache>/wheels/<run_id>`: this run's wheels, which no other run touches.
    wheels: PathBuf,
    /// Whether zox's output is colored, so tools are asked for color too.
    color: bool,
}

impl Shared {
    fn uv(&self) -> &Uv {
        self.uv
            .as_ref()
            .expect("uv is found for every Python task and build")
    }
}

/// A build counted in `Shared::queued` until this is dropped: once it holds its turn at `tree`.
struct Queued(Arc<watch::Sender<usize>>);

impl Queued {
    fn new(queued: &Arc<watch::Sender<usize>>) -> Queued {
        queued.send_modify(|n| *n += 1);
        Queued(queued.clone())
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// Holding the source-tree lock: this step's turn within the run, and the run's hold on
/// the lock file, released when its last step lets go.
type Tree = (Box<dyn Send>, Arc<std::fs::File>);

/// The source-tree lock, or `None` if cancelled while waiting. Anything that may run the
/// project's build backend holds it. Within a run, a wheel build takes it `exclusive`ly, since
/// concurrent `uv build`s of one tree race on its build outputs, and provisioning shares it,
/// since uv serializes the editable builds it runs through its cache. Between runs it is always
/// exclusive: their caches may differ. This run's own steps queue silently; waiting on another
/// zox process is announced.
async fn tree(
    run: &Shared,
    exclusive: bool,
    sink: &Sink,
    mut cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<Tree>> {
    let turn = async {
        let mine: Box<dyn Send> = match exclusive {
            true => Box::new(run.tree.clone().write_owned().await),
            false => Box::new(run.tree.clone().read_owned().await),
        };
        mine
    };
    let (mine, mut slot) = tokio::select! {
        both = async { (turn.await, run.tree_file.lock().await) } => both,
        Ok(_) = cancel.wait_for(|s| *s > Stop::Run) => return Ok(None),
    };
    if let Some(file) = slot.upgrade() {
        return Ok(Some((mine, file)));
    }
    let why = "using this project's source tree";
    let Some(file) = hold(&run.root, "tree.lock", true, why, sink, cancel).await? else {
        return Ok(None);
    };
    let file = Arc::new(file);
    *slot = Arc::downgrade(&file);
    Ok(Some((mine, file)))
}

/// Whether uv's cache persists, asked once per run; `None` if cancelled first. A probe
/// that fails cannot prove sharing safe, so it counts as no; the tasks' own uv calls then report
/// what is wrong with uv.
async fn caches(run: &Shared, sink: &Sink, cancel: watch::Receiver<Stop>) -> Option<bool> {
    let ask = || async {
        let one_at_a_time = "so tasks that install this project are provisioned one at a time";
        match uv::cache_persists(run.uv(), &run.root, cancel.clone()).await {
            Ok(Some(persists)) => {
                if !persists {
                    sink.printer
                        .note(&format!("zox: uv's cache is off, {one_at_a_time}"));
                }
                Ok(persists)
            }
            Ok(None) => Err(()),
            Err(e) => {
                let why =
                    format!("zox: cannot tell whether uv's cache is on ({e:#}), {one_at_a_time}");
                sink.printer.note(&why);
                Ok(false)
            }
        }
    };
    run.uv_caches.get_or_try_init(ask).await.ok().copied()
}

/// Locks `<root>/.zox/<name>`, `exclusive`ly or shared, or returns `None` if cancelled while
/// waiting. Waiting on another zox process is announced in the task's log and on the terminal:
/// it can take minutes.
async fn hold(
    root: &Path,
    name: &str,
    exclusive: bool,
    waiting_for: &str,
    sink: &Sink,
    mut cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<std::fs::File>> {
    let (path, file) = uv::lock_file(root, name)?;
    let now = match exclusive {
        true => file.try_lock(),
        false => file.try_lock_shared(),
    };
    match now {
        Ok(()) => return Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => {
            sink.stage("waiting for lock (another zox)");
            let cwd = std::env::current_dir().unwrap_or_default();
            sink.line(&format!(
                "waiting for another zox {waiting_for} ({})",
                as_shown(&path, root, &cwd)
            ));
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("cannot lock {}", path.display()));
        }
    }
    let wait = tokio::task::spawn_blocking(move || {
        match exclusive {
            true => file.lock(),
            false => file.lock_shared(),
        }
        .map(|()| file)
    });
    tokio::select! {
        file = wait => Ok(Some(file?.with_context(|| format!("cannot lock {}", path.display()))?)),
        Ok(_) = cancel.wait_for(|s| *s > Stop::Run) => Ok(None),
    }
}

async fn build(
    run: &Shared,
    n: &BuildNode,
    queued: Option<Queued>,
    sink: &Sink,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Ran> {
    let tree = tree(run, true, sink, cancel.clone()).await?;
    drop(queued);
    let Some(_tree) = tree else {
        return Ok(Ran::of(Outcome::Cancelled));
    };
    Ok(
        match uv::build_wheel(run.uv(), n, &run.root, &run.wheels, sink, cancel).await? {
            Some(wheel) => Ran {
                wheel: Some(wheel),
                ..Ran::of(Outcome::Passed)
            },
            None => Ran::of(Outcome::Cancelled),
        },
    )
}

fn utf8(p: &Path) -> anyhow::Result<String> {
    p.to_str()
        .map(String::from)
        .with_context(|| format!("{} is not UTF-8", p.display()))
}

/// What a task's commands run in: a venv, or the host as it is.
#[derive(Clone, Copy)]
pub(crate) enum Activation<'a> {
    Venv(&'a Path),
    Host,
}

/// The command environment: host, task `env`, command `env`, the color requests when zox
/// colors, the terminal's `columns`, then the activation.
pub(crate) fn command_env(
    t: &TaskSpec,
    cmd: &CommandSpec,
    cpus: usize,
    act: Activation,
    tmp: Option<&str>,
    color: bool,
    columns: Option<usize>,
) -> anyhow::Result<BTreeMap<String, String>> {
    let wheel = t.package.builds();
    let mut env = host_env();
    if wheel {
        // Back below if the task or command `env` sets it.
        env.remove("PYTHONPATH");
    }
    for (k, v) in t.env.iter().chain(&cmd.env) {
        env.insert(
            sys::env_name(k).into_owned(),
            template::dispatch(v, cpus, tmp)?,
        );
    }
    if cfg!(windows) {
        // Python writes to a pipe in the ANSI code page otherwise, which can't spell `✓`.
        env.entry("PYTHONIOENCODING".into())
            .or_insert_with(|| "utf-8".into());
    }
    if color {
        for k in ["FORCE_COLOR", "CLICOLOR_FORCE", "PY_COLORS"] {
            env.entry(k.into()).or_insert_with(|| "1".into());
        }
    }
    if let Some(c) = columns {
        env.entry("COLUMNS".into()).or_insert_with(|| c.to_string());
    }
    match act {
        Activation::Venv(venv) => {
            let bin = utf8(&venv.join(sys::VENV_BIN))?;
            let path = match env.get("PATH") {
                Some(p) if !p.is_empty() => format!("{bin}{}{p}", sys::PATH_SEPARATOR),
                _ => bin,
            };
            env.insert("PATH".into(), path);
            env.insert("VIRTUAL_ENV".into(), utf8(venv)?);
            env.insert("UV_PROJECT_ENVIRONMENT".into(), utf8(venv)?);
        }
        Activation::Host => {}
    }
    if let Some(tmp) = tmp {
        env.insert("ZOX_TMPDIR".into(), tmp.into());
    }
    Ok(env)
}

async fn task(
    run: &Shared,
    t: &TaskSpec,
    wheel: Option<&uv::Wheel>,
    cpus: usize,
    sink: &Sink,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Ran> {
    let root = run.root.as_path();
    // Another zox running this task shares its venv and temp dir: take turns, until the last
    // command is done. Taken before the provisioning lock, and released after it.
    let name = format!("locks/{}.lock", slug(&t.id));
    let why = "running this task";
    let Some(_task) = hold(root, &name, true, why, sink, cancel.clone()).await? else {
        return Ok(Ran::of(Outcome::Cancelled));
    };
    let venv = uv::venv_dir(&run.cache, &t.id);
    let (env_id, provision_seconds, act) = match t.runtime {
        Runtime::Python => match python_env(run, t, wheel, sink, cancel.clone()).await? {
            Some((id, seconds)) => (Some(id), Some(seconds), Activation::Venv(&venv)),
            None => return Ok(Ran::of(Outcome::Cancelled)),
        },
        Runtime::Host => (None, None, Activation::Host),
    };
    let tmp = run.cache.join("tmp").join(slug(&t.id));
    std::fs::create_dir_all(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    let tmp = utf8(&tmp)?;
    let mut ran = Ran {
        env_id,
        provision_seconds,
        ..Ran::of(Outcome::Passed)
    };
    let n = t.commands.len();
    for (k, cmd) in t.commands.iter().enumerate() {
        let argv = cmd
            .argv
            .iter()
            .map(|a| template::dispatch(a, cpus, Some(&tmp)))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let cwd = match cmd.cwd.as_ref().or(t.cwd.as_ref()) {
            Some(dir) => root.join(dir),
            None => root.to_path_buf(),
        };
        let p = Proc {
            // Read as each command starts, so it follows a resize. An interactive command has the
            // terminal itself.
            env: command_env(
                t,
                cmd,
                cpus,
                act,
                Some(&tmp),
                run.color,
                match t.interactive {
                    true => None,
                    false => sink.printer.columns(),
                },
            )?,
            argv,
            shown_as: None,
            cwd,
            interactive: t.interactive,
        };
        if let Some(found) = outside(t, &p, act)
            && !ran.outside.iter().any(|(name, _)| *name == p.argv[0])
        {
            sink.line(&format!(
                "warning: {} isn't in the task's environment; running {}",
                p.argv[0],
                found.display()
            ));
            ran.outside.push((p.argv[0].clone(), found));
        }
        sink.stage(&match n {
            1 => format!("running {}", p.argv[0]),
            _ => format!("running {} ({}/{n})", p.argv[0], k + 1),
        });
        let started = Instant::now();
        let exit = proc::run(&p, sink, cancel.clone()).await;
        ran.command_seconds.push(started.elapsed().as_secs_f64());
        ran.exit_code = exit.code();
        match exit {
            Exit::Code(c) if cmd.success_codes.contains(&c) => {}
            Exit::Cancelled => {
                ran.outcome = Some(Outcome::Cancelled);
                return Ok(ran);
            }
            _ if cmd.allow_failure => sink.line(&format!(
                "warning: {} failed ({}) (allowed)",
                p.argv[0], exit
            )),
            _ => {
                sink.line(&format!("{} failed ({})", p.argv[0], exit));
                ran.outcome = Some(Outcome::Failed);
                ran.why = Some(detail(exit));
                return Ok(ran);
            }
        }
    }
    Ok(ran)
}

/// The program from the rest of `PATH` that `p` runs because the task's venv lacks it. Not one
/// the task names by its path or lists in `external`, nor uv, which every Python task has at hand.
fn outside(t: &TaskSpec, p: &Proc, act: Activation) -> Option<PathBuf> {
    let Activation::Venv(venv) = act else {
        return None;
    };
    let name = Path::new(&p.argv[0]);
    if name.components().count() > 1
        || matches!(p.argv[0].as_str(), "uv" | "uvx")
        || t.external.contains(&p.argv[0])
    {
        return None;
    }
    let path = p.env.get("PATH").map(std::ffi::OsStr::new);
    proc::which(name, path, &p.cwd).filter(|found| !found.starts_with(venv))
}

/// Provisions a Python task's venv, under the source-tree lock, after the builds dispatched with
/// it: its `env_id` and the seconds uv took, or `None` if cancelled.
async fn python_env(
    run: &Shared,
    t: &TaskSpec,
    wheel: Option<&uv::Wheel>,
    sink: &Sink,
    mut cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<(String, f64)>> {
    let alone = match t.package {
        PackageMode::None => false,
        _ => match caches(run, sink, cancel.clone()).await {
            Some(persists) => !persists,
            None => return Ok(None),
        },
    };
    // A build dispatched with this task goes first: the task that installs its wheel can then
    // provision alongside this one, instead of after every task that was ready with it.
    let mut builds = run.queued.subscribe();
    tokio::select! {
        _ = builds.wait_for(|n| *n == 0) => {}
        Ok(_) = cancel.wait_for(|s| *s > Stop::Run) => return Ok(None),
    }
    let Some(_tree) = tree(run, alone, sink, cancel.clone()).await? else {
        return Ok(None);
    };
    let provisioning = Instant::now();
    let provisioned = uv::provision(run.uv(), t, &run.root, &run.cache, wheel, sink, cancel);
    Ok(provisioned
        .await?
        .map(|id| (id, provisioning.elapsed().as_secs_f64())))
}

/// A failed command's or `uv` call's detail on its row: `exit 3`, `signal 9`.
fn detail(exit: Exit) -> String {
    match exit {
        Exit::Code(c) => format!("exit {}", proc::code_text(c)),
        Exit::Signal(s) => format!("signal {s}"),
        e => e.to_string(),
    }
}

/// `p` as shown: relative to the current directory when under it or the project `root`.
fn as_shown(p: &Path, root: &Path, cwd: &Path) -> String {
    if let Ok(relative) = p.strip_prefix(cwd) {
        return relative.display().to_string();
    }
    if let Ok(subdir) = cwd.strip_prefix(root)
        && let Ok(relative) = p.strip_prefix(root)
    {
        let mut up: PathBuf = subdir.components().map(|_| "..").collect();
        up.push(relative);
        return up.display().to_string();
    }
    p.display().to_string()
}

/// Runs the selected plan `g` to completion, a stop signal, or (with `fail_fast`) its first
/// failure. The first signal cancels with a grace period, as a fail-fast stop does; a second
/// signal kills at once. The printer starts first, so no `uv` call delays the first frame, and
/// an error after it gives the terminal back before it is reported.
pub async fn run(g: &TaskGraph, root: &Path, o: &RunOpts) -> anyhow::Result<Report> {
    // Before the terminal is taken: a signal that came first would end zox with echo off.
    let signals = Signals::new()?;
    let base = format!(
        "{}-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        std::process::id()
    );
    // Held to the end of the run, so `zox cache clean` cannot pull the envs from under it.
    let _in_use = crate::cache::hold(&o.cache, root)?;
    let parent = uv::ensure_zox_dir(root)?.join("logs");
    std::fs::create_dir_all(&parent)
        .with_context(|| format!("cannot create {}", parent.display()))?;
    let (run_id, logs) = claim(&parent, &base)?;
    let going = running(&logs)?;
    let nodes: Vec<(String, PathBuf)> = topo_order(g)?
        .into_iter()
        .map(|id| {
            let log = logs.join(format!("{}.log", slug(&id)));
            (id, log)
        })
        .collect();
    let printer = Arc::new(match o.live {
        // One node at a time streams its output whole.
        true => {
            let stream = Scheduler::new(g, o.pool, o.limit).serial();
            Printer::live(&nodes, color(), o.tail, stream)
        }
        false => Printer::new(
            &nodes.iter().map(|n| n.0.clone()).collect::<Vec<_>>(),
            color(),
        ),
    });
    let report = execute(g, root, o, signals, run_id, &logs, &printer).await;
    if report.is_err() {
        printer.abort();
        // A run that ended before writing its plan leaves no directory: `remove_dir` takes only
        // an empty one. The lock goes first: Windows can't delete an open file.
        drop(going);
        let _ = std::fs::remove_file(logs.join("run.lock"));
        let _ = std::fs::remove_dir(&logs);
    }
    // Failing to prune changes no task's outcome, nor how zox exits. Another run's prune may
    // have got there first.
    for dir in stale(&parent, &o.cache.join("wheels"), KEEP_RUNS) {
        if let Err(e) = uv::remove_dir(&dir).await
            && dir.exists()
        {
            eprintln!("zox: warning: {e:#}");
        }
    }
    report
}

/// Marks the run in `dir` as going until the returned file is dropped: its `run.lock`, held
/// exclusively, which a later run's prune leaves alone.
fn running(dir: &Path) -> anyhow::Result<std::fs::File> {
    let path = dir.join("run.lock");
    let file = std::fs::File::create(&path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.lock()
        .with_context(|| format!("cannot lock {}", path.display()))?;
    Ok(file)
}

/// How many runs' logs `.zox/logs` keeps, counting the run that just ended.
const KEEP_RUNS: usize = 10;

/// The directories in `logs` of every run but the newest `keep`, and every wheel directory in
/// `wheels` that isn't one of those runs': a run killed before it cleaned up leaves one. Names
/// that aren't run IDs are left alone, and so are a run still going (`running`) and its wheels.
fn stale(logs: &Path, wheels: &Path, keep: usize) -> Vec<PathBuf> {
    let runs = |dir: &Path| -> Vec<(Vec<u64>, PathBuf)> {
        let Ok(read) = std::fs::read_dir(dir) else {
            return vec![];
        };
        read.flatten()
            .filter_map(|e| {
                let name = e.file_name();
                let id = name.to_str()?.split('-').map(|n| n.parse().ok());
                Some((id.collect::<Option<Vec<u64>>>()?, e.path()))
            })
            .collect()
    };
    let mut old = runs(logs);
    old.sort();
    let mut kept: Vec<Vec<u64>> = old
        .split_off(old.len().saturating_sub(keep))
        .into_iter()
        .map(|r| r.0)
        .collect();
    let going = |dir: &Path| {
        std::fs::File::open(dir.join("run.lock"))
            .is_ok_and(|f| matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
    };
    let (still, old): (Vec<_>, Vec<_>) = old.into_iter().partition(|r| going(&r.1));
    kept.extend(still.into_iter().map(|r| r.0));
    let orphans = runs(wheels).into_iter().filter(|w| !kept.contains(&w.0));
    old.into_iter().chain(orphans).map(|r| r.1).collect()
}

/// Claims `<logs>/<base>` as this run's directory, or `<base>-2`, `<base>-3`, … when another run
/// holds it: one in another PID namespace (a container sharing the checkout) can have the same
/// pid in the same second. The name is the run ID, which also names the run's wheel directory.
fn claim(logs: &Path, base: &str) -> anyhow::Result<(String, PathBuf)> {
    for n in 1u32.. {
        let id = match n {
            1 => base.to_string(),
            n => format!("{base}-{n}"),
        };
        let dir = logs.join(&id);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", dir.display())),
        }
    }
    unreachable!("some run ID is free")
}

async fn execute(
    g: &TaskGraph,
    root: &Path,
    o: &RunOpts,
    mut signals: Signals,
    run_id: String,
    logs: &Path,
    printer: &Arc<Printer>,
) -> anyhow::Result<Report> {
    let begun = Instant::now();
    // The probe runs while signals are heard: a stop kills it, reaps it, and ends the run.
    let (stop_probe, probing) = watch::channel(Stop::Run);
    let found = async {
        let uv = match g.needs_uv() {
            true => match uv::discover(probing).await? {
                Some(uv) => Some(uv),
                None => return anyhow::Ok(None),
            },
            false => None,
        };
        Ok(Some(uv))
    };
    tokio::pin!(found);
    let uv = tokio::select! {
        uv = &mut found => uv?.expect("only a stop signal cancels the probe"),
        sig = signals.recv() => {
            stop_probe.send_replace(Stop::Kill);
            let _ = found.await;
            return Err(Interrupted(sig).into());
        }
    };
    let plan = logs.join("plan.json");
    std::fs::write(&plan, g.to_json()?)
        .with_context(|| format!("cannot write {}", plan.display()))?;
    let order = topo_order(g)?;
    let log_of = |id: &str| logs.join(format!("{}.log", slug(id)));
    let mut sinks = HashMap::new();
    for id in &order {
        let file = std::fs::File::create(log_of(id))
            .with_context(|| format!("cannot create {}", log_of(id).display()))?;
        let sink = Sink {
            id: id.clone(),
            log: Arc::new(Mutex::new(file)),
            printer: printer.clone(),
            log_error: Default::default(),
            whole_from: Default::default(),
        };
        sinks.insert(id.clone(), sink);
    }

    // Live, the frame thread stops the run on Ctrl+Z, once it has given the terminal back; plain,
    // this loop does (`sys::suspend`). Windows has no Ctrl+Z.
    let mut ctrl_z = match o.live {
        true => None,
        false => Some(CtrlZ::new()?),
    };
    let (cancel_tx, cancel) = watch::channel(Stop::Run);
    let mut sched = Scheduler::new(g, o.pool, o.limit);
    let mut nodes = JoinSet::new();
    // Each spawned node's ID, so a node that panicked can still be named and failed.
    let mut spawned: HashMap<tokio::task::Id, String> = HashMap::new();
    let mut ran: HashMap<String, Ran> = HashMap::new();
    let mut wheels: HashMap<String, uv::Wheel> = HashMap::new();
    let mut shown = 0;
    let mut ends = HashMap::new();
    let mut stopped_by = None;
    let mut stop = None;
    let shared = Arc::new(Shared {
        uv,
        root: root.to_path_buf(),
        tree: Arc::default(),
        tree_file: Default::default(),
        uv_caches: Default::default(),
        queued: Arc::new(watch::Sender::new(0)),
        cache: o.cache.clone(),
        wheels: o.cache.join("wheels").join(&run_id),
        color: printer.color(),
    });
    loop {
        for (id, cpus) in sched.dispatch() {
            let (run, sink, cancel) = (shared.clone(), sinks[&id].clone(), cancel.clone());
            let (t, b) = (g.tasks.get(&id).cloned(), g.builds.get(&id).cloned());
            let wheel = t
                .as_ref()
                .and_then(|t| t.build_dep.as_ref())
                .and_then(|b| wheels.get(b).cloned());
            // Counted now, at dispatch, so a task dispatched alongside cannot queue first.
            let queued = b.as_ref().map(|_| Queued::new(&shared.queued));
            printer.started(&id);
            printer.stage(
                &id,
                match t.as_ref().map(|t| t.runtime) {
                    Some(Runtime::Host) => "running",
                    Some(_) => "provisioning",
                    None => "building",
                },
            );
            let node = id.clone();
            let handle = nodes.spawn(async move {
                let start = Instant::now();
                let result = match (&t, &b) {
                    (Some(t), _) => task(&run, t, wheel.as_ref(), cpus, &sink, cancel).await,
                    (None, Some(b)) => build(&run, b, queued, &sink, cancel).await,
                    (None, None) => unreachable!("{id} is in the plan"),
                };
                let mut r = result.unwrap_or_else(|e| {
                    let failed = e.downcast_ref::<uv::UvFailed>();
                    // A failed `uv` call's output is the failure's; any other error is its own.
                    let error = format!("zox: error: {e:#}");
                    match failed {
                        Some(_) => sink.line(&error),
                        None => {
                            sink.begin();
                            sink.line(&error);
                            sink.end();
                        }
                    }
                    Ran {
                        exit_code: failed.and_then(|f| f.exit.code()),
                        why: Some(failed.map_or("error".into(), |f| detail(f.exit))),
                        ..Ran::of(Outcome::Failed)
                    }
                });
                r.seconds = start.elapsed().as_secs_f64();
                if sink.log_error().is_some() && r.outcome == Some(Outcome::Passed) {
                    r.outcome = Some(Outcome::Failed);
                    r.why = Some("log write failed".into());
                }
                r
            });
            spawned.insert(handle.id(), node);
        }
        // Every node that just finished, ran or not, in finish order.
        for (id, &outcome) in sched.outcomes().iter().skip(shown) {
            let r = ran.get(id);
            let detail = match outcome {
                Outcome::Passed => String::new(),
                Outcome::Failed => r.and_then(|r| r.why.clone()).unwrap_or_default(),
                Outcome::Blocked => {
                    format!("blocked by {}", sched.blocked_by(id).unwrap_or_default())
                }
                Outcome::Cancelled => "cancelled".into(),
            };
            let seconds = r.map_or(0.0, |r| r.seconds);
            let f = Finish {
                outcome,
                seconds,
                detail,
            };
            ends.insert(id.clone(), f.clone());
            printer.finished(id, f);
        }
        shown = sched.outcomes().len();
        if sched.finished() {
            break;
        }
        tokio::select! {
            done = nodes.join_next_with_id() => {
                let done = done.context("nothing is running, yet the plan is unfinished")?;
                let id = spawned
                    .remove(&done.as_ref().map_or_else(|e| e.id(), |(id, _)| *id))
                    .context("a node finished that was never spawned")?;
                let r = match done {
                    Ok((_, r)) => r,
                    // A panic: the node fails, and the run goes on to its report. Its command, if
                    // one was running, was killed with its group when the node's future dropped.
                    Err(e) => {
                        let sink = &sinks[&id];
                        sink.begin();
                        sink.line(&format!("zox: error: {e}"));
                        sink.end();
                        Ran {
                            why: Some("error".into()),
                            ..Ran::of(Outcome::Failed)
                        }
                    }
                };
                let outcome = r.outcome.expect("a node that ran has an outcome");
                if let Some(w) = &r.wheel {
                    wheels.insert(id.clone(), w.clone());
                }
                sched.complete(&id, outcome);
                // A failure that leaves nothing to run stops nothing.
                if outcome == Outcome::Failed
                    && o.fail_fast
                    && *cancel_tx.borrow() == Stop::Run
                    && !sched.finished()
                {
                    let cause = RunStop::FailFast { task: id.clone() };
                    printer.stopping(&cause);
                    stop = Some(cause);
                    sched.cancel_pending();
                    cancel_tx.send_replace(Stop::Cancel);
                }
                ran.insert(id, r);
            }
            sig = signals.recv() => {
                sched.cancel_pending();
                // Only a second signal kills: a fail-fast stop is not a request from the user.
                let level = if stopped_by.is_some() { Stop::Kill } else { Stop::Cancel };
                if stopped_by.is_none() {
                    let cause = RunStop::Signal { signal: sig };
                    printer.stopping(&cause);
                    stop.get_or_insert(cause);
                }
                stopped_by.get_or_insert(sig);
                cancel_tx.send_replace(level);
            }
            Some(()) = async { ctrl_z.as_mut()?.recv().await } => sys::suspend(),
        }
    }

    // Each program from outside, with the families that ran it: one fix covers a whole matrix.
    let mut outside: BTreeMap<(String, PathBuf), Vec<&str>> = BTreeMap::new();
    let tasks = order
        .iter()
        .map(|id| {
            let r = ran.remove(id).unwrap_or_default();
            for o in r.outside {
                let families = outside.entry(o).or_default();
                let family = g.tasks[id].family.as_str();
                if !families.contains(&family) {
                    families.push(family);
                }
            }
            TaskReport {
                id: id.clone(),
                runtime: g.tasks.get(id).map_or(Runtime::Python, |t| t.runtime),
                outcome: sched.outcomes()[id],
                seconds: r.seconds,
                exit_code: r.exit_code,
                env_id: r.env_id,
                provision_seconds: r.provision_seconds,
                command_seconds: r.command_seconds,
                log: log_of(id),
                blocked_by: sched.blocked_by(id).map(str::to_string),
                log_error: sinks[id].log_error(),
                whole_from: sinks[id]
                    .whole_from
                    .load(std::sync::atomic::Ordering::Relaxed),
            }
        })
        .collect();
    let mut report = Report {
        version: REPORT_VERSION,
        run_id,
        seconds: begun.elapsed().as_secs_f64(),
        stop,
        tasks,
        signal: stopped_by,
    };
    let file = logs.join("report.json");
    std::fs::write(&file, serde_json::to_string_pretty(&report)?)
        .with_context(|| format!("cannot write {}", file.display()))?;
    let cwd = std::env::current_dir().unwrap_or_default();
    let summary = Summary {
        tasks: report
            .tasks
            .iter()
            .map(|t| Recap {
                id: t.id.clone(),
                end: ends.remove(&t.id).unwrap_or(Finish {
                    outcome: t.outcome,
                    seconds: t.seconds,
                    detail: String::new(),
                }),
                log: as_shown(&t.log, root, &cwd),
                incomplete: t.log_error.is_some(),
            })
            .collect(),
        seconds: report.seconds,
        report: as_shown(&file, root, &cwd),
    };
    // Before the wait below, which a CI host's kill may cut short. A warning waits until the live
    // display has given the terminal back.
    let mut warnings: Vec<String> = outside
        .iter()
        .map(|((name, found), families)| {
            format!(
                "{name} isn't in the environment of {}; {} ran instead\n  \
                 install it with `groups` or `packages`, or allow it with external = [{name:?}]",
                families.join(", "),
                found.display()
            )
        })
        .collect();
    let xml = logs.join("junit.xml");
    if let Err(e) = std::fs::write(&xml, report::junit(&summary)) {
        warnings.push(format!("cannot write {}: {e}", xml.display()));
    }
    if let Some(file) = &o.step_summary
        && let Err(e) = report::append(file, &report::table(&summary, &report))
    {
        warnings.push(format!("{e:#}"));
    }
    // Let the terminal catch up. After a cancellation, a stdout nobody reads holds the exit for
    // at most DRAIN; another stop signal ends the wait either way. The writer may then be stuck
    // on stdout, so the terminal's settings come back without it.
    let limit = if *cancel_tx.borrow() > Stop::Run {
        proc::DRAIN
    } else {
        Duration::MAX
    };
    tokio::select! {
        closed = tokio::time::timeout(limit, printer.close(summary)) => {
            if closed.is_err() {
                term::restore();
            }
        }
        sig = signals.recv() => {
            report.signal.get_or_insert(sig);
            term::restore();
        }
    }
    for w in warnings {
        eprintln!("zox: warning: {w}");
    }
    // Every consumer of this run's wheels has installed them by now. A run killed before this
    // line leaves its wheel dir to a later run's prune. Failing to clean up changes no task's
    // outcome, nor how zox exits.
    if shared.wheels.exists()
        && let Err(e) = uv::remove_dir(&shared.wheels).await
    {
        eprintln!("zox: warning: {e:#}");
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_still_going_keeps_its_logs_and_wheels() {
        let dir = tempfile::TempDir::new().unwrap();
        let (logs, wheels) = (dir.path().join("logs"), dir.path().join("wheels"));
        for id in ["1-1", "2-1", "3-1"] {
            std::fs::create_dir_all(logs.join(id)).unwrap();
            std::fs::create_dir_all(wheels.join(id)).unwrap();
        }
        let _going = running(&logs.join("1-1")).unwrap();
        let mut gone = stale(&logs, &wheels, 1);
        gone.sort();
        assert_eq!(gone, [logs.join("2-1"), wheels.join("2-1")]);
    }

    #[test]
    fn a_taken_run_id_gets_a_counter() {
        let dir = tempfile::TempDir::new().unwrap();
        let ids: Vec<String> = (0..3)
            .map(|_| claim(dir.path(), "7-1").unwrap().0)
            .collect();
        assert_eq!(ids, ["7-1", "7-1-2", "7-1-3"]);
        assert!(dir.path().join("7-1-3").is_dir());
    }
    #[test]
    fn paths_are_shown_from_where_zox_was_run() {
        let top = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let (root, logs) = (top.join("r"), [".zox", "logs", "1", "a.log"]);
        let log = logs.iter().fold(root.clone(), |p, part| p.join(part));
        let sep = std::path::MAIN_SEPARATOR_STR;
        assert_eq!(as_shown(&log, &root, &root), logs.join(sep));
        assert_eq!(
            as_shown(&log, &root, &root.join("src").join("demo")),
            format!("..{sep}..{sep}{}", logs.join(sep))
        );
        assert_eq!(
            as_shown(&log, &root, &top.join("elsewhere")),
            log.display().to_string()
        );
    }

    fn plain(argv: &str) -> CommandSpec {
        CommandSpec {
            argv: vec![argv.into()],
            success_codes: vec![0],
            env: BTreeMap::new(),
            cwd: None,
            allow_failure: false,
        }
    }

    #[test]
    fn command_env_host_adds_no_venv() {
        let t = crate::ir::tests::task("t", "t", vec![]);
        let tmp = "tmp-dir";
        let env = command_env(
            &t,
            &plain("x"),
            1,
            Activation::Host,
            Some(tmp),
            false,
            Some(77),
        )
        .unwrap();
        let host = host_env();
        for k in ["PATH", "VIRTUAL_ENV", "UV_PROJECT_ENVIRONMENT"] {
            assert_eq!(env.get(k), host.get(k), "{k}");
        }
        assert_eq!(env["ZOX_TMPDIR"], "tmp-dir");
        assert_eq!(env["COLUMNS"], "77");
    }

    #[cfg(windows)]
    #[test]
    fn the_venv_comes_first_on_one_path() {
        let mut t = crate::ir::tests::task("t", "t", vec![]);
        t.env.insert("path".into(), r"C:\task".into());
        let cmd = CommandSpec {
            argv: vec!["x".into()],
            success_codes: vec![0],
            env: BTreeMap::new(),
            cwd: None,
            allow_failure: false,
        };
        let env = command_env(
            &t,
            &cmd,
            1,
            Activation::Venv(Path::new(r"C:\v")),
            Some(r"C:\tmp"),
            false,
            None,
        )
        .unwrap();
        let paths: Vec<_> = env
            .keys()
            .filter(|k| k.eq_ignore_ascii_case("path"))
            .collect();
        assert_eq!(paths, ["PATH"]);
        assert_eq!(env["PATH"], r"C:\v\Scripts;C:\task");
    }
}
