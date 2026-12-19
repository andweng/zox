//! The terminal the live display draws on: whether to draw at all, taking it
//! (echo off, cursor hidden) only in the foreground, giving it back as found, Ctrl+Z, and a panic
//! hook that leaves it usable.

use crate::sys;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

/// Rows of the block on screen.
pub static ROWS: AtomicUsize = AtomicUsize::new(0);
/// Set by the panic hook: draw nothing more.
pub static HALTED: AtomicBool = AtomicBool::new(false);

/// The terminal's settings as found.
static SAVED: OnceLock<sys::Saved> = OnceLock::new();
/// Whether this run holds the terminal for drawing: echo off, cursor hidden.
static OWNED: AtomicBool = AtomicBool::new(false);

/// Whether stdout is a terminal worth drawing on.
pub fn usable() -> bool {
    let var = |k| std::env::var(k).ok();
    usable_with(
        sys::stdout_tty(),
        var("TERM").as_deref(),
        var("CI").as_deref(),
    )
}

/// A terminal, a `TERM` that is not `dumb`, and no `CI` (an empty one is none). `TERM` must be set,
/// except on Windows, whose consoles set none.
pub fn usable_with(tty: bool, term: Option<&str>, ci: Option<&str>) -> bool {
    let term = match term.filter(|t| !t.is_empty()) {
        None => cfg!(windows),
        Some(t) => t != "dumb",
    };
    tty && term && ci.is_none_or(str::is_empty)
}

/// The width zox draws at on a usable terminal, one column short of its edge; none in a pipe or
/// CI, where output takes 80 columns.
pub fn width() -> Option<usize> {
    usable().then(|| size().0.max(2) - 1)
}

/// (columns, rows); (80, 24) when unknown.
pub fn size() -> (usize, usize) {
    sys::terminal_size().unwrap_or((80, 24))
}

pub fn foreground() -> bool {
    sys::foreground()
}

/// Reads the terminal's settings as found, once.
pub fn save() {
    if let Some(saved) = sys::save_terminal() {
        let _ = SAVED.set(saved);
    }
}

fn emit(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

/// Takes the terminal for drawing, in the foreground only: a background process that changes
/// terminal settings is stopped by SIGTTOU (`zox run &`, or a run resumed with `bg`). Echo off,
/// so typed keys (an Enter included) cannot shift the block; signal keys stay on, so Ctrl+C is
/// still SIGINT. True when newly taken: the caller then hides the cursor, as it writes, since a
/// paused terminal (Ctrl+S) blocks any write. Marked taken first, so `restore` undoes it. Never
/// after the panic hook has given the terminal back, which may happen while it is being taken.
pub fn take() -> bool {
    if HALTED.load(SeqCst) || OWNED.load(SeqCst) || !foreground() {
        return false;
    }
    let Some(saved) = SAVED.get() else {
        return false;
    };
    OWNED.store(true, SeqCst);
    sys::draw_mode(saved);
    if HALTED.load(SeqCst) {
        restore_saved();
        return false;
    }
    true
}

pub fn owned() -> bool {
    OWNED.load(SeqCst)
}

/// Gives the terminal back as found. Out of the foreground it touches nothing: another job owns
/// the terminal then, and the shell restores this job's settings itself.
pub fn release() {
    if OWNED.swap(false, SeqCst) && foreground() {
        restore_saved();
        emit("\x1b[?25h");
    }
}

/// The terminal's settings as found, if taken and in the foreground. It never writes to stdout,
/// so it works while stdout is stalled.
pub fn restore() {
    if OWNED.load(SeqCst) && foreground() {
        restore_saved();
    }
}

fn restore_saved() {
    if let Some(saved) = SAVED.get() {
        sys::restore_terminal(saved);
    }
}

/// The SIGTSTP handler, and a panic hook that stops drawing and gives the terminal back before
/// the message prints. Echo comes back first, since it needs no stdout; erasing the block waits
/// for stdout, which a stalled terminal may hold.
pub fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        sys::catch_ctrl_z();
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            HALTED.store(true, SeqCst);
            restore();
            if OWNED.load(SeqCst) {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(format!("{}\x1b[?25h", erase(ROWS.load(SeqCst))).as_bytes());
                let _ = out.flush();
                OWNED.store(false, SeqCst);
            }
            hook(info);
        }));
    });
}

/// Whether a Ctrl+Z arrived since the last call.
pub fn suspended() -> bool {
    sys::ctrl_z_pressed()
}

/// Erases the block of `rows` rows above the cursor. The cursor waits on an empty line below the
/// block, so whatever the terminal echoes there (`^C`) is cleared with the block.
pub fn erase(rows: usize) -> String {
    match rows {
        0 => "\r\x1b[J".to_string(),
        n => format!("\r\x1b[{n}A\x1b[J"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usable_needs_a_terminal_a_real_term_and_no_ci() {
        let cases = [
            (true, Some("xterm"), None, true),
            (false, Some("xterm"), None, false),
            // Windows consoles set no `TERM`.
            (true, None, None, cfg!(windows)),
            (true, Some(""), None, cfg!(windows)),
            (true, Some("dumb"), None, false),
            (true, Some("xterm"), Some("true"), false),
            (true, Some("xterm"), Some(""), true),
        ];
        for (tty, term, ci, want) in cases {
            assert_eq!(usable_with(tty, term, ci), want, "{tty} {term:?} {ci:?}");
        }
    }
}
