//! Runs one command: its own process group, output streamed line by line to
//! the task log and the terminal, SIGTERM → grace → SIGKILL on cancel.

use crate::output::Printer;
use crate::tui::command_line;
use std::collections::BTreeMap;
use std::io::{Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::watch;

/// The host environment as strings.
/// `ponytail:` variables whose name or value is not UTF-8 are dropped; carry `OsString`s through
/// `Proc` if a real project needs one.
pub fn host_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

pub const GRACE: Duration = Duration::from_secs(5);

/// How far a run has been told to stop. `Cancel` tears commands down with a grace period;
/// `Kill` (a second Ctrl+C, SIGTERM, or SIGHUP) skips what is left of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stop {
    Run,
    Cancel,
    Kill,
}
pub const DRAIN: Duration = Duration::from_secs(1);
const MAX_LINE: u64 = 64 * 1024;

/// Where one task's output goes: its log file and the shared terminal printer.
#[derive(Clone)]
pub struct Sink {
    pub id: String,
    pub log: Arc<Mutex<std::fs::File>>,
    pub printer: Arc<Printer>,
    /// The first failed write to the log: the log no longer holds the task's whole output.
    pub log_error: Arc<OnceLock<String>>,
}

impl Sink {
    /// Writes `text` to the log and the terminal. A failed log write is reported once and
    /// recorded; the terminal still gets every line, so the child's output keeps draining. The
    /// printer gets the lines in the log's order, under its lock, so it can tell where each
    /// lies in the log.
    pub fn line(&self, text: &str) {
        self.write(text, false);
    }

    /// The command line that starts a section: `$ ` and `argv` as a shell would take it.
    pub fn command(&self, argv: &[String]) {
        self.write(&command_line(argv), true);
    }

    fn write(&self, text: &str, command: bool) {
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        // One write per line: `writeln!` would make two, and a failure between them would leave
        // the line without its newline.
        let line = [text, "\n"].concat();
        if let Err(e) = log.write_all(line.as_bytes())
            && self.log_error.set(e.to_string()).is_ok()
        {
            self.printer.log_failed(&self.id, &e.to_string());
        }
        match command {
            true => self.printer.command(&self.id, text),
            false => self.printer.line(&self.id, text),
        }
    }

    /// The log's length so far: where the next line goes.
    fn offset(&self) -> u64 {
        self.log
            .lock()
            .ok()
            .and_then(|mut log| log.stream_position().ok())
            .unwrap_or(0)
    }

    /// A command or `uv` call begins: its output is what the log takes from here.
    pub fn begin(&self) {
        self.printer.section(&self.id, self.offset());
    }

    pub fn end(&self) {
        self.printer.section_end(&self.id, self.offset());
    }

    /// The task's row shows `stage`.
    pub fn stage(&self, stage: &str) {
        self.printer.stage(&self.id, stage);
    }

    pub fn log_error(&self) -> Option<String> {
        self.log_error.get().cloned()
    }
}

pub struct Proc {
    pub argv: Vec<String>,
    /// The program's name in the command line shown for it, when not `argv[0]`: zox's own `uv`
    /// calls show `uv`, not where it is installed.
    pub shown_as: Option<&'static str>,
    /// The complete environment: the child starts from an empty one.
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub interactive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
    Cancelled,
    NotFound,
}

impl Exit {
    /// The exit code a shell would report: 127 when the program was not found; `None` when it
    /// was killed by a signal or cancelled.
    pub fn code(self) -> Option<i32> {
        match self {
            Exit::Code(c) => Some(c),
            Exit::NotFound => Some(127),
            Exit::Signal(_) | Exit::Cancelled => None,
        }
    }
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Exit::Code(c) => write!(f, "exit code {c}"),
            Exit::Signal(s) => write!(f, "signal {s}"),
            Exit::Cancelled => f.write_str("cancelled"),
            Exit::NotFound => f.write_str("command not found"),
        }
    }
}

/// Sends `signal` to process group `pgid`; false once no process is left in it (ESRCH).
fn killpg(pgid: i32, signal: i32) -> bool {
    // SAFETY: killpg has no memory-safety preconditions.
    unsafe { libc::killpg(pgid, signal) == 0 }
}

