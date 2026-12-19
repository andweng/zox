//! The live display and Ctrl+C in a Windows console, driven through a pseudo console and read
//! back through a `vt100` screen.
#![cfg(windows)]

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

#[allow(dead_code)]
mod common;
use common::{LOGS, alive, lone, project, report};

/// The exit code of a console program ended by Ctrl+C.
const CTRL_C_EXIT: u32 = 0xC000_013A;

/// zox running in a pseudo console of its own, its output collected as it comes: a pseudo
/// console stops when nobody reads it.
struct Console {
    pc: HPCON,
    input: File,
    process: HANDLE,
    out: Arc<Mutex<Vec<u8>>>,
    reader: Option<std::thread::JoinHandle<()>>,
    cols: u16,
    rows: u16,
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// This process's environment for zox, as a sorted UTF-16 block: no variable that changes how
/// zox draws or colors, and the test's own cache.
fn environment() -> Vec<u16> {
    let dropped = [
        "NO_COLOR",
        "FORCE_COLOR",
        "CLICOLOR_FORCE",
        "PY_COLORS",
        "COLUMNS",
        "TERM",
        "CI",
        "ZOX_CACHE_DIR",
    ];
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| !dropped.iter().any(|d| k.eq_ignore_ascii_case(d)))
        .collect();
    vars.push(("ZOX_CACHE_DIR".into(), common::CACHE.into()));
    vars.sort_by_key(|(k, _)| k.to_ascii_uppercase());
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// Starts `zox args` in `dir` on a `cols`×`rows` pseudo console.
/// `ponytail:` joins `args` with spaces unquoted; quote them if a test needs one with a space.
fn console(dir: &Path, args: &[&str], cols: i16, rows: i16) -> Console {
    // SAFETY: each handle is checked as it is made and owned by `Console` or closed here; the
    // attribute list lives in `attrs` until `CreateProcessW` has used it.
    unsafe {
        let (mut in_read, mut in_write) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut out_read, mut out_write) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_ne!(
            CreatePipe(&mut in_read, &mut in_write, std::ptr::null(), 0),
            0
        );
        assert_ne!(
            CreatePipe(&mut out_read, &mut out_write, std::ptr::null(), 0),
            0
        );
        let mut pc: HPCON = 0;
        let size = COORD { X: cols, Y: rows };
        let hr = CreatePseudoConsole(size, in_read, out_write, 0, &mut pc);
        assert_eq!(hr, 0, "CreatePseudoConsole: {hr:#x}");
        // The pseudo console holds its own copies.
        CloseHandle(in_read);
        CloseHandle(out_write);

        let out = Arc::new(Mutex::new(Vec::new()));
        let (sink, mut from) = (out.clone(), File::from_raw_handle(out_read));
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });

        let mut len = 0;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut len);
        let mut attrs = vec![0u8; len];
        let list = attrs.as_mut_ptr().cast();
        assert_ne!(InitializeProcThreadAttributeList(list, 1, 0, &mut len), 0);
        assert_ne!(
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                pc as *const _,
                std::mem::size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            ),
            0
        );
        let mut si: STARTUPINFOEXW = std::mem::zeroed();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        // Otherwise zox can inherit this test's own redirected output instead of the console's.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        si.lpAttributeList = list;
        let line = format!("\"{}\" {}", env!("CARGO_BIN_EXE_zox"), args.join(" "));
        let mut line = wide(OsStr::new(&line));
        let env = environment();
        let cwd = wide(dir.as_os_str());
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        // A child inherits "ignore Ctrl+C" from its parent, and SSH and CI runners start tests
        // with it set; a terminal starts zox with it clear.
        SetConsoleCtrlHandler(None, 0);
        let ok = CreateProcessW(
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        );
        assert_ne!(ok, 0, "CreateProcessW: {}", std::io::Error::last_os_error());
        DeleteProcThreadAttributeList(list);
        CloseHandle(pi.hThread);
        Console {
            pc,
            input: File::from_raw_handle(in_write),
            process: pi.hProcess,
            out,
            reader: Some(reader),
            cols: cols as u16,
            rows: rows as u16,
        }
    }
}

impl Console {
    fn type_keys(&self, b: &[u8]) {
        (&self.input).write_all(b).unwrap();
    }

    /// zox's exit code, once it has exited within `limit` and all it drew has been read.
    fn wait(&mut self, limit: Duration) -> u32 {
        let code = self.exited(limit);
        self.close();
        code
    }

    /// zox's exit code, once it has exited within `limit`, with the console still open.
    fn exited(&self, limit: Duration) -> u32 {
        // SAFETY: the process handle is open until `Console` drops.
        let waited = unsafe { WaitForSingleObject(self.process, limit.as_millis() as u32) };
        assert_eq!(
            waited,
            WAIT_OBJECT_0,
            "zox still running after {limit:?}:\n{}",
            self.text()
        );
        let mut code = 0;
        // SAFETY: as above.
        assert_ne!(unsafe { GetExitCodeProcess(self.process, &mut code) }, 0);
        code
    }

