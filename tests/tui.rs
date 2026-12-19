//! The live display on a pseudo-terminal, read back through a `vt100` screen.
// The live display runs on a Unix pseudo-terminal here; tests/console.rs covers Windows.
#![cfg(unix)]

use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use zox::output::Printer;
use zox::tui::strip;

mod common;
use common::{command, project, report};

#[allow(dead_code)] // The helper's whole interface; a test may use only part of it.
enum When {
    /// Before the program starts, with no delay.
    Start,
    Output(&'static str),
    File(PathBuf),
    /// The program is stopped (Ctrl+Z).
    Stopped,
    /// The program has ended and the kernel is finishing its exit.
    Exiting,
}

impl When {
    fn holds(&self, out: &[u8], pid: u32) -> bool {
        match self {
            When::Start => true,
            When::Output(s) => out.windows(s.len()).any(|w| w == s.as_bytes()),
            When::File(p) => p.exists(),
            When::Stopped => stat(pid).starts_with('T'),
            // E: macOS, where the process waits there for its terminal to drain.
            When::Exiting => stat(pid).contains(['E', 'Z']),
        }
    }
}

/// The process's state as `ps` shows it: ps, not /proc, since macOS has no /proc.
fn stat(pid: u32) -> String {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// What the terminal, or its user, does to the program.
enum Act {
    Keys(&'static [u8]),
    Signal(i32),
    /// Columns, rows.
    Resize(u16, u16),
}

impl Act {
    fn apply(&self, master: &OwnedFd, pid: u32) {
        match self {
            // SAFETY: writes a buffer of its own length.
            Act::Keys(b) => unsafe {
                libc::write(master.as_raw_fd(), b.as_ptr().cast(), b.len());
            },
            // SAFETY: signals the child this test started.
            Act::Signal(sig) => unsafe {
                libc::kill(pid as i32, *sig);
            },
            &Act::Resize(cols, rows) => {
                let ws = winsize(cols, rows);
                // SAFETY: TIOCSWINSZ reads a winsize.
                unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
            }
        }
    }
}

fn winsize(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

#[allow(dead_code)]
struct Pty {
    out: Vec<u8>,
    snap: Vec<u8>,
    status: ExitStatus,
    echo: bool,
    echo_stalled: Option<bool>,
    cols: u16,
    rows: u16,
    /// When each act happened (`Start` acts: never), and when the program exited.
    acted: Vec<Option<Instant>>,
    exited: Instant,
}

/// Whether the terminal echoes, read through the master: on macOS the slave stops answering once
/// the session it controls ends.
fn echo(fd: RawFd) -> bool {
    // SAFETY: termios is plain data, filled by tcgetattr from a terminal fd.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(fd, &mut t) }, 0);
    t.c_lflag & libc::ECHO != 0
}

/// Waits until the master has output, at most `limit`. select, not poll: macOS's poll has not
/// supported devices such as terminals.
fn readable(master: &OwnedFd, limit: Duration) {
    let fd = master.as_raw_fd();
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: limit.as_micros() as _,
    };
    // SAFETY: fd_set and timeval are plain data; select reads and sets one fd's bit.
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_SET(fd, &mut set);
        let none = std::ptr::null_mut();
        libc::select(fd + 1, &mut set, none, none, &mut tv);
    }
}

/// Everything the master has to give now, without blocking.
fn drain(master: &OwnedFd, out: &mut Vec<u8>) {
    let mut buf = [0u8; 65536];
    loop {
        // SAFETY: reads into a buffer of its own length.
        let n = unsafe { libc::read(master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            return;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
}

/// `program args` on a new pseudo-terminal, as the foreground of its own session (setsid,
/// TIOCSCTTY in pre_exec), with TERM=xterm-256color, CI and the color variables removed, and
/// `env` added. Each of `acts`
/// happens once its `When` holds (100 ms later, in list order; `Start` at once, before the
/// program starts); `snap` is the output up to 300 ms after `snap_at` holds. With `stall`, nothing is read for that long; `echo_stalled` is the echo flag
/// at its end, with the child possibly still blocked. The parent keeps a slave fd, so `echo` is
/// read with tcgetattr after the exit; reading stops 200 ms after the child exits.
#[allow(clippy::too_many_arguments)]
fn pty(
    dir: &Path,
    program: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    size: (u16, u16),
    acts: &[(When, Act)],
    snap_at: Option<When>,
    stall: Option<Duration>,
) -> Pty {
    let (cols, rows) = size;
    let mut ws = winsize(cols, rows);
    let (mut m, mut s) = (0, 0);
    // SAFETY: openpty fills two fds; the name and termios may be null. macOS declares the termios
    // and winsize pointers mut, Linux const; a mut pointer passes for both.
    let (name, termios) = (std::ptr::null_mut(), std::ptr::null_mut());
    let r = unsafe { libc::openpty(&mut m, &mut s, name, termios, &raw mut ws) };
    assert_eq!(r, 0, "openpty failed");
    // SAFETY: both fds were just opened, and nothing else owns them.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    let io = || Stdio::from(slave.try_clone().unwrap());
    let mut cmd = command(program);
    cmd.args(args)
        .current_dir(dir)
        .env("TERM", "xterm-256color")
        .env_remove("CI")
        .envs(env.iter().copied())
        .stdin(io())
        .stdout(io())
        .stderr(io());
    // SAFETY: setsid and ioctl are async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut sent: Vec<bool> = acts.iter().map(|(w, _)| matches!(w, When::Start)).collect();
    for (_, act) in acts.iter().filter(|(w, _)| matches!(w, When::Start)) {
        act.apply(&master, 0);
    }
    let mut child = cmd.spawn().unwrap();
    let pid = child.id();
    drop(cmd);
    // SAFETY: sets a flag on an fd this function owns.
    unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };

    let t0 = Instant::now();
    let stall_end = stall.map(|d| t0 + d);
    let (mut out, mut snap, mut snap_due) = (Vec::new(), None, None);
    let mut due: Vec<Option<Instant>> = acts.iter().map(|_| None).collect();
    let mut acted = due.clone();
    let (mut exited, mut echo_stalled) = (None, None);
    loop {
        let now = Instant::now();
        if now - t0 > Duration::from_secs(60) {
            let _ = child.kill();
            panic!("timed out:\n{}", String::from_utf8_lossy(&out));
        }
        let stalled = stall_end.is_some_and(|e| now < e);
        if stall_end.is_some() && !stalled && echo_stalled.is_none() {
            echo_stalled = Some(echo(master.as_raw_fd()));
        }
        if !stalled {
            drain(&master, &mut out);
        }
        for (i, (when, act)) in acts.iter().enumerate() {
            if due[i].is_none() && when.holds(&out, pid) {
                due[i] = Some(now + Duration::from_millis(100));
            }
            if !sent[i] && due[i].is_some_and(|d| now >= d) {
                act.apply(&master, pid);
                sent[i] = true;
                acted[i] = Some(now);
            }
        }
        if let Some(when) = &snap_at
            && snap.is_none()
        {
            if snap_due.is_none() && when.holds(&out, pid) {
                snap_due = Some(now + Duration::from_millis(300));
            }
            if snap_due.is_some_and(|d| now >= d) {
                snap = Some(out.clone());
            }
        }
        if exited.is_none()
            && let Some(status) = child.try_wait().unwrap()
        {
            exited = Some((status, now));
        }
        if let Some((_, at)) = exited
            && !stalled
            && now - at > Duration::from_millis(200)
        {
            break;
        }
        // Not a sleep: macOS's pty holds about 1 KiB, so a big run would crawl at one buffer per
        // sleep.
        match stalled {
            true => std::thread::sleep(Duration::from_millis(5)),
            false => readable(&master, Duration::from_millis(5)),
        }
    }
    drain(&master, &mut out);
    let (status, exited) = exited.unwrap();
    Pty {
        snap: snap.unwrap_or_default(),
        status,
        echo: echo(master.as_raw_fd()),
        echo_stalled,
        out,
        cols,
        rows,
        acted,
        exited,
    }
}

impl Pty {
    /// The screen `bytes` leave on a `cols`×`rows` terminal: each row with its trailing blanks
    /// trimmed, and the cursor as (row, column).
    fn screen(bytes: &[u8], cols: u16, rows: u16) -> (Vec<String>, (u16, u16)) {
        let size = |n| NonZeroU16::new(n).unwrap();
        let mut p = vt100::Parser::new(size(rows), size(cols), 0);
        p.process(bytes);
        let s = p.screen();
        let lines = s.rows(0, cols).map(|r| r.trim_end().to_string()).collect();
        (lines, s.cursor_position())
    }

    /// The screen at the end, and the index of its last non-empty line.
    fn end(&self) -> (Vec<String>, usize) {
        let (lines, _) = Pty::screen(&self.out, self.cols, self.rows);
        let last = lines.iter().rposition(|l| !l.is_empty()).unwrap_or(0);
        (lines, last)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out).into_owned()
    }
}

fn zox() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_zox"))
}

const OK: &str = "[tool.zox.tasks.ok]\ncommands = [[\"python\", \"-c\", \"print('hi')\"]]\n";

/// `zox ARGS > out` on a terminal, in a locked project with two empty extras and a `[dev]` table
/// that picks one by `flavor`, whose `default` is `default`; `acts` answer the questions.
fn dev_on_a_pty(
    default: &str,
    saved: Option<&str>,
    args: &str,
    acts: &[(When, Act)],
) -> (Pty, TempDir) {
    let dir = project(&format!(
        "[project.optional-dependencies]\na = []\nb = []\n\n[tool.zox.dev]\n\
         extras = [\"{{opt.flavor}}\"]\noptions.flavor = {{ choices = [\"a\", \"b\"], default = {default} }}\n",
    ));
    let locked = std::process::Command::new("uv")
        .args(["lock", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(locked.success());
    if let Some(s) = saved {
        std::fs::create_dir_all(dir.path().join(".zox")).unwrap();
        std::fs::write(dir.path().join(".zox/dev.toml"), s).unwrap();
    }
    // The questions stay on the terminal; the summary goes to the file. The host's uv choices
    // are dropped, or `uv sync` could rebuild the developer's own environment.
    let script = format!(
        "unset UV_PROJECT_ENVIRONMENT UV_PYTHON; exec '{}' {args} > out",
        zox().display()
    );
    let p = pty(
        dir.path(),
        Path::new("sh"),
        &["-c", &script],
        &[],
        (80, 24),
        acts,
        None,
        None,
    );
    (p, dir)
}

fn saved_flavor(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(".zox/dev.toml")).unwrap()
}

#[test]
fn dev_asks_on_the_terminal_when_stdout_is_a_file() {
    let acts = [(When::Output("flavor  "), Act::Keys(b"b\n"))];
    let (p, dir) = dev_on_a_pty("\"a\"", None, "dev --ask", &acts);
    assert!(p.status.success(), "{}", p.text());
    let out = std::fs::read_to_string(dir.path().join("out")).unwrap();
    assert!(out.starts_with("Built "), "{out}");
    assert!(saved_flavor(dir.path()).contains("flavor = \"b\""));
}

#[test]
fn dev_notes_a_bad_saved_answer_before_asking() {
    let acts = [(When::Output("flavor  "), Act::Keys(b"\n"))];
    let (p, dir) = dev_on_a_pty("\"a\"", Some("[options]\nflavor = \"c\"\n"), "dev", &acts);
    assert!(p.status.success(), "{}", p.text());
    let text = zox::tui::plain(&p.text());
    let note = text.find("ignoring the saved answer flavor").expect(&text);
    assert!(
        note < text.find("flavor  [a/b]").expect("question"),
        "{text}"
    );
    assert!(saved_flavor(dir.path()).contains("flavor = \"a\""));
}

#[test]
fn dev_asks_for_an_option_whose_defaults_are_all_unset() {
    let acts = [(When::Output("flavor  "), Act::Keys(b"b\n"))];
    let unset = "[{ env = \"ZOX_TEST_NO_SUCH_VAR\" }]";
    let (p, dir) = dev_on_a_pty(unset, None, "dev", &acts);
    assert!(p.status.success(), "{}", p.text());
    assert!(saved_flavor(dir.path()).contains("flavor = \"b\""));
}

#[test]
fn a_run_on_a_terminal_ends_with_the_closing_line_below_the_erased_block() {
    let dir = project(OK);
    let p = pty(
        dir.path(),
        zox(),
        &["run", "ok"],
        &[],
        (80, 30),
        &[],
        None,
        None,
    );
    assert!(p.status.success(), "{}", p.text());
    assert!(p.text().contains("\x1b[?2026h"), "{}", p.text());
    let (lines, last) = p.end();
    // The end table last; the pass printed no line of its own above it.
    let rule = "─".repeat(79);
    let table = [
        "",
        rule.as_str(),
        "✓ ok        passed",
        "",
        "Summary:    1 passed (total 0:0",
        "Report:     .zox/logs/",
    ];
    for (l, want) in lines[last + 1 - table.len()..=last].iter().zip(table) {
        assert!(l.starts_with(want), "{l:?} is not {want:?}: {lines:#?}");
    }
    let oks = lines.iter().filter(|l| l.starts_with("✓ ok")).count();
    assert_eq!(oks, 1, "{lines:#?}");
    let (_, cursor) = Pty::screen(&p.out, p.cols, p.rows);
    assert_eq!(cursor, (last as u16 + 1, 0), "{lines:#?}");
    assert!(
        !lines.iter().any(|l| l.contains("ctrl+c to stop")),
        "{lines:#?}"
    );
    assert!(p.echo);
}

#[test]
fn plain_output_when_term_is_dumb_ci_is_set_or_verbose() {
    let dir = project(OK);
    let runs = [
        (vec!["run", "ok"], vec![("TERM", "dumb")]),
        (vec!["run", "ok"], vec![("CI", "true")]),
        (vec!["run", "--verbose", "ok"], vec![]),
    ];
    for (args, env) in &runs {
        let p = pty(dir.path(), zox(), args, env, (80, 30), &[], None, None);
        // Read from the screen: on a terminal the prefix is colored.
        let (lines, _) = p.end();
        assert!(
            lines.iter().any(|l| l == "[ok] hi"),
            "{args:?} {env:?}: {lines:#?}"
        );
        assert!(
            !p.text().contains("\x1b[?2026h"),
            "{args:?} {env:?}: {}",
            p.text()
        );
    }
}

#[test]
fn ctrl_c_on_a_terminal_cancels_and_restores_it() {
    let dir = project(
        "[tool.zox.tasks.sleep]\ncommands = [[\"python\", \"-c\", \
         \"open('started','w').close(); import time; time.sleep(30)\"]]\n",
    );
    let started = When::File(dir.path().join("started"));
    let acts = [(started, Act::Keys(b"\x03"))];
    let p = pty(
        dir.path(),
        zox(),
        &["run", "sleep"],
        &[],
        (80, 30),
        &acts,
        None,
        None,
    );
    assert_eq!(p.status.signal(), Some(libc::SIGINT), "{}", p.text());
    assert!(p.text().contains("stopping after Ctrl+C"), "{}", p.text());
    let (lines, last) = p.end();
    assert!(
        lines[last - 1].starts_with("Summary:    1 cancelled"),
        "{lines:#?}"
    );
    assert!(lines[last].starts_with("Report:     "), "{lines:#?}");
    assert!(p.echo);
    assert_eq!(
        report(dir.path())["stop"],
        serde_json::json!({"reason": "signal", "signal": libc::SIGINT})
    );
}

#[test]
fn a_fail_fast_stop_says_why_on_a_terminal() {
    let dir = project(&format!(
        "{}{}",
        py("sleeper", "import time; time.sleep(30)"),
        py("failer", "raise SystemExit(1)")
    ));
    let args = ["run", "--fail-fast", "--parallel", "2", "sleeper", "failer"];
    let p = pty(dir.path(), zox(), &args, &[], (80, 30), &[], None, None);
    assert_eq!(p.status.code(), Some(1), "{}", p.text());
    let text = p.text();
    assert!(
        text.contains("stopping after failer failed (--fail-fast)"),
        "{text}"
    );
    // The user did not ask it to stop, so there is nothing to press again.
    assert!(!text.contains("ctrl+c again"), "{text}");
    assert_eq!(
        report(dir.path())["stop"],
        serde_json::json!({"reason": "fail_fast", "task": "failer"})
    );
}

/// Runs `panic_child` on a pseudo-terminal, in `mode`.
fn panic_child_on_a_pty(mode: &str, stall: Option<Duration>) -> Pty {
    let me = std::env::current_exe().unwrap();
    let dir = tempfile::TempDir::new().unwrap();
    let args = [
        "--exact",
        "panic_child",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ];
    let env = [("ZOX_TUI_PANIC_CHILD", mode)];
    pty(dir.path(), &me, &args, &env, (80, 24), &[], None, stall)
}

#[test]
fn a_panic_erases_the_block_and_restores_the_terminal() {
    let p = panic_child_on_a_pty("1", None);
    let (lines, _) = p.end();
    assert!(lines.iter().any(|l| l.contains("boom")), "{lines:#?}");
    assert!(
        !lines.iter().any(|l| l.contains("ctrl+c to stop")),
        "{lines:#?}"
    );
    assert!(p.echo);
}

#[test]
fn a_panic_with_a_stalled_terminal_restores_echo_first() {
    let p = panic_child_on_a_pty("stalled", Some(Duration::from_secs(2)));
    assert_eq!(p.echo_stalled, Some(true));
    assert!(!p.status.success());
}

/// Run by the two panic tests on a pseudo-terminal: draws the block, then panics.
#[test]
#[ignore]
fn panic_child() {
    let Ok(mode) = std::env::var("ZOX_TUI_PANIC_CHILD") else {
        return;
    };
    let p = Printer::live(&[("t".into(), "/tmp/t.log".into())], false, 5, false);
    p.started("t");
    if mode == "stalled" {
        let line = "x".repeat(99);
        for _ in 0..200_000 {
            p.note(&line);
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    if mode == "stalled" {
        panic!("boom");
    }
    // The display keeps its thread a while after the panic hook has run, as zox does while the
    // panic unwinds: it must not take the terminal back.
    let _ = std::thread::spawn(|| panic!("boom")).join();
    std::thread::sleep(Duration::from_millis(200));
    std::process::exit(101);
}

#[test]
fn an_error_after_the_first_frame_restores_the_terminal() {
    let dir = project(OK);
    // Not on PATH (an absolute path would be "cannot run uv"); wide enough for one line.
    let env = [("ZOX_UV_BIN", "zox-test-no-such-uv")];
    let p = pty(
        dir.path(),
        zox(),
        &["run", "ok"],
        &env,
        (200, 24),
        &[],
        None,
        None,
    );
    assert_eq!(p.status.code(), Some(2), "{}", p.text());
    let (lines, last) = p.end();
    assert!(lines[last].contains("uv not found"), "{lines:#?}");
    assert!(
        !lines.iter().any(|l| l.contains("ctrl+c to stop")),
        "{lines:#?}"
    );
    assert!(p.echo);
}

#[test]
fn a_paused_terminal_holds_up_neither_the_run_nor_ctrl_c() {
    let dir = project(
        "[tool.zox.tasks.sleep]\ncommands = [[\"python\", \"-c\", \
         \"open('started','w').close(); import time; time.sleep(30)\"]]\n",
    );
    // Ctrl+S before zox writes anything: every write to the terminal blocks from the start.
    // Ctrl+Q once zox has ended: on macOS a session leader's exit waits for its terminal to
    // drain, and zox leads its session here, as a shell would in use.
    let acts = [
        (When::Start, Act::Keys(b"\x13")),
        (
            When::File(dir.path().join("started")),
            Act::Signal(libc::SIGINT),
        ),
        (When::Exiting, Act::Keys(b"\x11")),
    ];
    let p = pty(
        dir.path(),
        zox(),
        &["run", "sleep"],
        &[],
        (80, 24),
        &acts,
        None,
        None,
    );
    assert_eq!(p.status.signal(), Some(libc::SIGINT), "{}", p.text());
    assert!(p.echo);
}

#[test]
fn a_stop_signal_during_the_uv_probe_ends_the_run() {
    let dir = project(OK);
    let uv = dir.path().join("slow-uv");
    std::fs::write(&uv, "#!/bin/sh\necho $$ > probing\nexec sleep 15\n").unwrap();
    std::fs::set_permissions(&uv, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let env = [("ZOX_UV_BIN", uv.to_str().unwrap())];
    let acts = [(
        When::File(dir.path().join("probing")),
        Act::Signal(libc::SIGTERM),
    )];
    let t0 = Instant::now();
    let p = pty(
        dir.path(),
        zox(),
        &["run", "ok"],
        &env,
        (80, 24),
        &acts,
        None,
        None,
    );
    assert!(t0.elapsed() < Duration::from_secs(10), "{}", p.text());
    assert_eq!(p.status.signal(), Some(libc::SIGTERM), "{}", p.text());
    assert!(p.echo);
    let probe: i32 = std::fs::read_to_string(dir.path().join("probing"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only asks whether the process exists.
    assert_ne!(unsafe { libc::kill(probe, 0) }, 0, "the probe outlived zox");
}

#[test]
fn resizing_while_suspended_erases_nothing_above_the_block() {
    let dir = project(
        "[tool.zox.tasks.quick]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n\
         [tool.zox.tasks.slow]\ndepends_on = [\"quick\"]\ncommands = [[\"python\", \"-c\", \
         \"import time; time.sleep(0.5); open('started','w').close(); time.sleep(3)\"]]\n",
    );
    // Ctrl+Z erases the block; while zox is stopped the terminal narrows, so the block's lines
    // would have wrapped to twice the rows, had they still been on screen.
    let acts = [
        (When::File(dir.path().join("started")), Act::Keys(b"\x1a")),
        (When::Stopped, Act::Resize(50, 24)),
        (When::Stopped, Act::Signal(libc::SIGCONT)),
    ];
    let args = ["run", "quick", "slow"];
    let p = pty(dir.path(), zox(), &args, &[], (80, 24), &acts, None, None);
    assert!(p.status.success(), "{}", p.text());
    let (lines, _) = p.end();
    assert!(lines.iter().any(|l| l.starts_with("✓ quick")), "{lines:#?}");
}

#[test]
fn ctrl_z_stops_the_tasks_with_zox_and_resumes_them() {
    // Each task has its own process group, which the terminal's Ctrl+Z does not reach.
    for args in [&["run", "slow"][..], &["run", "--verbose", "slow"]] {
        let script = "import os, time; open('pid', 'w').write(str(os.getpid())); time.sleep(2)";
        let dir = project(&py("slow", script));
        let pidfile = dir.path().join("pid");
        let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let watch = std::thread::spawn({
            let (pidfile, running) = (pidfile.clone(), running.clone());
            move || {
                while running.load(std::sync::atomic::Ordering::SeqCst) {
                    let pid = std::fs::read_to_string(&pidfile).ok();
                    if let Some(pid) = pid.and_then(|s| s.parse().ok())
                        && When::Stopped.holds(&[], pid)
                    {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                false
            }
        });
        let acts = [
            (When::File(pidfile), Act::Keys(b"\x1a")),
            (When::Stopped, Act::Signal(libc::SIGCONT)),
        ];
        let p = pty(dir.path(), zox(), args, &[], (80, 24), &acts, None, None);
        running.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(
            p.acted.iter().all(Option::is_some),
            "{args:?}: {}",
            p.text()
        );
        assert!(p.status.success(), "{args:?}: {}", p.text());
        assert!(
            watch.join().unwrap(),
            "{args:?}: the task ran on while zox was stopped"
        );
    }
}

/// An independent task, so two of a plan's nodes can run at once and it is not streamed.
const NOP: &str = "[tool.zox.tasks.nop]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n";

/// A task `id` running the Python `script`, which holds no `'''`.
fn py(id: &str, script: &str) -> String {
    format!("[tool.zox.tasks.{id}]\ncommands = [[\"python\", \"-c\", '''{script}''']]\n")
}

/// Every line `out` wrote, as a terminal would show it before any later erase.
fn plain_lines(out: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(out)
        .split("\r\n")
        .map(strip)
        .collect()
}

#[test]
fn a_running_task_shows_its_program_and_its_last_lines() {
    let script = "[print('line %d' % i, flush=True) for i in range(8)]; import time; time.sleep(3)";
    let dir = project(&format!("{NOP}{}", py("ok", script)));
    let snap = Some(When::Output("line 7"));
    let p = pty(dir.path(), zox(), &["run"], &[], (80, 30), &[], snap, None);
    let (lines, _) = Pty::screen(&p.snap, 80, 30);
    let row = lines
        .iter()
        .position(|l| l.contains("ok") && l.contains("running python"))
        .unwrap_or_else(|| panic!("{lines:#?}\n{}", p.text()));
    let tail: Vec<String> = (3..8).map(|i| format!("  line {i}")).collect();
    assert_eq!(lines[row + 1..row + 6], tail, "{lines:#?}");
    assert!(
        lines[row + 6..].iter().any(|l| l.contains("1 running")),
        "{lines:#?}"
    );
}

#[test]
fn a_failure_shows_its_command_output_then_a_recap() {
    let dir = project(&format!(
        "{NOP}[tool.zox.tasks.fail]\ncommands = [[\"python\", \"-c\", \"print('setup ok')\"], \
         [\"python\", \"-c\", \"print('boom'); raise SystemExit(3)\"]]\n\
         [tool.zox.tasks.after]\ndepends_on = [\"fail\"]\ncommands = [[\"python\", \"-c\", \"pass\"]]\n"
    ));
    let p = pty(dir.path(), zox(), &["run"], &[], (80, 40), &[], None, None);
    assert_eq!(p.status.code(), Some(1), "{}", p.text());
    let (lines, last) = p.end();
    let head = lines
        .iter()
        .position(|l| l.starts_with("✗ fail") && l.contains("exit 3") && l.contains("─"))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    let command = r"$ python -c 'print('\''boom'\''); raise SystemExit(3)'";
    assert_eq!(lines[head + 1], command, "{lines:#?}");
    assert_eq!(lines[head + 2], "boom", "{lines:#?}");
    for gone in ["setup ok", "Resolved", "failed (exit code 3)"] {
        assert!(
            !lines.iter().any(|l| l.contains(gone)),
            "{gone}: {lines:#?}"
        );
    }
    // Then the end table: a rule, the pass, the blocked task, then the failure and its log.
    let rule = lines
        .iter()
        .position(|l| l.starts_with("───"))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    assert_eq!(lines[rule - 1], "", "{lines:#?}");
    assert!(lines[rule + 1].starts_with("✓ nop"), "{lines:#?}");
    let blocked = rule + 2;
    assert!(
        lines[blocked].starts_with("⊘ after") && lines[blocked].contains("blocked (by fail)"),
        "{lines:#?}"
    );
    let recap = blocked + 1;
    assert!(
        lines[recap].starts_with("✗ fail") && lines[recap].contains("failed (exit 3)"),
        "{lines:#?}"
    );
    assert!(
        lines[recap + 1]
            .trim_start()
            .starts_with("└─ log: .zox/logs/"),
        "{lines:#?}"
    );
    assert!(head < rule && recap + 4 == last, "{lines:#?}");
    assert_eq!(lines[recap + 2], "", "{lines:#?}");
    assert!(
        lines[recap + 3].starts_with("Summary:    1 passed, 1 failed, 1 blocked (total "),
        "{lines:#?}"
    );
    assert!(
        lines[recap + 4].starts_with("Report:     .zox/logs/"),
        "{lines:#?}"
    );
}

/// `big` prints `n` lines of 99 `x`s, then `after 0` to `after 199` over 2 s, while its log
/// stops at `kib` KiB with a failed write in place of a signal; beside it, `bad` prints
/// `marker-7` and exits 3. Every line of big's reaches the terminal once, prefixed, in order.
fn log_fails(n: usize, kib: usize, rows: u16) -> Pty {
    let script = format!(
        "import time; [print('x' * 99) for _ in range({n})]; \
         [print('after %d' % i, flush=True) or time.sleep(0.01) for i in range(200)]"
    );
    let bad = py("bad", "print('mark' + 'er-%d' % 7); raise SystemExit(3)");
    let dir = project(&format!("{NOP}{}{bad}", py("big", &script)));
    let bash = format!(r#"ulimit -f {kib}; trap "" XFSZ; exec "$0" run"#);
    let args = ["-c", bash.as_str(), zox().to_str().unwrap()];
    let env = [("NO_COLOR", "1")];
    let p = pty(
        dir.path(),
        Path::new("/bin/bash"),
        &args,
        &env,
        (80, rows),
        &[],
        None,
        None,
    );
    assert_eq!(p.status.code(), Some(1), "{}", p.text());
    let big: Vec<String> = plain_lines(&p.out)
        .into_iter()
        .filter(|l| l.starts_with("[big] x") || l.starts_with("[big] after"))
        .collect();
    let want: Vec<String> = std::iter::repeat_n(format!("[big] {}", "x".repeat(99)), n)
        .chain((0..200).map(|i| format!("[big] after {i}")))
        .collect();
    assert!(
        big == want,
        "{} of big's lines shown, {} wanted",
        big.len(),
        want.len()
    );
    p
}

#[test]
fn a_log_write_failure_streams_the_whole_output() {
    let p = log_fails(2000, 64, 30);
    let (lines, _) = p.end();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("log incomplete: File too large")),
        "{lines:#?}"
    );
    let recap = lines
        .iter()
        .position(|l| l.starts_with("✗ big") && l.contains("failed (log write failed)"))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    let log = lines[recap + 1].trim_start();
    assert!(
        log.starts_with("└─ log: .zox/logs/") && log.ends_with(" (incomplete)"),
        "{lines:#?}"
    );
}

#[test]
fn nothing_shown_while_the_block_was_not_is_shown_again() {
    // One row: too small for the block, so every line shows as it comes, and the end replays
    // no failure's output.
    let p = log_fails(2000, 64, 1);
    let markers = plain_lines(&p.out)
        .iter()
        .filter(|l| *l == "[bad] marker-7" || *l == "marker-7")
        .count();
    assert_eq!(markers, 1, "{}", p.text());
}

#[test]
fn a_log_that_fails_past_the_backlog_still_streams_every_line() {
    // 18 MiB of log, more than the 16 MiB of output that may wait for the terminal.
    log_fails(200_000, 18 << 10, 30);
}

#[test]
fn tools_are_asked_for_color_when_zox_colors() {
    let show = "import os; print(*(os.environ.get(k) for k in ['FORCE_COLOR', 'CLICOLOR_FORCE', 'PY_COLORS']))";
    let runs = [
        ("", vec![], "1 1 1"),
        ("", vec![("NO_COLOR", "1")], "None None None"),
        ("env = { FORCE_COLOR = \"0\" }\n", vec![], "0 1 1"),
    ];
    for (task_env, env, want) in runs {
        let dir = project(&format!(
            "{NOP}[tool.zox.tasks.env]\n{task_env}commands = [[\"python\", \"-c\", \"{show}\"]]\n"
        ));
        let p = pty(dir.path(), zox(), &["run"], &env, (80, 30), &[], None, None);
        assert!(p.status.success(), "{}", p.text());
        let r = report(dir.path());
        let t = r["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "env")
            .unwrap();
        let log = std::fs::read_to_string(t["log"].as_str().unwrap()).unwrap();
        assert!(log.contains(want), "{env:?} {task_env}: {log}");
    }
}

#[test]
fn prefixes_shorten_ids_on_a_terminal_and_keep_them_whole_in_ci() {
    let id = "a-task-name-much-longer-than-a-third-of-the-terminal";
    let dir = project(&py(id, "print('hi')"));
    for (env, whole) in [(vec![], false), (vec![("CI", "true")], true)] {
        let p = pty(
            dir.path(),
            zox(),
            &["run", "--verbose"],
            &env,
            (100, 30),
            &[],
            None,
            None,
        );
        assert!(p.status.success(), "{}", p.text());
        let text = plain_lines(&p.out).join("\n");
        assert_eq!(
            text.contains(&format!("[{id}] hi")),
            whole,
            "{env:?}: {text}"
        );
        assert!(text.contains("] hi"), "{env:?}: {text}");
        // The end table shows the ID as the prefixes do.
        assert_eq!(
            text.contains(&format!("✓ {id}  passed")),
            whole,
            "{env:?}: {text}"
        );
    }
}

#[test]
fn tools_and_the_end_table_take_the_terminals_width_and_80_in_ci() {
    let show = "import os; print('COLUMNS=' + str(os.environ.get('COLUMNS')))";
    // The block is drawn at 99 of 100 columns, and indents its tails 2 of those; plain mode's
    // `[env] ` prefix takes 6; a task streamed alone takes them all.
    let runs = [
        (vec!["run"], vec![], "", "COLUMNS=97", 99),
        (vec!["run", "env"], vec![], "", "COLUMNS=99", 99),
        (vec!["run", "--verbose"], vec![], "", "COLUMNS=93", 99),
        (vec!["run"], vec![("CI", "true")], "", "COLUMNS=None", 79),
        (
            vec!["run"],
            vec![],
            "env = { COLUMNS = \"120\" }\n",
            "COLUMNS=120",
            99,
        ),
        // It has the terminal itself, and follows its resizes.
        (
            vec!["run"],
            vec![],
            "interactive = true\n",
            "COLUMNS=None",
            99,
        ),
    ];
    for (args, env, task_env, want, rule) in runs {
        let dir = project(&format!(
            "{NOP}[tool.zox.tasks.env]\n{task_env}commands = [[\"python\", \"-c\", \"{show}\"]]\n"
        ));
        let p = pty(dir.path(), zox(), &args, &env, (100, 30), &[], None, None);
        assert!(p.status.success(), "{}", p.text());
        let r = report(dir.path());
        let t = r["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "env")
            .unwrap();
        let log = std::fs::read_to_string(t["log"].as_str().unwrap()).unwrap();
        // An interactive task writes to the terminal, not its log.
        let seen = format!("{log}{}", p.text());
        assert!(seen.contains(want), "{args:?} {env:?} {task_env}: {seen}");
        let (lines, _) = p.end();
        let drawn = lines
            .iter()
            .find(|l| !l.is_empty() && l.chars().all(|c| c == '─'))
            .map(|l| l.chars().count());
        assert_eq!(drawn, Some(rule), "{args:?} {env:?} {task_env}: {lines:#?}");
    }
}

#[test]
fn a_stalled_terminal_does_not_hold_the_exit() {
    let big = "import sys; [print('x' * 99) for _ in range(200000)]; \
               open('big-done', 'w').close(); sys.exit(1)";
    let slow = "import os, time\nwhile not os.path.exists('big-done'): time.sleep(0.05)\n\
                open('started', 'w').close(); time.sleep(30)";
    let dir = project(&format!("{NOP}{}{}", py("big", big), py("slow", slow)));
    // The end of the run then replays big's output into a terminal nobody reads.
    let acts = [(
        When::File(dir.path().join("started")),
        Act::Signal(libc::SIGINT),
    )];
    let args = ["run", "--parallel", "2"];
    let stall = Some(Duration::from_secs(10));
    let p = pty(dir.path(), zox(), &args, &[], (80, 30), &acts, None, stall);
    let signalled = p.acted[0].expect("the run reached the signal");
    let took = p.exited - signalled;
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert!(p.echo);
}

#[test]
fn a_long_failure_replays_in_full_from_the_log() {
    let long = "import sys; [print('n %d' % i) for i in range(20000)]; sys.exit(1)";
    let dir = project(&format!("{NOP}{}", py("long", long)));
    let p = pty(dir.path(), zox(), &["run"], &[], (80, 30), &[], None, None);
    assert_eq!(p.status.code(), Some(1), "{}", p.text());
    let lines = plain_lines(&p.out);
    // The end's failure header: the recap row after the output has no rule.
    let head = lines
        .iter()
        .rposition(|l| l.starts_with("✗ long") && l.contains("─"))
        .unwrap_or_else(|| panic!("{}", p.text()));
    assert!(lines[head + 1].starts_with("$ "), "{}", lines[head + 1]);
    let want: Vec<String> = (0..20000).map(|i| format!("n {i}")).collect();
    let got: Vec<&String> = lines[head + 2..].iter().take(20000).collect();
    assert!(
        got.iter().copied().eq(want.iter()),
        "{:#?}",
        &got[..got.len().min(5)]
    );
}

#[test]
fn one_task_streams_its_whole_output_after_its_command_line() {
    let dir = project(&py("ok", "[print('line %d' % i) for i in range(40)]"));
    let p = pty(dir.path(), zox(), &["run"], &[], (80, 24), &[], None, None);
    assert!(p.status.success(), "{}", p.text());
    let lines = plain_lines(&p.out);
    let head = lines.iter().position(|l| l == "▸ ok");
    let head = head.unwrap_or_else(|| panic!("{}", p.text()));
    let command = lines[head..]
        .iter()
        .position(|l| l.starts_with("$ python -c"));
    let command = head + command.unwrap_or_else(|| panic!("{}", p.text()));
    let got: Vec<&String> = lines[command..]
        .iter()
        .filter(|l| l.starts_with("line "))
        .collect();
    let want: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
    assert!(got.iter().copied().eq(want.iter()), "{got:#?}");
    assert!(
        !lines.iter().any(|l| l.starts_with("  line")),
        "{}",
        p.text()
    );
    let (screen, last) = p.end();
    assert!(
        screen[last - 1].starts_with("Summary:    1 passed"),
        "{screen:#?}"
    );
    assert!(screen[last - 3].starts_with("✓ ok"), "{screen:#?}");
    // Only the end table lists the pass.
    let oks = screen.iter().filter(|l| l.starts_with("✓ ok")).count();
    assert_eq!(oks, 1, "{screen:#?}");
}

#[test]
fn a_streamed_failure_shows_once_and_ends_in_the_recap() {
    let tasks = format!(
        "{}{}",
        py("fail", "print('boom'); raise SystemExit(3)"),
        py("ok", "pass")
    );
    let dir = project(&tasks);
    let args = ["run", "--parallel", "1"];
    let p = pty(dir.path(), zox(), &args, &[], (80, 24), &[], None, None);
    assert_eq!(p.status.code(), Some(1), "{}", p.text());
    // The command line holds the word too.
    let booms = plain_lines(&p.out).iter().filter(|l| *l == "boom").count();
    assert_eq!(booms, 1, "{}", p.text());
    let (screen, last) = p.end();
    // No failure header: the output is above already.
    let ruled = |l: &String| l.starts_with('✗') && l.contains('─');
    assert!(!screen.iter().any(ruled), "{screen:#?}");
    let end = [
        "───",
        "✓ ok",
        "✗ fail      failed (exit 3)",
        "            └─ log: .zox/logs/",
        "",
        "Summary:    1 passed, 1 failed (total ",
        "Report:     .zox/logs/",
    ];
    for (l, want) in screen[last + 1 - end.len()..=last].iter().zip(end) {
        assert!(l.starts_with(want), "{l:?} is not {want:?}: {screen:#?}");
    }
    assert_eq!(screen[last - end.len()], "", "{screen:#?}");
}