/// The process groups of the commands running now: the terminal's Ctrl+Z reaches only zox's own
/// group, so `suspend` stops these with it.
static GROUPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn groups() -> std::sync::MutexGuard<'static, Vec<i32>> {
    GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A command's process group, listed in `GROUPS` from its spawn until its teardown is `done`.
/// Dropped before that, as when a panicking node's future is dropped mid-command, it kills what
/// is left of the group, so nothing outlives the command even then.
struct Group(i32);

impl Group {
    fn new(pgid: i32) -> Group {
        groups().push(pgid);
        Group(pgid)
    }

    /// Torn down: nothing is left to kill.
    fn done(self) {
        groups().retain(|&g| g != self.0);
        std::mem::forget(self);
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        groups().retain(|&g| g != self.0);
        killpg(self.0, libc::SIGKILL);
    }
}

fn signal_groups(signal: i32) {
    for &g in groups().iter() {
        killpg(g, signal);
    }
}

/// Stops zox, as the terminal's Ctrl+Z would, with every running command's process group, then
/// continues them once zox is resumed (`fg` or `bg`). SIGSTOP, since a group whose leader has
/// exited may be orphaned, and the kernel drops SIGTSTP sent to one.
/// `ponytail:` a command spawned between the groups' stop and zox's own keeps running until zox
/// resumes; close that gap with a spawn lock if it ever shows.
pub fn suspend() {
    signal_groups(libc::SIGSTOP);
    // SAFETY: stops this process; execution continues here on SIGCONT.
    unsafe { libc::raise(libc::SIGSTOP) };
    signal_groups(libc::SIGCONT);
}

/// Teardown of a command's process group: SIGTERM, then SIGKILL once the grace period ends,
/// unless the whole group has exited first. The leader is reaped as it goes so it stops
/// counting as a member.
/// `ponytail:` polls the group every 20 ms; an orphaned zombie nobody reaps (a container
/// without an init) holds teardown to GRACE. Become a child subreaper if that shows up.
async fn terminate(pgid: i32, child: &mut Child, stop: &watch::Receiver<Stop>) {
    let deadline = tokio::time::Instant::now() + GRACE;
    if !killpg(pgid, libc::SIGTERM) {
        return;
    }
    while tokio::time::Instant::now() < deadline && *stop.borrow() < Stop::Kill {
        let _ = child.try_wait();
        if !killpg(pgid, 0) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    killpg(pgid, libc::SIGKILL);
}

/// `cmd`'s output, or `None` if cancelled first. The command runs in its own process group,
/// which is torn down (`terminate`) once its leader exits or the run is cancelled, so nothing
/// it started outlives it.
pub async fn output(
    mut cmd: Command,
    mut cancel: watch::Receiver<Stop>,
) -> Option<std::io::Result<std::process::Output>> {
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return Some(Err(e)),
    };
    let (Some(pgid), Some(mut out), Some(mut err)) =
        (child.id(), child.stdout.take(), child.stderr.take())
    else {
        unreachable!("a spawned child with piped output");
    };
    let group = Group::new(pgid as i32);
    let level = cancel.clone();
    let done = tokio::select! {
        done = async {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            // Whatever the leader leaves behind may hold the pipes open: tear it down.
            let leader = async {
                let status = child.wait().await;
                terminate(pgid as i32, &mut child, &level).await;
                status
            };
            let (status, o, e) = tokio::join!(
                leader,
                out.read_to_end(&mut stdout),
                err.read_to_end(&mut stderr)
            );
            o.and(e)?;
            Ok(std::process::Output { status: status?, stdout, stderr })
        } => Some(done),
        Ok(_) = cancel.wait_for(|s| *s > Stop::Run) => None,
    };
    terminate(pgid as i32, &mut child, &level).await;
    let _ = child.wait().await;
    group.done();
    done
}