    /// Ends the pseudo console, which flushes what is left of its output and closes the pipe.
    fn close(&mut self) {
        if let Some(reader) = self.reader.take() {
            // SAFETY: the pseudo console is open, and only closed here.
            unsafe { ClosePseudoConsole(self.pc) };
            let _ = reader.join();
        }
    }

    fn screen(&self) -> vt100::Parser {
        let size = |n| NonZeroU16::new(n).unwrap();
        let mut p = vt100::Parser::new(size(self.rows), size(self.cols), 0);
        p.process(&self.out.lock().unwrap());
        p
    }

    /// The screen's rows with trailing blanks trimmed, and the index of its last non-empty one.
    fn end(&self) -> (Vec<String>, usize) {
        let p = self.screen();
        let lines: Vec<String> = p
            .screen()
            .rows(0, self.cols)
            .map(|r| r.trim_end().to_string())
            .collect();
        let last = lines.iter().rposition(|l| !l.is_empty()).unwrap_or(0);
        (lines, last)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
    }

    /// The pid a task wrote to `file`, once it has.
    fn pid_in(&self, file: &Path) -> u32 {
        let start = Instant::now();
        loop {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                return pid;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "no pid in {}:\n{}",
                file.display(),
                self.text()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: the process handle is open; ending an exited process does nothing.
        unsafe {
            TerminateProcess(self.process, 1);
            WaitForSingleObject(self.process, 5000);
        }
        self.close();
        // SAFETY: as above, and closed only here.
        unsafe { CloseHandle(self.process) };
    }
}

/// Whether `pid` ends within two seconds.
fn gone(pid: u32) -> bool {
    let start = Instant::now();
    while alive(pid) {
        if start.elapsed() > Duration::from_secs(2) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn py(id: &str, script: &str) -> String {
    format!("[tool.zox.tasks.{id}]\ncommands = [[\"python\", \"-c\", '''{script}''']]\n")
}

const OK: &str = "[tool.zox.tasks.ok]\ncommands = [[\"python\", \"-c\", \"print('hi')\"]]\n";

/// A task that writes its pid to `pid`, then sleeps.
const SLEEP: &str = "import os, time
open('pid', 'w').write(str(os.getpid()))
time.sleep(60)";

#[test]
fn a_run_in_a_console_draws_and_ends_with_the_closing_line() {
    let dir = project(OK);
    let mut c = console(dir.path(), &["run", "ok"], 80, 30);
    assert_eq!(c.wait(Duration::from_secs(120)), 0, "{}", c.text());
    let (lines, last) = c.end();
    // The end table last; the pass printed no line of its own above it.
    let (rule, saved) = ("─".repeat(79), format!("Report:     {LOGS}"));
    let table = [
        "",
        rule.as_str(),
        "✓ ok        passed",
        "",
        "Summary:    1 passed (total 0:0",
        saved.as_str(),
    ];
    for (l, want) in lines[last + 1 - table.len()..=last].iter().zip(table) {
        assert!(l.starts_with(want), "{l:?} is not {want:?}: {lines:#?}");
    }
    let oks = lines.iter().filter(|l| l.starts_with("✓ ok")).count();
    assert_eq!(oks, 1, "{lines:#?}");
    assert_eq!(
        c.screen().screen().cursor_position(),
        (last as u16 + 1, 0),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("ctrl+c to stop")),
        "{lines:#?}"
    );
}

#[test]
fn ctrl_c_in_a_console_cancels_and_python_sees_keyboard_interrupt() {
    let script = "import os, time
try:
    open('pid', 'w').write(str(os.getpid()))
    time.sleep(60)
except KeyboardInterrupt:
    open('seen', 'w').close()
    raise";
    let dir = project(&py("sleep", script));
    let mut c = console(dir.path(), &["run", "sleep"], 80, 30);
    c.pid_in(&dir.path().join("pid"));
    c.type_keys(b"\x03");
    let limit = zox::proc::GRACE + Duration::from_secs(5);
    assert_eq!(c.wait(limit), CTRL_C_EXIT, "{}", c.text());
    let r = report(dir.path());
    assert_eq!(
        r["stop"],
        serde_json::json!({"reason": "signal", "signal": 2})
    );
    assert_eq!(r["tasks"][0]["outcome"], "cancelled", "{r:#}");
    assert!(dir.path().join("seen").exists(), "{}", c.text());
}

#[test]
fn a_second_ctrl_c_kills_at_once() {
    let script = "import os, signal, time
signal.signal(signal.SIGINT, signal.SIG_IGN)
open('pid', 'w').write(str(os.getpid()))
time.sleep(60)";
    let dir = project(&py("stubborn", script));
    let mut c = console(dir.path(), &["run", "stubborn"], 80, 30);
    let pid = c.pid_in(&dir.path().join("pid"));
    c.type_keys(b"\x03");
    let first = Instant::now();
    std::thread::sleep(Duration::from_millis(500));
    assert!(alive(pid), "the first Ctrl+C left no grace: {}", c.text());
    c.type_keys(b"\x03");
    let limit = (zox::proc::GRACE / 2).saturating_sub(first.elapsed());
    assert_eq!(c.wait(limit), CTRL_C_EXIT, "{}", c.text());
    assert!(gone(pid), "{pid} outlived zox");
}

#[test]
fn the_cursor_comes_back_after_ctrl_c() {
    let dir = project(&py("sleep", SLEEP));
    let mut c = console(dir.path(), &["run", "sleep"], 80, 30);
    c.pid_in(&dir.path().join("pid"));
    c.type_keys(b"\x03");
    c.wait(zox::proc::GRACE + Duration::from_secs(5));
    let text = c.text();
    let hidden = text
        .rfind("\x1b[?25l")
        .expect("the cursor was never hidden");
    assert!(text[hidden..].contains("\x1b[?25h"), "{text:?}");
}

#[test]
fn leftovers_get_their_grace_when_the_command_exits_first_on_ctrl_c() {
    // The command ends the instant Ctrl+C arrives, from the handler thread as a native program's
    // default handler does; its child needs a second to clean up. Whether zox sees the command
    // end or its own Ctrl+C first is a race, so several rounds.
    let script = r#"import ctypes, os, subprocess, sys, time
k = ctypes.windll.kernel32
quit = ctypes.WINFUNCTYPE(ctypes.c_int, ctypes.c_ulong)(lambda event: k.ExitProcess(1))
k.SetConsoleCtrlHandler(quit, True)
subprocess.Popen([sys.executable, "-c", "import time\nopen('ready', 'w').close()\ntry:\n    time.sleep(60)\nexcept KeyboardInterrupt:\n    time.sleep(1)\n    open('cleaned', 'w').close()"])
while not os.path.exists("ready"):
    time.sleep(0.05)
open("pid", "w").write(str(os.getpid()))
time.sleep(60)"#;
    for round in 1..=3 {
        let dir = project(&py("quick", script));
        let mut c = console(dir.path(), &["run", "quick"], 80, 30);
        c.pid_in(&dir.path().join("pid"));
        c.type_keys(b"\x03");
        c.wait(zox::proc::GRACE + Duration::from_secs(5));
        assert!(
            dir.path().join("cleaned").exists(),
            "round {round}: the child was ended before its grace: {}",
            c.text()
        );
    }
}

#[test]
fn nothing_started_is_left_after_ctrl_c() {
    let script = r#"import subprocess, sys, time
subprocess.Popen([sys.executable, "-c", "import os, signal, time; signal.signal(signal.SIGINT, signal.SIG_IGN); open('pid', 'w').write(str(os.getpid())); time.sleep(60)"])
time.sleep(60)"#;
    let dir = project(&py("parent", script));
    let c = console(dir.path(), &["run", "parent"], 80, 30);
    let grandchild = c.pid_in(&dir.path().join("pid"));
    c.type_keys(b"\x03");
    c.exited(zox::proc::GRACE + Duration::from_secs(5));
    // Before the console closes: closing it ends whatever is still attached, job or no job.
    assert!(gone(grandchild), "{grandchild} outlived zox");
}

/// A Node task `id` on Node 24.24.0 with `npm` (TOML list items) and `commands` (a TOML list).
fn node(id: &str, npm: &str, commands: &str) -> String {
    format!(
        "[tasks.{id}]\nruntime = \"node\"\nnode = \"24.24.0\"\nnpm = [{npm}]\ncommands = {commands}\n"
    )
}

#[test]
fn node_task_runs_cmd_shim_with_awkward_args() {
    let dir = lone(&node(
        "md",
        r#""markdownlint-cli2@0.25.0""#,
        r#"[["markdownlint-cli2", "a b.md", "100%.md"]]"#,
    ));
    for f in ["a b.md", "100%.md"] {
        std::fs::write(dir.path().join(f), "# T\n").unwrap();
    }
    let mut c = console(dir.path(), &["run", "md"], 80, 30);
    assert_eq!(c.wait(Duration::from_secs(180)), 0, "{}", c.text());
    let r = report(dir.path());
    let log = std::fs::read_to_string(r["tasks"][0]["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("Linting: 2 files"), "{log}");
}

#[test]
fn ctrl_c_stops_a_node_task() {
    let dir = lone(&node(
        "spin",
        r#""is-number@7.0.0""#,
        r#"[["node", "-e", "require('fs').writeFileSync('pid', String(process.pid)); setInterval(() => {{}}, 1000)"]]"#,
    ));
    let mut c = console(dir.path(), &["run", "spin"], 80, 30);
    let pid = c.pid_in(&dir.path().join("pid"));
    c.type_keys(b"\x03");
    let limit = zox::proc::GRACE + Duration::from_secs(5);
    assert_eq!(c.wait(limit), CTRL_C_EXIT, "{}", c.text());
    assert!(gone(pid), "node {pid} outlived zox");
}
