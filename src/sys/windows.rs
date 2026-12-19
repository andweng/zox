//! Windows: jobs and console control events, the console, `PATHEXT`, and file IDs.

use super::StopCause;
use crate::proc::{Exit, GRACE, Stop};
use anyhow::Context;
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::signal::windows::{CtrlBreak, CtrlC, ctrl_break, ctrl_c};
use tokio::sync::watch;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    GetFileInformationByHandle,
};
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    GetConsoleMode, GetConsoleScreenBufferInfo, GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    TerminateProcess,
};
use windows_sys::core::BOOL;

/// A command's job: everything the command starts runs in it, and closing it ends them all.
pub struct Tree(HANDLE);

// SAFETY: a job handle is a kernel object handle, usable from any thread.
unsafe impl Send for Tree {}
// SAFETY: as above; `Tree` only passes the handle to thread-safe calls.
unsafe impl Sync for Tree {}

impl Tree {
    /// A new job that ends its processes once its last handle closes.
    fn new() -> io::Result<Tree> {
        // SAFETY: an unnamed job with default security.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Owned by the `Tree` from here on, which closes it.
        let tree = Tree(job);
        // SAFETY: a plain struct of integers, for which zero is valid.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job is open and `limits` is the struct this class takes, at its size.
        check(unsafe {
            SetInformationJobObject(
                tree.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        })?;
        Ok(tree)
    }

    /// How many processes in the job are still running.
    fn active(&self) -> u32 {
        // SAFETY: a plain struct of integers, for which zero is valid.
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the job is open and `info` is the struct this class fills, at its size.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                std::mem::size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 { 0 } else { info.ActiveProcesses }
    }

    /// Torn down: closing the job ends whatever is left in it.
    pub fn done(self) {}
}

impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: the job handle is open, and only `Tree` owns it.
        unsafe { CloseHandle(self.0) };
    }
}