/// Cancel for an interactive command, which shares zox's process group and terminal: the
/// terminal's Ctrl+C already reached it, so it gets GRACE to exit, then SIGTERM, then SIGKILL,
/// sent to its pid alone. `Stop::Kill` skips to SIGKILL.
async fn stop(child: &mut Child, mut stop: watch::Receiver<Stop>) {
    for signal in [0, libc::SIGTERM, libc::SIGKILL] {
        let signal = if *stop.borrow() == Stop::Kill {
            libc::SIGKILL
        } else {
            signal
        };
        if let Some(pid) = child.id() {
            // SAFETY: kill has no memory-safety preconditions; the pid is our unreaped child.
            unsafe { libc::kill(pid as i32, signal) };
        }
        tokio::select! {
            exited = tokio::time::timeout(GRACE, child.wait()) => if exited.is_ok() {
                return;
            },
            Ok(_) = stop.wait_for(|s| *s == Stop::Kill), if signal != libc::SIGKILL => {}
        }
    }
}

/// `bin` as an absolute path, the way `execvp` finds it but without its EACCES-over-ENOENT
/// quirk: a path with a separator is taken relative to `cwd`; a bare name is the first
/// executable match on `path`, whose relative entries are also taken from `cwd`.
pub fn which(bin: &Path, path: Option<&std::ffi::OsStr>, cwd: &Path) -> Option<PathBuf> {
    if bin.components().count() > 1 {
        return std::path::absolute(cwd.join(bin)).ok();
    }
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    std::env::split_paths(path?)
        .map(|dir| cwd.join(dir).join(bin))
        .find(|p| executable(p))
}

/// How many trailing bytes of `buf` are an incomplete UTF-8 sequence (0 to 3).
fn incomplete_utf8_tail(buf: &[u8]) -> usize {
    let from = buf.len().saturating_sub(3);
    match (from..buf.len()).rev().find(|&i| buf[i] & 0xC0 != 0x80) {
        Some(i) => match std::str::from_utf8(&buf[i..]) {
            Err(e) if e.error_len().is_none() => buf.len() - i,
            _ => 0,
        },
        None => 0,
    }
}

/// Streams one pipe to the sink a line at a time. A line longer than `MAX_LINE` bytes is split,
/// carrying an incomplete UTF-8 character to the next piece, so output without newlines never
/// accumulates in memory. `buf` holds the unfinished line, so the caller can still flush it if
/// it stops this future before the pipe closes.
async fn pump(stream: Option<impl AsyncRead + Unpin>, sink: &Sink, buf: &mut Vec<u8>) {
    let Some(stream) = stream else { return };
    let mut reader = BufReader::new(stream);
    loop {
        match (&mut reader).take(MAX_LINE).read_until(b'\n', buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let keep = if buf.last() == Some(&b'\n') {
                    buf.pop();
                    0
                } else {
                    incomplete_utf8_tail(buf)
                };
                let cut = buf.len() - keep;
                sink.line(&String::from_utf8_lossy(&buf[..cut]));
                buf.drain(..cut);
            }
        }
    }
    flush(sink, buf);
}

fn flush(sink: &Sink, buf: &mut Vec<u8>) {
    if !buf.is_empty() {
        sink.line(&String::from_utf8_lossy(buf));
        buf.clear();
    }
}

/// Runs `p` to completion or until `cancel` leaves `Stop::Run`, then tears it down: a non-interactive
/// command gets its own process group and a closed stdin, and whatever is left in that group
/// when it exits or is cancelled gets SIGTERM, a grace period, then SIGKILL, so nothing outlives
/// it. Output is read until the pipes close, or for `DRAIN` after teardown if a process that
/// left the group still holds them. Interactive commands are stopped by `stop`. The output,
/// with any note about the command, is one section of the log (`Sink::begin`).
pub async fn run(p: &Proc, sink: &Sink, cancel: watch::Receiver<Stop>) -> Exit {
    sink.begin();
    let exit = run_section(p, sink, cancel).await;
    sink.end();
    exit
}

