//! Unix: process groups and signals, termios, executable bits and inodes.

use super::StopCause;
use crate::proc::{Exit, GRACE, Stop};
use anyhow::Context;
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::watch;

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
pub struct Tree(i32);

impl Tree {
    fn new(pgid: i32) -> Tree {
        groups().push(pgid);
        Tree(pgid)
    }

    /// Torn down: nothing is left to kill.
    pub fn done(self) {
        groups().retain(|&g| g != self.0);
        std::mem::forget(self);
    }
}

impl Drop for Tree {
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

/// A non-interactive command starts in a process group of its own; an interactive one shares
/// zox's, and so its terminal.
pub fn isolate(cmd: &mut Command, interactive: bool) {
    if !interactive {
        cmd.process_group(0);
    }
}

/// The spawned `child`'s process group, listed for Ctrl+Z: none for an interactive command.
pub fn adopt(child: &Child, interactive: bool) -> std::io::Result<Option<Tree>> {
    Ok(child
        .id()
        .filter(|_| !interactive)
        .map(|pid| Tree::new(pid as i32)))
}

/// Tears a command down once its leader has `exited` or the run was cancelled: whatever is left
/// in its group gets SIGTERM, a grace period, then SIGKILL. An interactive command (no `tree`)
/// that was cancelled is stopped by `stop`; one that exited needs nothing.
pub async fn teardown(
    tree: Option<&Tree>,
    child: &mut Child,
    stop: &watch::Receiver<Stop>,
    exited: bool,
) {
    match (tree, exited) {
        (Some(t), _) => terminate(t.0, child, stop).await,
        (None, false) => interactive_stop(child, stop.clone()).await,
        (None, true) => {}
    }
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

/// Cancel for an interactive command, which shares zox's process group and terminal: the
/// terminal's Ctrl+C already reached it, so it gets GRACE to exit, then SIGTERM, then SIGKILL,
/// sent to its pid alone. `Stop::Kill` skips to SIGKILL.
async fn interactive_stop(child: &mut Child, mut stop: watch::Receiver<Stop>) {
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

/// The name the program sees as its own: `argv[0]` as written, not where it was found.
pub fn set_arg0(cmd: &mut Command, arg0: &str) {
    cmd.arg0(arg0);
}

/// How a command ended. An interactive command killed by SIGINT got the terminal's Ctrl+C, which
/// it shares with zox: it was cancelled, not failed.
pub fn exit_of(status: std::process::ExitStatus, interactive: bool) -> Exit {
    if interactive && status.signal() == Some(libc::SIGINT) {
        return Exit::Cancelled;
    }
    status
        .code()
        .map_or_else(|| Exit::Signal(status.signal().unwrap_or(0)), Exit::Code)
}

/// Whether a stop has already reached the commands themselves: never on Unix, where they run in
/// process groups the terminal's Ctrl+C doesn't reach.
pub fn interrupted() -> bool {
    false
}

/// SIGINT, SIGTERM, and SIGHUP: each asks the run to stop.
pub struct Signals([Signal; 3]);

impl Signals {
    pub fn new() -> anyhow::Result<Signals> {
        let listen = |kind| signal(kind).context("cannot listen for signals");
        Ok(Signals([
            listen(SignalKind::interrupt())?,
            listen(SignalKind::terminate())?,
            listen(SignalKind::hangup())?,
        ]))
    }

    /// The next stop signal.
    pub async fn recv(&mut self) -> StopCause {
        let [int, term, hup] = &mut self.0;
        tokio::select! {
            _ = int.recv() => StopCause::Interrupt,
            _ = term.recv() => StopCause::Terminate,
            _ = hup.recv() => StopCause::Hangup,
        }
    }
}

/// SIGTSTP, for a run without the live display, whose loop stops zox itself.
pub struct CtrlZ(Signal);

impl CtrlZ {
    pub fn new() -> anyhow::Result<CtrlZ> {
        let tstp =
            signal(SignalKind::from_raw(libc::SIGTSTP)).context("cannot listen for signals")?;
        Ok(CtrlZ(tstp))
    }

    /// The next Ctrl+Z; `None` once no more can come.
    pub async fn recv(&mut self) -> Option<()> {
        self.0.recv().await
    }
}

/// Ends zox by `cause`'s signal, as its default action would have, once the report is written: a
/// shell stops a script on Ctrl+C only if the child died by SIGINT, and takes a normal exit to
/// mean the child handled it.
pub fn end_by(cause: StopCause) -> ! {
    let signal = cause.number();
    // SAFETY: restores the default action for one signal and raises it on this process.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
    std::process::exit(128 + signal)
}

/// Whether stdout is a terminal.
pub fn stdout_tty() -> bool {
    std::io::stdout().is_terminal()
}

/// Whether stdin and stderr are both terminals, as `zox dev` needs to ask.
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// (columns, rows) of the terminal on stdout, if it has a size.
pub fn terminal_size() -> Option<(usize, usize)> {
    // SAFETY: TIOCGWINSZ fills a winsize, which is plain data.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0;
    ok.then_some((ws.ws_col as usize, ws.ws_row as usize))
}

/// Whether zox is in the terminal's foreground job, and so may change its settings.
pub fn foreground() -> bool {
    // SAFETY: plain calls on fd 1 and on this process.
    unsafe { libc::tcgetpgrp(1) == libc::getpgrp() }
}

/// The terminal's settings as found.
pub struct Saved(libc::termios);

/// Reads the terminal's settings from stdout.
pub fn save_terminal() -> Option<Saved> {
    // SAFETY: termios is plain data, filled by tcgetattr from fd 1.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    (unsafe { libc::tcgetattr(1, &mut t) } == 0).then_some(Saved(t))
}

/// Settings for drawing: `saved` with echo off, so typed keys (an Enter included) cannot shift
/// the block. Signal keys stay on, so Ctrl+C is still SIGINT.
pub fn draw_mode(saved: &Saved) {
    let mut t = saved.0;
    t.c_lflag &= !libc::ECHO;
    // SAFETY: fd 1 is the terminal `saved` was read from, and `t` is a valid termios.
    unsafe { libc::tcsetattr(1, libc::TCSANOW, &t) };
}

/// Puts the terminal's settings back as `saved`.
pub fn restore_terminal(saved: &Saved) {
    // SAFETY: as in `draw_mode`.
    unsafe { libc::tcsetattr(1, libc::TCSANOW, &saved.0) };
}

static TSTP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_tstp(_: libc::c_int) {
    TSTP.store(true, SeqCst);
}

/// Notes the terminal's Ctrl+Z (SIGTSTP) instead of stopping, for `ctrl_z_pressed`.
pub fn catch_ctrl_z() {
    // SAFETY: the handler only stores to an atomic.
    unsafe { libc::signal(libc::SIGTSTP, on_tstp as *const () as libc::sighandler_t) };
}

/// Whether a Ctrl+Z arrived since the last call.
pub fn ctrl_z_pressed() -> bool {
    TSTP.swap(false, SeqCst)
}

/// What a command runs in, so that whatever it starts ends with it.
pub const TREE: &str = "process group";

/// Where a venv keeps its programs.
pub const VENV_BIN: &str = "bin";
/// Between `PATH` entries.
pub const PATH_SEPARATOR: char = ':';
/// The variable the default cache directory needs, for the error when it is unset.
pub const CACHE_VAR: &str = "HOME";
/// Added to an error removing a directory: nothing on Unix, where a running program doesn't
/// keep its files from being removed.
pub const BUSY_HINT: &str = "";

/// An environment variable's name as zox keys it: as written, since Unix names are
/// case-sensitive.
pub fn env_name(name: &str) -> Cow<'_, str> {
    Cow::Borrowed(name)
}

/// The file names a bare program name may have on `PATH`: only itself.
pub fn program_names(bin: &OsStr, _pathext: Option<&OsStr>) -> Vec<OsString> {
    vec![bin.to_owned()]
}

/// Whether a file with metadata `m` can be run: a regular file with an execute bit.
pub fn executable(m: &std::fs::Metadata) -> bool {
    m.is_file() && m.permissions().mode() & 0o111 != 0
}

/// `p` with every symbolic link resolved.
pub fn real_path(p: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(p)
}

/// The cache directory when `ZOX_CACHE_DIR` is unset: `$XDG_CACHE_HOME/zox` when that is
/// absolute, else `$HOME/.cache/zox`. Empty values count as unset.
pub fn default_cache(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |k| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    // The XDG spec says to ignore a relative XDG_CACHE_HOME.
    if let Some(x) = set("XDG_CACHE_HOME").filter(|x| x.is_absolute()) {
        return Some(x.join("zox"));
    }
    set("HOME").map(|h| h.join(".cache").join("zox"))
}

/// The home directory, which paths are shown from as `~`.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Whether `path` still names the open `file`.
pub fn same_file(path: &Path, file: &std::fs::File) -> std::io::Result<bool> {
    Ok(std::fs::metadata(path).map(|m| m.ino()).ok() == Some(file.metadata()?.ino()))
}

/// The identity disk usage counts a file once by: its device and inode.
pub fn usage_key(_path: &Path, m: &std::fs::Metadata) -> Option<(u64, u64)> {
    Some((m.dev(), m.ino()))
}

/// The disk space a file with metadata `m` takes, as `du` counts it.
pub fn disk_bytes(m: &std::fs::Metadata) -> u64 {
    m.blocks() * 512
}

/// A path from the bytes `as_encoded_bytes` gave: any bytes are a Unix path.
pub fn path_from_bytes(b: Vec<u8>) -> Option<PathBuf> {
    Some(OsString::from_vec(b).into())
}

/// Removes `p` and everything under it.
pub fn remove_dir_all(p: &Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(s: &str) -> Option<OsString> {
        Some(s.into())
    }

    #[test]
    fn the_cache_defaults_to_xdg_then_home() {
        let cache = |x: Option<OsString>, h: Option<OsString>| {
            default_cache(|k| match k {
                "XDG_CACHE_HOME" => x.clone(),
                "HOME" => h.clone(),
                _ => None,
            })
        };
        assert_eq!(cache(some("/x"), some("/h")), Some("/x/zox".into()));
        assert_eq!(cache(some("rel"), some("/h")), Some("/h/.cache/zox".into()));
        assert_eq!(cache(None, some("/h")), Some("/h/.cache/zox".into()));
        assert_eq!(cache(None, None), None);
        assert_eq!(cache(some(""), some("")), None);
    }
}