fn check(ok: BOOL) -> io::Result<()> {
    match ok {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The exit code of a console program ended by Ctrl+C or Ctrl+Break.
const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;

/// Set once a Ctrl+C or Ctrl+Break reaches zox's console, and so every command on it.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Windows has no Ctrl+Z: nothing to stop.
pub fn suspend() {}

/// Starts the command suspended, so `adopt` can put it in a job before it starts anything, and
/// without a console window of its own when zox has none to share.
pub fn isolate(cmd: &mut Command, _interactive: bool) {
    // SAFETY: no preconditions.
    let windowless = unsafe { GetConsoleWindow() }.is_null();
    cmd.creation_flags(CREATE_SUSPENDED | if windowless { CREATE_NO_WINDOW } else { 0 });
}

/// Puts the suspended `child` in a new job and starts it. On failure the child is ended.
pub fn adopt(child: &Child, _interactive: bool) -> io::Result<Option<Tree>> {
    let Some(process) = child.raw_handle() else {
        return Err(io::Error::other("the command ended before it started"));
    };
    let process = process as HANDLE;
    let started = Tree::new().and_then(|tree| {
        // SAFETY: the job and the child's process handle are open.
        check(unsafe { AssignProcessToJobObject(tree.0, process) })?;
        resume(child.id().unwrap_or(0))?;
        Ok(tree)
    });
    if started.is_err() {
        // SAFETY: the child's process handle is open.
        unsafe { TerminateProcess(process, 1) };
    }
    started.map(Some)
}

/// Resumes `pid`, which was started suspended: Ok once a thread that was suspended resumed.
/// `ponytail:` snapshots every thread on the machine per command; `NtResumeProcess` if that ever
/// shows up in a profile.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: the snapshot is closed on every path, and `entry` carries its own size.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        let (mut resumed, mut error) = (false, None);
        // Every thread of the process, not the first listed: a debugger or a security tool may
        // have added one already. Resuming a running thread changes nothing, and doesn't count:
        // its previous suspend count is 0.
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                let count = if thread.is_null() {
                    Err(io::Error::last_os_error())
                } else {
                    let count = ResumeThread(thread);
                    let e = io::Error::last_os_error();
                    CloseHandle(thread);
                    if count == u32::MAX { Err(e) } else { Ok(count) }
                };
                match count {
                    Err(e) => {
                        error.get_or_insert(e);
                    }
                    Ok(0) => {}
                    Ok(_) => resumed = true,
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        match (resumed, error) {
            (true, _) => Ok(()),
            (false, Some(e)) => Err(e),
            (false, None) => Err(io::Error::other(
                "cannot find the command's suspended thread",
            )),
        }
    }
}

/// Tears a command down once its leader has exited or the run was cancelled: the job is ended
/// at once, except after a console Ctrl+C, which every command got too. Then whatever is left
/// gets GRACE to exit on its own, unless `stop` reaches `Kill`, even when the leader's exit
/// reached zox before the Ctrl+C did.
pub async fn teardown(
    tree: Option<&Tree>,
    child: &mut Child,
    stop: &watch::Receiver<Stop>,
    _exited: bool,
) {
    let Some(t) = tree else {
        return;
    };
    if interrupted() {
        let deadline = tokio::time::Instant::now() + GRACE;
        while tokio::time::Instant::now() < deadline
            && *stop.borrow() < Stop::Kill
            && t.active() > 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    // SAFETY: the job handle is open.
    unsafe { TerminateJobObject(t.0, 1) };
    let _ = child.wait().await;
}

/// Windows passes the program as found; there is no separate `argv[0]` to set.
pub fn set_arg0(_cmd: &mut Command, _arg0: &str) {}

/// How a command ended. One that ended by Ctrl+C, or failed after one, was cancelled.
pub fn exit_of(status: std::process::ExitStatus, _interactive: bool) -> Exit {
    let code = status.code().unwrap_or(1);
    if code as u32 == STATUS_CONTROL_C_EXIT || (interrupted() && code != 0) {
        Exit::Cancelled
    } else {
        Exit::Code(code)
    }
}

/// Whether a console Ctrl+C or Ctrl+Break has already reached the commands themselves.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// Marks that a Ctrl+C or Ctrl+Break reached the console, then lets tokio's handler see it too.
unsafe extern "system" fn mark(event: u32) -> BOOL {
    if event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }
    0
}

/// Ctrl+C and Ctrl+Break: each asks the run to stop. Closing the console ends zox by Windows'
/// default handler, and every job with it.
pub struct Signals(CtrlC, CtrlBreak);

impl Signals {
    pub fn new() -> anyhow::Result<Signals> {
        let signals = Signals(
            ctrl_c().context("cannot listen for Ctrl+C")?,
            ctrl_break().context("cannot listen for Ctrl+Break")?,
        );
        // Handlers run last added first: `mark` sees each event before tokio's handler does.
        static MARK: std::sync::Once = std::sync::Once::new();
        // SAFETY: `mark` only stores to an atomic.
        MARK.call_once(|| unsafe {
            SetConsoleCtrlHandler(Some(mark), 1);
        });
        Ok(signals)
    }

    /// The next stop event.
    pub async fn recv(&mut self) -> StopCause {
        tokio::select! {
            _ = self.0.recv() => StopCause::Interrupt,
            _ = self.1.recv() => StopCause::Break,
        }
    }
}

/// Windows has no Ctrl+Z: none ever comes.
pub struct CtrlZ;

impl CtrlZ {
    pub fn new() -> anyhow::Result<CtrlZ> {
        Ok(CtrlZ)
    }

    pub async fn recv(&mut self) -> Option<()> {
        std::future::pending().await
    }
}

/// Ends zox the way Ctrl+C ends a console program, so a calling script sees it was stopped.
pub fn end_by(_cause: StopCause) -> ! {
    std::process::exit(STATUS_CONTROL_C_EXIT as i32)
}

/// Whether stdout is a console, which is set here, once, to take escape codes. The mode stays set
/// afterwards, as uv and cargo leave it, so colors written after the display ends still show.
pub fn stdout_tty() -> bool {
    static TTY: OnceLock<bool> = OnceLock::new();
    // SAFETY: plain calls on the process's own stdout handle.
    *TTY.get_or_init(|| unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        GetConsoleMode(out, &mut mode) != 0
            && SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    })
}

/// Whether stdin and stderr are both consoles, as `zox dev` needs to ask. std's `is_terminal`
/// also counts an msys or Cygwin pty, which Git Bash gives without its pseudo console support.
pub fn can_ask() -> bool {
    // SAFETY: plain calls on the process's own standard handles.
    [STD_INPUT_HANDLE, STD_ERROR_HANDLE]
        .into_iter()
        .all(|h| unsafe {
            let mut mode = 0;
            GetConsoleMode(GetStdHandle(h), &mut mode) != 0
        })
}