async fn run_section(p: &Proc, sink: &Sink, mut cancel: watch::Receiver<Stop>) -> Exit {
    if *cancel.borrow() > Stop::Run {
        return Exit::Cancelled;
    }
    match p.shown_as {
        Some(name) => sink.command(&[&[name.to_string()], &p.argv[1..]].concat()),
        None => sink.command(&p.argv),
    }
    // Look the program up on the child's PATH, from the child's cwd, as the child would.
    let path = p.env.get("PATH").map(std::ffi::OsStr::new);
    let Some(program) = which(Path::new(&p.argv[0]), path, &p.cwd) else {
        sink.line(&format!("command not found: {}", p.argv[0]));
        return Exit::NotFound;
    };
    let mut cmd = Command::new(&program);
    cmd.arg0(&p.argv[0])
        .args(&p.argv[1..])
        .env_clear()
        .envs(&p.env)
        .current_dir(&p.cwd);
    if !p.interactive {
        cmd.process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && p.cwd.is_dir() => {
            sink.line(&format!("command not found: {}", p.argv[0]));
            return Exit::NotFound;
        }
        Err(e) => {
            // Shell convention: 126 is "found but cannot run" (permissions, missing cwd).
            sink.line(&format!(
                "cannot run {} in {}: {e}",
                p.argv[0],
                p.cwd.display()
            ));
            return Exit::Code(126);
        }
    };
    let group = child.id().map(|pid| pid as i32).filter(|_| !p.interactive);
    let listed = group.map(Group::new);
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let level = cancel.clone();
    let cancelled = async {
        if cancel.wait_for(|s| *s > Stop::Run).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let wait = async {
        let status = tokio::select! {
            status = child.wait() => Some(status),
            () = cancelled => None,
        };
        match (group, &status) {
            (Some(g), _) => terminate(g, &mut child, &level).await,
            (None, None) => stop(&mut child, level.clone()).await,
            (None, Some(_)) => {}
        }
        let _ = child.wait().await;
        match status {
            None => Exit::Cancelled,
            // The terminal's Ctrl+C, which an interactive command shares with zox.
            Some(Ok(s)) if p.interactive && s.signal() == Some(libc::SIGINT) => Exit::Cancelled,
            Some(Ok(s)) => s
                .code()
                .map_or_else(|| Exit::Signal(s.signal().unwrap_or(0)), Exit::Code),
            Some(Err(e)) => {
                sink.line(&format!("cannot wait for {}: {e}", p.argv[0]));
                Exit::Code(-1)
            }
        }
    };
    let (mut out_buf, mut err_buf) = (Vec::new(), Vec::new());
    let (exit, drained) = {
        let pumps = async {
            tokio::join!(
                pump(stdout, sink, &mut out_buf),
                pump(stderr, sink, &mut err_buf)
            );
        };
        tokio::pin!(wait, pumps);
        tokio::select! {
            exit = &mut wait => (exit, tokio::time::timeout(DRAIN, &mut pumps).await.is_ok()),
            () = &mut pumps => (wait.await, true),
        }
    };
    if let Some(g) = listed {
        g.done();
    }
    if !drained {
        flush(sink, &mut out_buf);
        flush(sink, &mut err_buf);
        sink.line("(stopped reading output: a process that left the command's process group still holds it open)");
    }
    exit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::Printer;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use tokio::sync::watch;
    use tokio::time::{Instant, sleep, timeout};

    fn sink(dir: &TempDir) -> Sink {
        let log = std::fs::File::create(dir.path().join("t.log")).unwrap();
        Sink {
            id: "t".into(),
            log: Arc::new(Mutex::new(log)),
            printer: Arc::new(Printer::new(&["t".into()], false)),
            log_error: Default::default(),
        }
    }

    fn log(dir: &TempDir) -> String {
        std::fs::read_to_string(dir.path().join("t.log")).unwrap()
    }

    fn sh(dir: &TempDir, script: &str) -> Proc {
        Proc {
            argv: vec!["sh".into(), "-c".into(), script.into()],
            shown_as: None,
            env: std::env::vars().collect(),
            cwd: dir.path().to_path_buf(),
            interactive: false,
        }
    }

    fn never() -> watch::Receiver<Stop> {
        watch::channel(Stop::Run).1
    }

    #[tokio::test]
    async fn streams_lines_to_log_and_exit_code() {
        let dir = TempDir::new().unwrap();
        let exit = run(
            &sh(&dir, "echo a; echo b >&2; printf c; exit 3"),
            &sink(&dir),
            never(),
        )
        .await;
        assert_eq!(exit, Exit::Code(3));
        let log = log(&dir);
        for line in ["a\n", "b\n", "c\n"] {
            assert!(log.contains(line), "{log:?}");
        }
    }

    #[tokio::test]
    async fn missing_program_is_reported() {
        let dir = TempDir::new().unwrap();
        let mut p = sh(&dir, "");
        p.argv = vec!["nosuchcmd-zox".into()];
        assert_eq!(run(&p, &sink(&dir), never()).await, Exit::NotFound);
        assert!(log(&dir).contains("command not found: nosuchcmd-zox"));
    }

    #[tokio::test]
    async fn non_utf8_output_is_lossy() {
        let dir = TempDir::new().unwrap();
        let exit = run(&sh(&dir, r"printf '\377\376\n'"), &sink(&dir), never()).await;
        assert_eq!(exit, Exit::Code(0));
        assert!(log(&dir).contains('\u{fffd}'));
    }

    #[tokio::test]
    async fn stdin_is_closed() {
        let dir = TempDir::new().unwrap();
        let exit = run(&sh(&dir, "read x; echo \"read=$?\""), &sink(&dir), never()).await;
        assert_eq!(exit, Exit::Code(0));
        assert!(log(&dir).contains("read=1"), "{}", log(&dir));
    }

    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    async fn pid_from(file: &Path) -> i32 {
        for _ in 0..500 {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                return pid;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("no pid in {}", file.display());
    }

    async fn gone(pid: i32) -> bool {
        for _ in 0..200 {
            if !alive(pid) {
                return true;
            }
            sleep(Duration::from_millis(10)).await;
        }
        false
    }

    #[tokio::test]
    async fn cancel_kills_process_group() {
        let dir = TempDir::new().unwrap();
        let p = sh(&dir, "sleep 60 & echo $! > pidfile; wait");
        let (tx, rx) = watch::channel(Stop::Run);
        let pidfile = dir.path().join("pidfile");
        let sink = sink(&dir);
        let start = Instant::now();
        let trigger = async {
            let pid = pid_from(&pidfile).await;
            tx.send(Stop::Cancel).unwrap();
            pid
        };
        let (exit, pid) = tokio::join!(
            timeout(GRACE + Duration::from_secs(2), run(&p, &sink, rx)),
            trigger
        );
        assert_eq!(
            exit.expect("run returned within GRACE + 2s"),
            Exit::Cancelled
        );
        assert!(start.elapsed() < GRACE + Duration::from_secs(2));
        assert!(gone(pid).await, "grandchild {pid} survived");
    }

    #[tokio::test]
    async fn a_command_dropped_mid_run_is_killed_with_its_group() {
        // A panicking node's future is dropped mid-command, before any teardown.
        let dir = TempDir::new().unwrap();
        let p = sh(&dir, "sleep 60 & echo $! > pidfile; wait");
        let (sink, pidfile) = (sink(&dir), dir.path().join("pidfile"));
        let pid = tokio::select! {
            _ = run(&p, &sink, never()) => panic!("the command ended on its own"),
            pid = pid_from(&pidfile) => pid,
        };
        assert!(
            gone(pid).await,
            "grandchild {pid} outlived its dropped command"
        );
    }

    #[tokio::test]
    async fn leftover_background_process_is_killed_on_exit() {
        let dir = TempDir::new().unwrap();
        let p = sh(&dir, "sleep 60 & echo $! > pidfile; echo done");
        let exit = timeout(Duration::from_secs(5), run(&p, &sink(&dir), never())).await;
        assert_eq!(
            exit.expect("a background child holding stdout must not hang the task"),
            Exit::Code(0)
        );
        assert!(gone(pid_from(&dir.path().join("pidfile")).await).await);
    }

    #[tokio::test]
    async fn already_cancelled_does_not_spawn() {
        let dir = TempDir::new().unwrap();
        let (_tx, rx) = watch::channel(Stop::Cancel);
        assert_eq!(
            run(&sh(&dir, "touch ran"), &sink(&dir), rx).await,
            Exit::Cancelled
        );
        assert!(!dir.path().join("ran").exists());
        // Nor does it show a command line for a command that never ran.
        assert_eq!(log(&dir), "");
    }

    #[tokio::test]
    async fn missing_program_behind_unsearchable_path_entry_is_not_found() {
        // execvp reports EACCES, not ENOENT, when any PATH entry cannot be searched (seen with
        // WSL's /Docker/host/bin); a typo must still read "command not found".
        let dir = TempDir::new().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000))
            .unwrap();
        let mut p = sh(&dir, "");
        p.argv = vec!["nosuchcmd-zox".into()];
        p.env
            .insert("PATH".into(), format!("{}:/usr/bin:/bin", locked.display()));
        let exit = run(&p, &sink(&dir), never()).await;
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        assert_eq!(exit, Exit::NotFound, "{}", log(&dir));
        assert!(log(&dir).contains("command not found: nosuchcmd-zox"));
    }

    #[tokio::test]
    async fn interactive_cancel_waits_without_signalling() {
        let dir = TempDir::new().unwrap();
        let mut p = sh(&dir, "sleep 0.5; touch finished");
        p.interactive = true;
        let (tx, rx) = watch::channel(Stop::Run);
        let flip = async {
            sleep(Duration::from_millis(50)).await;
            tx.send(Stop::Cancel).unwrap();
        };
        let sink = sink(&dir);
        let (exit, ()) = tokio::join!(run(&p, &sink, rx), flip);
        assert_eq!(exit, Exit::Cancelled);
        assert!(
            dir.path().join("finished").exists(),
            "an interactive command is never signalled"
        );
    }

    #[tokio::test]
    async fn interactive_cancel_is_bounded() {
        // An interactive command that ignores the terminal's Ctrl+C is still stopped: by pid,
        // never by group, since it shares zox's group.
        let dir = TempDir::new().unwrap();
        let mut p = sh(&dir, "exec sleep 60");
        p.interactive = true;
        let (tx, rx) = watch::channel(Stop::Run);
        let sink = sink(&dir);
        let start = Instant::now();
        let flip = async {
            sleep(Duration::from_millis(50)).await;
            tx.send(Stop::Cancel).unwrap();
        };
        let limit = GRACE * 2 + Duration::from_secs(2);
        let (exit, ()) = tokio::join!(timeout(limit, run(&p, &sink, rx)), flip);
        assert_eq!(
            exit.expect("interactive cancel is bounded"),
            Exit::Cancelled
        );
        assert!(
            start.elapsed() >= GRACE,
            "it gets GRACE to exit on its own first"
        );
    }

    #[tokio::test]
    async fn interactive_death_by_sigint_is_cancelled() {
        // The terminal's Ctrl+C reaches an interactive command directly, often before zox's own
        // handler has flipped `cancel`; a piped command dying by SIGINT is a plain signal death.
        let dir = TempDir::new().unwrap();
        let mut p = sh(&dir, "kill -INT $$; sleep 5");
        p.interactive = true;
        assert_eq!(run(&p, &sink(&dir), never()).await, Exit::Cancelled);
        p.interactive = false;
        assert_eq!(
            run(&p, &sink(&dir), never()).await,
            Exit::Signal(libc::SIGINT)
        );
    }

    #[tokio::test]
    async fn kill_skips_the_interactive_grace() {
        let dir = TempDir::new().unwrap();
        let mut p = sh(&dir, "exec sleep 60");
        p.interactive = true;
        let (tx, rx) = watch::channel(Stop::Run);
        let sink = sink(&dir);
        let start = Instant::now();
        let flip = async {
            sleep(Duration::from_millis(50)).await;
            tx.send(Stop::Cancel).unwrap();
            sleep(Duration::from_millis(50)).await;
            tx.send(Stop::Kill).unwrap();
        };
        let (exit, ()) = tokio::join!(timeout(GRACE, run(&p, &sink, rx)), flip);
        assert_eq!(exit.expect("Kill stops it at once"), Exit::Cancelled);
        assert!(start.elapsed() < GRACE / 2, "{:?}", start.elapsed());
    }

    #[tokio::test]
    async fn escaped_process_does_not_hang_output() {
        let dir = TempDir::new().unwrap();
        let mut p = sh(&dir, "");
        let script = "import subprocess; c = subprocess.Popen(['sleep', '60'], start_new_session=True); \
                      open('pidfile', 'w').write(str(c.pid)); \
                      print('final message', end='', flush=True)";
        p.argv = vec!["python3".into(), "-c".into(), script.into()];
        let exit = timeout(
            DRAIN + Duration::from_secs(3),
            run(&p, &sink(&dir), never()),
        )
        .await;
        let pid = pid_from(&dir.path().join("pidfile")).await;
        unsafe { libc::kill(pid, libc::SIGKILL) };
        assert_eq!(
            exit.expect("a setsid child holding stdout must not hang run()"),
            Exit::Code(0)
        );
        let log = log(&dir);
        assert!(
            log.contains("final message\n(stopped reading output"),
            "{log}"
        );
    }

    #[tokio::test]
    async fn long_lines_are_split() {
        let dir = TempDir::new().unwrap();
        let exit = run(
            &sh(&dir, r"head -c 1048576 /dev/zero | tr '\0' x"),
            &sink(&dir),
            never(),
        )
        .await;
        assert_eq!(exit, Exit::Code(0));
        let log = log(&dir);
        let (command, log) = log.split_once('\n').unwrap();
        assert!(command.starts_with("$ sh -c"), "{command}");
        let lens: Vec<usize> = log.lines().map(str::len).collect();
        assert_eq!(lens, vec![MAX_LINE as usize; 16]);
    }

    #[tokio::test]
    async fn descendants_get_grace_after_leader_exits() {
        let dir = TempDir::new().unwrap();
        let worker = r#"trap 'sleep 0.4; touch cleaned; exit 0' TERM; touch ready; while :; do sleep 0.05; done"#;
        let p = sh(&dir, &format!("sh -c \"{worker}\" & wait"));
        let (tx, rx) = watch::channel(Stop::Run);
        let sink = sink(&dir);
        let ready = dir.path().join("ready");
        let flip = async {
            while !ready.exists() {
                sleep(Duration::from_millis(10)).await;
            }
            tx.send(Stop::Cancel).unwrap();
        };
        let (exit, ()) = tokio::join!(
            timeout(GRACE + Duration::from_secs(2), run(&p, &sink, rx)),
            flip
        );
        assert_eq!(exit.unwrap(), Exit::Cancelled);
        assert!(
            dir.path().join("cleaned").exists(),
            "the worker's SIGTERM cleanup was cut short"
        );
    }

    #[tokio::test]
    async fn utf8_is_not_split_at_chunk_boundary() {
        let dir = TempDir::new().unwrap();
        let script = format!(
            r"head -c {} /dev/zero | tr '\0' a; printf '\303\251\n'",
            MAX_LINE - 1
        );
        assert_eq!(
            run(&sh(&dir, &script), &sink(&dir), never()).await,
            Exit::Code(0)
        );
        let log = log(&dir);
        let (command, log) = log.split_once('\n').unwrap();
        assert!(command.starts_with("$ sh -c"), "{command}");
        assert!(
            !log.contains('\u{fffd}') && log.ends_with("é\n"),
            "{:?}",
            &log[log.len() - 8..]
        );
        assert_eq!(log.matches('a').count(), MAX_LINE as usize - 1);
    }

    #[test]
    fn incomplete_utf8_tail_cases() {
        assert_eq!(incomplete_utf8_tail(b"abc"), 0);
        assert_eq!(incomplete_utf8_tail("é".as_bytes()), 0);
        assert_eq!(incomplete_utf8_tail(b"a\xc3"), 1);
        assert_eq!(incomplete_utf8_tail(b"\xe2\x82"), 2);
        assert_eq!(incomplete_utf8_tail(b"\xf0\x9f\x98"), 3);
        // The 3-byte window starts inside the complete "é" before the incomplete "€".
        assert_eq!(incomplete_utf8_tail(b"\xc3\xa9\xe2\x82"), 2);
        assert_eq!(incomplete_utf8_tail(b"a\xff"), 0);
        assert_eq!(incomplete_utf8_tail(b"\x80\x80\x80"), 0);
        assert_eq!(incomplete_utf8_tail(b""), 0);
    }
}