/// The console window's (columns, rows).
pub fn terminal_size() -> Option<(usize, usize)> {
    // SAFETY: `info` is a plain struct of integers, filled by the call.
    unsafe {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) == 0 {
            return None;
        }
        let w = info.srWindow;
        Some((
            (w.Right - w.Left + 1) as usize,
            (w.Bottom - w.Top + 1) as usize,
        ))
    }
}

/// Windows has no foreground job: zox may always change its console.
pub fn foreground() -> bool {
    true
}

/// Nothing to keep: the escapes `term` writes hide and show the cursor.
pub struct Saved;

pub fn save_terminal() -> Option<Saved> {
    stdout_tty().then_some(Saved)
}

pub fn draw_mode(_saved: &Saved) {}

pub fn restore_terminal(_saved: &Saved) {}

/// Windows has no Ctrl+Z to catch.
pub fn catch_ctrl_z() {}

pub fn ctrl_z_pressed() -> bool {
    false
}

/// What a command runs in, so that whatever it starts ends with it.
pub const TREE: &str = "job";

/// Where a venv keeps its programs.
pub const VENV_BIN: &str = "Scripts";
/// Between `PATH` entries.
pub const PATH_SEPARATOR: char = ';';
/// The variable the default cache directory needs, for the error when it is unset.
pub const CACHE_VAR: &str = "LOCALAPPDATA";
/// Added to an error removing a directory: Windows refuses while a program holds a file in it.
pub const BUSY_HINT: &str = "; another program may be using it";

/// An environment variable's name as zox keys it: in upper case, since Windows names are
/// case-insensitive, and the host's `Path` and zox's `PATH` must be one variable.
pub fn env_name(name: &str) -> Cow<'_, str> {
    match name.bytes().any(|b| b.is_ascii_lowercase()) || !name.is_ascii() {
        true => Cow::Owned(name.to_uppercase()),
        false => Cow::Borrowed(name),
    }
}

/// The file names a bare program name may have on `PATH`: the name itself when it already ends
/// in one of `pathext`'s extensions, else the name with each of them, in order. `pathext` is
/// `PATHEXT`; unset or empty, it is `.COM;.EXE;.BAT;.CMD`.
pub fn program_names(bin: &OsStr, pathext: Option<&OsStr>) -> Vec<OsString> {
    let pathext = pathext
        .and_then(OsStr::to_str)
        .filter(|p| !p.is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    let exts: Vec<&str> = pathext.split(';').filter(|e| !e.is_empty()).collect();
    let known = Path::new(bin)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|x| {
            exts.iter()
                .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(x))
        });
    if known {
        return vec![bin.to_owned()];
    }
    exts.iter()
        .map(|e| {
            let mut name = bin.to_owned();
            name.push(e);
            name
        })
        .collect()
}

/// Whether a file with metadata `m` can be run: Windows has no execute bit, so any file.
pub fn executable(m: &std::fs::Metadata) -> bool {
    m.is_file()
}

/// `p` with every link resolved, written without the `\\?\` prefix `canonicalize` adds, which uv,
/// Python and people reading output handle badly.
pub fn real_path(p: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(p).map(plain_path)
}

/// `\\?\C:\x` as `C:\x` and `\\?\UNC\srv\share\x` as `\\srv\share\x`; any other path as is.
/// `ponytail:` keeps no prefix for a drive path past 260 characters or with a reserved name;
/// check `dunce`'s rules if one shows up.
fn plain_path(p: PathBuf) -> PathBuf {
    let Some(s) = p.to_str() else {
        return p;
    };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && let [drive, b':', ..] = rest.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        return PathBuf::from(rest);
    }
    p
}

/// The cache directory when `ZOX_CACHE_DIR` is unset: `%LOCALAPPDATA%\zox`, beside uv's cache.
/// `HOME` and `XDG_CACHE_HOME` play no part, since Git Bash sets `HOME` and cmd doesn't.
pub fn default_cache(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    var("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("zox"))
}

/// Paths are shown in full: Windows has no `~`.
pub fn home() -> Option<PathBuf> {
    None
}

/// Opens `path` to read its identity, a directory or a link included.
fn open_for_id(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// The open `file`'s volume serial number and file index.
fn file_id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    // SAFETY: BY_HANDLE_FILE_INFORMATION is plain data, for which zero is valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file` is open, and `info` is the struct this call fills.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let index = (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64;
    Ok((info.dwVolumeSerialNumber as u64, index))
}

/// Whether `path` still names the open `file`.
pub fn same_file(path: &Path, file: &std::fs::File) -> std::io::Result<bool> {
    let Ok(other) = open_for_id(path) else {
        return Ok(false);
    };
    Ok(file_id(&other)? == file_id(file)?)
}

/// The identity disk usage counts a file once by: its volume and file index.
/// `ponytail:` opens every file; read IDs from the directory listing if `zox cache list` is slow.
pub fn usage_key(path: &Path, _m: &std::fs::Metadata) -> Option<(u64, u64)> {
    open_for_id(path).and_then(|f| file_id(&f)).ok()
}

/// The disk space a file with metadata `m` takes: its length.
pub fn disk_bytes(m: &std::fs::Metadata) -> u64 {
    m.len()
}

/// A path from the bytes `as_encoded_bytes` gave, which for the paths zox stores are UTF-8.
pub fn path_from_bytes(b: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(b).ok().map(PathBuf::from)
}

/// Removes `p` and everything under it, retrying while another program (a virus scanner, a
/// process that has only just exited) still holds a file in it.
/// `ponytail:` a fixed 2 s budget; lengthen it if real scanners outlast it.
pub fn remove_dir_all(p: &Path) -> std::io::Result<()> {
    const SHARING_VIOLATION: i32 = 32;
    let mut tries = 0;
    loop {
        match std::fs::remove_dir_all(p) {
            Err(e)
                if tries < 20
                    && (e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(SHARING_VIOLATION)) =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(bin: &str, ext: Option<&str>) -> Vec<String> {
        program_names(bin.as_ref(), ext.map(OsStr::new))
            .into_iter()
            .map(|n| n.into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_bare_name_gets_each_pathext_extension() {
        assert_eq!(
            names("pytest", Some(".COM;.EXE;;.CMD")),
            ["pytest.COM", "pytest.EXE", "pytest.CMD"]
        );
        assert_eq!(names("uv", None), ["uv.COM", "uv.EXE", "uv.BAT", "uv.CMD"]);
    }

    #[test]
    fn a_name_with_a_known_extension_is_tried_as_is() {
        assert_eq!(names("pytest.exe", Some(".COM;.EXE")), ["pytest.exe"]);
        assert_eq!(names("x.py", Some(".COM;.EXE")), ["x.py.COM", "x.py.EXE"]);
    }

    #[test]
    fn names_fold_to_upper_case() {
        assert_eq!(env_name("Path"), "PATH");
        assert!(matches!(env_name("PATH"), Cow::Borrowed(_)));
    }

    #[test]
    fn verbatim_prefixes_are_stripped() {
        for (from, to) in [
            (r"\\?\C:\x\y", r"C:\x\y"),
            (r"\\?\UNC\srv\share\x", r"\\srv\share\x"),
            (r"C:\x", r"C:\x"),
            (r"\\?\GLOBALROOT\x", r"\\?\GLOBALROOT\x"),
        ] {
            assert_eq!(plain_path(from.into()), PathBuf::from(to));
        }
    }

    #[test]
    fn the_cache_defaults_to_local_app_data() {
        let local =
            |k: &str| (k == "LOCALAPPDATA").then(|| OsString::from(r"C:\Users\u\AppData\Local"));
        assert_eq!(
            default_cache(local),
            Some(PathBuf::from(r"C:\Users\u\AppData\Local\zox"))
        );
        assert_eq!(
            default_cache(|k| (k == "HOME").then(|| OsString::from(r"C:\h"))),
            None
        );
    }

    #[test]
    fn resuming_a_running_process_is_an_error() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .spawn()
            .unwrap();
        let got = resume(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(got.is_err(), "{got:?}");
    }

    #[test]
    fn a_replaced_file_is_not_the_same_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "a").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        assert!(same_file(&path, &file).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "b").unwrap();
        assert!(!same_file(&path, &file).unwrap());
    }

    #[test]
    fn removal_waits_for_a_file_held_briefly() {
        let dir = tempfile::TempDir::new().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let path = sub.join("f");
        std::fs::write(&path, "a").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        remove_dir_all(&sub).unwrap();
        release.join().unwrap();
        assert!(!sub.exists());
    }
}
