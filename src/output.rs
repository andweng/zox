//! Terminal output: prefixed lines, or on a terminal the live block,
//! redrawn by a thread of its own with the lines committed above it.

use crate::proc::DRAIN;
use crate::sched::{Outcome, RunStop};
use crate::term;
use crate::tui::{
    Board, End, Finish, Labels, Paint, Summary, code, glyph, paint_command, plain, rows_on_screen,
    width,
};
use indexmap::IndexSet;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Bytes of terminal output that may wait for a slow stdout. Past this, lines are left out of the
/// terminal (the task logs keep every line), and a count is printed once stdout moves again.
const BACKLOG: usize = 16 << 20;
/// The time between frames: at most 30 a second.
const TICK: Duration = Duration::from_micros(33_334);
// Thirty ticks outlast a second, so the timer never fits 31 frames into one; only a stop's
// redraw, drawn at once, can add one.
const _: () = assert!(TICK.as_micros() * 30 > 1_000_000);

enum Msg {
    Line(String),
    Flush(oneshot::Sender<()>),
    /// Draw now, without waiting for the tick.
    Wake,
    /// The end of the run, with its end table.
    Close(Summary, oneshot::Sender<()>),
    Abort(mpsc::Sender<()>),
    /// The complete lines of `ranges` of `log`, each after `prefix`, above the block.
    Replay {
        log: PathBuf,
        ranges: Vec<(u64, u64)>,
        prefix: String,
    },
}

/// The live block's state, shared with the frame thread.
struct Live {
    board: Arc<Mutex<Board>>,
    /// Whether the block is on screen: while it is not (in the background, or on a terminal
    /// too small), lines go out in plain form.
    drawing: Arc<AtomicBool>,
}

/// Writes `[<id>] <text>` lines, the prefix padded to the longest ID and, with `color`, colored
/// by the ID's position across ANSI 31–36; or, live, draws the block. A thread of its own does
/// the writing, so a stdout nobody reads (a full pipe, a paused terminal) never blocks the
/// runtime, and with it Ctrl+C and teardown.
pub struct Printer {
    ids: IndexSet<String>,
    /// On a terminal, the IDs as the live block shortens them; a pipe or CI keeps them whole.
    labels: Labels,
    color: bool,
    tx: mpsc::Sender<Msg>,
    backlog: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    live: Option<Live>,
}

/// Color: off when `NO_COLOR` is non-empty (no-color.org); otherwise on when stdout is a
/// terminal, or `FORCE_COLOR` is non-empty, or `CLICOLOR_FORCE` is non-empty and not `0`.
pub fn color() -> bool {
    let var = |k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned());
    color_with(
        crate::sys::stdout_tty(),
        var("NO_COLOR").as_deref(),
        var("FORCE_COLOR").as_deref(),
        var("CLICOLOR_FORCE").as_deref(),
    )
}

pub fn color_with(
    tty: bool,
    no_color: Option<&str>,
    force_color: Option<&str>,
    clicolor_force: Option<&str>,
) -> bool {
    let set = |v: Option<&str>| v.is_some_and(|v| !v.is_empty());
    !set(no_color)
        && (tty || set(force_color) || set(clicolor_force) && clicolor_force != Some("0"))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn dropped_note(dropped: &AtomicUsize) -> Option<String> {
    match dropped.swap(0, Relaxed) {
        0 => None,
        n => Some(format!(
            "zox: {n} lines not shown because stdout was not being read; the task logs have them\n"
        )),
    }
}

/// The plain writer thread: runs until its `Printer` is dropped. Write errors (`zox | head`) are
/// ignored.
fn write(rx: mpsc::Receiver<Msg>, backlog: Arc<AtomicUsize>, dropped: Arc<AtomicUsize>) {
    let mut out = std::io::stdout();
    for msg in rx {
        if let Some(note) = dropped_note(&dropped) {
            let _ = out.write_all(note.as_bytes());
        }
        match msg {
            Msg::Line(s) => {
                let _ = out.write_all(s.as_bytes());
                backlog.fetch_sub(s.len(), Relaxed);
            }
            Msg::Flush(done) => {
                let _ = out.flush();
                let _ = done.send(());
            }
            Msg::Abort(done) => {
                let _ = out.flush();
                let _ = done.send(());
            }
            Msg::Wake | Msg::Close(..) | Msg::Replay { .. } => {}
        }
    }
}

/// Writes the complete lines of `log` in `[from, to)`, or to its end, each after `prefix`, with
/// codes stripped (tabs kept) when `color` is off, and the first painted as a command line when
/// it is one. A trailing partial line is left out: after a failed log write, that line follows in
/// full.
pub fn replay(
    log: &Path,
    from: u64,
    to: Option<u64>,
    prefix: &str,
    color: bool,
    out: &mut impl Write,
) -> std::io::Result<()> {
    let mut f = std::fs::File::open(log)?;
    f.seek(SeekFrom::Start(from))?;
    let len = to.map_or(u64::MAX, |to| to.saturating_sub(from));
    let mut r = std::io::BufReader::new(f.take(len));
    let (mut line, mut first) = (Vec::new(), true);
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 || line.pop() != Some(b'\n') {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&line);
        let command = std::mem::take(&mut first) && text.starts_with("$ ");
        writeln!(out, "{prefix}{}", shown(&text, command, color))?;
    }
}

/// A line of output as the terminal shows it: a command line painted, a tool's line with its
/// codes stripped (tabs kept) when `color` is off.
fn shown(text: &str, command: bool, color: bool) -> String {
    match (command, color) {
        (true, _) => paint_command(text, color),
        (false, true) => text.to_string(),
        (false, false) => plain(text),
    }
}

/// What the frame thread knows of the screen.
struct Frames {
    board: Arc<Mutex<Board>>,
    drawing: Arc<AtomicBool>,
    backlog: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    color: bool,
    /// Lines to commit above the block, each ending in `\n`.
    queued: Vec<String>,
    /// Rows of the block on screen, and the widths of its lines at `cols`.
    rows: usize,
    widths: Vec<usize>,
    cols: usize,
    /// The block last drawn; `None` forces the next frame.
    last: Option<String>,
}

/// The live writer thread, ported from the spike's main loop: each pass erases the block,
/// commits the queued lines and new passes above it, and draws it again, at most 30 times a
/// second and only when it changed. It ends on `Close`, `Abort`, or when the `Printer` is gone.
fn draw(rx: mpsc::Receiver<Msg>, mut f: Frames) {
    let mut next = Instant::now();
    loop {
        let msg = match next.checked_duration_since(Instant::now()) {
            Some(d) if !d.is_zero() => rx.recv_timeout(d),
            _ => Err(RecvTimeoutError::Timeout),
        };
        let mut ack = None;
        match msg {
            Ok(Msg::Line(s)) => {
                f.queued.push(s);
                continue;
            }
            Ok(Msg::Replay {
                log,
                ranges,
                prefix,
            }) => {
                f.replay(&log, &ranges, &prefix);
                continue;
            }
            Ok(Msg::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Msg::Flush(done)) => ack = Some(done),
            Ok(Msg::Close(summary, done)) => {
                f.close(&summary);
                let _ = done.send(());
                return;
            }
            Ok(Msg::Abort(done)) => {
                f.abort();
                let _ = done.send(());
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return f.abort(),
        }
        f.pass();
        if let Some(done) = ack {
            let _ = done.send(());
        }
        next = Instant::now() + TICK;
    }
}

impl Frames {
    /// The queued lines, with the count of any left out, as one string; their bytes leave the
    /// backlog once written.
    fn take_queued(&mut self) -> (String, usize) {
        let mut s = dropped_note(&self.dropped).unwrap_or_default();
        let n: usize = self.queued.iter().map(String::len).sum();
        s.extend(self.queued.drain(..));
        (s, n)
    }

    /// The block is off the screen: nothing of it is left to erase, at any width.
    fn removed(&mut self) {
        (self.rows, self.last) = (0, None);
        self.widths.clear();
    }

    fn pass(&mut self) {
        if term::suspended() {
            if term::owned() {
                emit(&term::erase(self.rows));
            }
            term::release();
            crate::sys::suspend();
            self.removed();
        }
        // Draw only while in the foreground, checked every pass (so after every SIGCONT too).
        let taken = term::take();
        if taken {
            self.last = None;
        } else if term::owned() && !term::foreground() {
            // Stopped by other means and resumed in the background: hands off.
            term::release();
            self.removed();
        }
        let (cols, h) = term::size();
        if cols != self.cols {
            // Lines drawn at the old width take more rows now if the terminal rewrapped them.
            self.rows = rows_on_screen(&self.widths, cols);
            (self.cols, self.last) = (cols, None);
        }
        let fits = cols >= 2 && h >= 2;
        let mut out = std::io::stdout().lock();
        if term::HALTED.load(SeqCst) {
            return;
        }
        let mut s = match taken {
            true => "\x1b[?25l".to_string(),
            false => String::new(),
        };
        if term::owned() && !fits && self.rows > 0 {
            s += &term::erase(self.rows);
            self.removed();
        }
        let drawing = term::owned() && fits;
        self.drawing.store(drawing, Relaxed);
        let (lines, bytes) = self.take_queued();
        if drawing {
            let w = cols - 1;
            let frame = lock(&self.board).frame(Instant::now(), w, h);
            let block: String = frame.iter().map(|(l, _)| format!("{l}\n")).collect();
            if lines.is_empty() && self.last.as_ref() == Some(&block) {
                return;
            }
            s += "\x1b[?2026h";
            s += &term::erase(self.rows);
            s += &lines;
            s += &block;
            s += "\x1b[?2026l";
            self.rows = frame.len();
            self.widths = frame.iter().map(|(_, w)| *w).collect();
            self.last = Some(block);
        } else {
            s += &lines;
        }
        let _ = out.write_all(s.as_bytes());
        let _ = out.flush();
        term::ROWS.store(if drawing { self.rows } else { 0 }, SeqCst);
        self.backlog.fetch_sub(bytes, Relaxed);
    }

    /// `ranges` of `log` above the block, after the lines queued before them, read from the log as
    /// they are written: they never wait in memory, so they cannot crowd out of the backlog the
    /// lines that follow, which a failed log no longer holds.
    fn replay(&mut self, log: &Path, ranges: &[(u64, u64)], prefix: &str) {
        let mut out = std::io::stdout().lock();
        if term::HALTED.load(SeqCst) {
            return;
        }
        let mut s = match term::owned() {
            true => term::erase(self.rows),
            false => String::new(),
        };
        let (lines, bytes) = self.take_queued();
        s += &lines;
        let _ = out.write_all(s.as_bytes());
        self.backlog.fetch_sub(bytes, Relaxed);
        self.removed();
        term::ROWS.store(0, SeqCst);
        for &(from, to) in ranges {
            let _ = replay(log, from, Some(to), prefix, self.color, &mut out);
        }
        let _ = out.flush();
    }

    /// The end of the run: the block erased if it is on screen, the lines still queued,
    /// the failures with their output, then the end table.
    fn close(&mut self, summary: &Summary) {
        {
            let mut out = std::io::stdout().lock();
            if term::HALTED.load(SeqCst) {
                return;
            }
            // After Ctrl+Z and `bg` the screen belongs to the shell: even `erase(0)` would clear
            // its line.
            let mut s = match term::owned() {
                true => term::erase(self.rows),
                false => String::new(),
            };
            let (lines, bytes) = self.take_queued();
            s += &lines;
            let _ = out.write_all(s.as_bytes());
            self.backlog.fetch_sub(bytes, Relaxed);
            let w = term::size().0.max(2) - 1;
            let end = lock(&self.board).ending(w);
            for e in end {
                let _ = match e {
                    End::Line(l) => writeln!(out, "{l}"),
                    End::Replay { log, from, to } => {
                        replay(&log, from, to, "", self.color, &mut out)
                    }
                };
            }
            for l in summary.lines(Some(w), self.color) {
                let _ = writeln!(out, "{l}");
            }
            let _ = out.flush();
            term::ROWS.store(0, SeqCst);
        }
        term::release();
    }

    fn abort(&mut self) {
        if term::HALTED.load(SeqCst) {
            return;
        }
        if term::owned() {
            emit(&term::erase(self.rows));
        }
        term::ROWS.store(0, SeqCst);
        term::release();
    }
}

fn emit(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

/// The IDs' labels: shortened on a terminal, whole in a pipe or CI.
fn labels(ids: &[String]) -> Labels {
    let ids = ids.iter().map(String::as_str);
    match term::width() {
        Some(w) => Labels::terminal(ids, w),
        None => Labels::whole(ids),
    }
}

impl Printer {
    pub fn new(ids: &[String], color: bool) -> Printer {
        let labels = labels(ids);
        let (tx, rx) = mpsc::channel();
        let (backlog, dropped) = (Arc::default(), Arc::default());
        let (b, d) = (Arc::clone(&backlog), Arc::clone(&dropped));
        std::thread::spawn(move || write(rx, b, d));
        Printer {
            ids: ids.iter().cloned().collect(),
            labels,
            color,
            tx,
            backlog,
            dropped,
            live: None,
        }
    }

    /// The live block over `nodes`, every node of the plan in plan order with its log,
    /// drawn from now on, with up to `tail` output lines under each running node, or, with
    /// `stream`, each node's output streamed above it whole.
    pub fn live(nodes: &[(String, PathBuf)], color: bool, tail: usize, stream: bool) -> Printer {
        let ids: Vec<String> = nodes.iter().map(|(id, _)| id.clone()).collect();
        let labels = labels(&ids);
        let mut board = Board::new(nodes, tail, color, Instant::now());
        if stream {
            board.stream();
        }
        let board = Arc::new(Mutex::new(board));
        term::save();
        term::install();
        // The writer takes the terminal: only it may wait on stdout.
        let drawing = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (backlog, dropped): (Arc<AtomicUsize>, Arc<AtomicUsize>) = Default::default();
        let f = Frames {
            board: board.clone(),
            drawing: drawing.clone(),
            backlog: backlog.clone(),
            dropped: dropped.clone(),
            color,
            queued: vec![],
            rows: 0,
            widths: vec![],
            cols: term::size().0,
            last: None,
        };
        std::thread::spawn(move || draw(rx, f));
        Printer {
            ids: ids.iter().cloned().collect(),
            labels,
            color,
            tx,
            backlog,
            dropped,
            live: Some(Live { board, drawing }),
        }
    }

    pub fn color(&self) -> bool {
        self.color
    }

    /// The columns a line of a task's output gets on a terminal: the width zox draws at,
    /// less the block's tail indent or plain mode's prefix, at least 40.
    pub fn columns(&self) -> Option<usize> {
        let prefix = match &self.live {
            Some(l) if lock(&l.board).streaming() => 0,
            // Tails are indented 2 columns (`Board::block`).
            Some(_) => 2,
            // `[label]` padded, and a space.
            None => self.labels.width + 3,
        };
        term::width().map(|w| w.saturating_sub(prefix).max(40))
    }

    /// `id` as shown now, and the widest ID so shown: live, as the block labels the IDs at the
    /// terminal's width, so a resize relabels them; plain, as labelled when the run began.
    fn label(&self, id: &str) -> (String, usize) {
        if let (Some(l), Some(w)) = (&self.live, term::width()) {
            let b = lock(&l.board);
            let labels = b.labels(w);
            return (labels.get(id).to_owned(), labels.width);
        }
        (self.labels.get(id).to_owned(), self.labels.width)
    }

    fn prefix(&self, id: &str) -> String {
        let (name, widest) = self.label(id);
        let tag = format!("[{name}]");
        let pad = " ".repeat((widest + 2).saturating_sub(width(&tag)));
        match (self.color, self.ids.get_index_of(id)) {
            (true, Some(i)) => format!("\x1b[{}m{tag}\x1b[0m{pad}", 31 + i % 6),
            _ => format!("{tag}{pad}"),
        }
    }

    /// Queues one line of `id`'s output, as its log holds it; never blocks. Live, it goes to the
    /// board, and above the block only while the block is not drawn, `id`'s log failed, or the
    /// output streams, which shows it unprefixed.
    pub fn line(&self, id: &str, text: &str) {
        self.output(id, text, false);
    }

    /// Queues the command line that starts a section of `id`'s output, painted, as `line` does.
    pub fn command(&self, id: &str, line: &str) {
        self.output(id, line, true);
    }

    /// Queues a piece of a line the log splits, as `line` does; plain, a note stands for the whole
    /// line. A CI host masks secrets a line at a time, and would miss one cut in two.
    pub fn piece(&self, id: &str, text: &str, first: bool) {
        if self.live.is_some() {
            self.line(id, text);
        } else if first {
            self.line(
                id,
                "(a line longer than 64 KiB is left out here; the task's log file has it)",
            );
        }
    }

    fn output(&self, id: &str, text: &str, command: bool) {
        let mut prefixed = true;
        if let Some(l) = &self.live {
            let mut b = lock(&l.board);
            let drawing = l.drawing.load(Relaxed);
            let hidden = drawing && !b.streaming() && !b.streams(id);
            match command {
                true => b.command(id, text, hidden),
                false => b.output(id, text, hidden),
            }
            if hidden {
                return;
            }
            prefixed = !(drawing && b.streaming());
        }
        let shown = shown(text, command, self.color);
        match prefixed {
            true => self.queue(format!("{} {shown}\n", self.prefix(id))),
            false => self.queue(format!("{shown}\n")),
        }
    }

    /// Queues one line without a task prefix: live, above the block.
    pub fn note(&self, text: &str) {
        self.queue(format!("{text}\n"));
    }

    fn queue(&self, s: String) {
        if self.backlog.fetch_add(s.len(), Relaxed) + s.len() > BACKLOG {
            self.backlog.fetch_sub(s.len(), Relaxed);
            self.dropped.fetch_add(1, Relaxed);
        } else {
            let _ = self.tx.send(Msg::Line(s));
        }
    }

    /// Live, `id`'s row shows `stage`.
    pub fn stage(&self, id: &str, stage: &str) {
        if let Some(l) = &self.live {
            lock(&l.board).stage(id, stage);
        }
    }

    /// Live, a command or `uv` call of `id` begins, its output at log offset `from`.
    pub fn section(&self, id: &str, from: u64) {
        if let Some(l) = &self.live {
            lock(&l.board).section(id, from);
        }
    }

    pub fn section_end(&self, id: &str, to: u64) {
        if let Some(l) = &self.live {
            lock(&l.board).section_end(id, to);
        }
    }

    /// `id`'s log failed with `error`. Plain, says so; live, marks its row and from now on prints
    /// its output above the block, prefixed, starting with the lines its log holds that the
    /// block kept off the terminal.
    pub fn log_failed(&self, id: &str, error: &str) {
        let Some(l) = &self.live else {
            let why = format!("zox: error: cannot write this task's log, so it will fail: {error}");
            return self.queue(format!("{} {why}\n", self.prefix(id)));
        };
        // The board is unlocked before `prefix` locks it again.
        let failed = lock(&l.board).log_failed(id, error);
        if let Some((log, ranges)) = failed
            && !ranges.is_empty()
        {
            let prefix = format!("{} ", self.prefix(id));
            let _ = self.tx.send(Msg::Replay {
                log,
                ranges,
                prefix,
            });
        }
    }

    /// `id` started. Live, on the board; while the output streams, after a header above the
    /// block (`▸ id`).
    pub fn started(&self, id: &str) {
        if let Some(l) = &self.live {
            let header = {
                let mut b = lock(&l.board);
                b.start(id, Instant::now());
                b.streaming() && l.drawing.load(Relaxed)
            };
            if header {
                let p = Paint(self.color);
                let (name, _) = self.label(id);
                self.queue(format!("{} {}\n", p.code("36", "▸"), p.code("1", &name)));
            }
        }
    }

    /// `id` ended. Plain, as `[id] ✓ passed (1.2s)`, or `[id] ⊘ blocked by lint`; live, on the
    /// board, and in plain form too while the block is not drawn.
    pub fn finished(&self, id: &str, f: Finish) {
        let detail = match f.detail.strip_prefix("blocked by ") {
            Some(culprit) => format!("blocked by {}", self.label(culprit).0),
            None => f.detail.clone(),
        };
        let plain = status(
            &Finish {
                detail,
                ..f.clone()
            },
            self.color,
        );
        if let Some(l) = &self.live {
            let drawing = l.drawing.load(Relaxed);
            lock(&l.board).finish(id, f);
            if drawing {
                return;
            }
        }
        self.queue(format!("{} {plain}\n", self.prefix(id)));
    }

    /// The run is stopping, for `reason`: live, the block says so at once.
    pub fn stopping(&self, reason: &RunStop) {
        if let Some(l) = &self.live {
            lock(&l.board).stop(reason.clone());
            let _ = self.tx.send(Msg::Wake);
        }
    }

    /// Ends the output with the end table; resolves once it is written. Live, the block gives way
    /// to the end of the run, and the terminal is given back.
    pub fn close(&self, summary: Summary) -> oneshot::Receiver<()> {
        if self.live.is_none() {
            self.note(&summary.lines(term::width(), self.color).join("\n"));
            return self.flush();
        }
        let (done, closed) = oneshot::channel();
        let _ = self.tx.send(Msg::Close(summary, done));
        closed
    }

    /// For an error that ends the run: writes the lines already queued and, live, erases the block
    /// and gives the terminal back. It waits at most `DRAIN` for a stalled stdout, then restores
    /// the terminal's settings alone.
    pub fn abort(&self) {
        let (done, aborted) = mpsc::channel();
        if self.tx.send(Msg::Abort(done)).is_err() || aborted.recv_timeout(DRAIN).is_err() {
            term::restore();
        }
    }

    /// Resolves once every line queued before it has been written.
    fn flush(&self) -> oneshot::Receiver<()> {
        let (done, flushed) = oneshot::channel();
        let _ = self.tx.send(Msg::Flush(done));
        flushed
    }
}

/// A task's end in plain mode, with the live block's glyph and colors: `✓ passed (1.2s)`,
/// `⊘ blocked by lint` with its culprit in red.
fn status(f: &Finish, color: bool) -> String {
    let p = Paint(color);
    let (g, c) = (glyph(f.outcome), code(f.outcome));
    match f.detail.strip_prefix("blocked by ") {
        Some(culprit) if f.outcome == Outcome::Blocked => {
            format!(
                "{} {}",
                p.code(c, &format!("{g} blocked by")),
                p.code("31", culprit)
            )
        }
        _ => format!(
            "{} {}",
            p.code(c, &format!("{g} {}", f.outcome.as_str())),
            p.code("2", &format!("({:.1}s)", f.seconds))
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::strip;

    #[test]
    fn a_tasks_end_has_its_glyph_and_colors() {
        let f = |outcome, seconds, detail: &str| Finish {
            outcome,
            seconds,
            detail: detail.into(),
        };
        let cases = [
            (
                f(Outcome::Passed, 0.5, ""),
                "\x1b[32m✓ passed\x1b[0m \x1b[2m(0.5s)\x1b[0m",
            ),
            (
                f(Outcome::Failed, 4.0, "exit 1"),
                "\x1b[1;31m✗ failed\x1b[0m \x1b[2m(4.0s)\x1b[0m",
            ),
            (
                f(Outcome::Cancelled, 1.0, "cancelled"),
                "\x1b[2m– cancelled\x1b[0m \x1b[2m(1.0s)\x1b[0m",
            ),
            (
                f(Outcome::Blocked, 0.0, "blocked by lint"),
                "\x1b[33m⊘ blocked by\x1b[0m \x1b[31mlint\x1b[0m",
            ),
        ];
        for (finish, colored) in cases {
            assert_eq!(status(&finish, true), colored);
            assert_eq!(status(&finish, false), strip(colored));
        }
        assert_eq!(
            status(&f(Outcome::Passed, 0.5, ""), false),
            "✓ passed (0.5s)"
        );
    }

    #[test]
    fn prefix_pads_and_colors() {
        // IDs of at most 8 columns, which no terminal's labels shorten.
        let ids = ["a".to_string(), "test[x1]".to_string()];
        let plain = Printer::new(&ids, false);
        assert_eq!(plain.prefix("a"), "[a]       ");
        assert_eq!(plain.prefix("test[x1]"), "[test[x1]]");
        let color = Printer::new(&ids, true);
        assert_eq!(color.prefix("a"), "\x1b[31m[a]\x1b[0m       ");
        assert_eq!(color.prefix("test[x1]"), "\x1b[32m[test[x1]]\x1b[0m");
    }

    #[test]
    fn replay_stops_at_its_end_and_drops_a_partial_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("t.log");
        std::fs::write(&path, "a\nb\npart").unwrap();
        let to = std::fs::metadata(&path).unwrap().len();
        // Successful writes after the failure that cut "partial" short.
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        log.write_all(b"ial\nc\n").unwrap();
        let mut buf = Vec::new();
        replay(&path, 0, Some(to), "[t] ", false, &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "[t] a\n[t] b\n");
    }

    #[test]
    fn replay_without_color_strips_only_codes() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("t.log");
        std::fs::write(&path, "field\tvalue \x1b[31mred\x1b[0m\rdone\n").unwrap();
        let mut buf = Vec::new();
        replay(&path, 0, None, "", false, &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "field\tvalue red\rdone\n");
    }

    #[test]
    fn color_follows_no_color_then_force_then_the_terminal() {
        let cases = [
            ((true, None, None, None), true),
            ((false, None, None, None), false),
            ((false, None, Some("1"), None), true),
            ((false, None, Some(""), None), false),
            ((false, None, None, Some("1")), true),
            ((false, None, None, Some("0")), false),
            ((true, Some("1"), Some("1"), None), false),
            ((true, Some(""), None, None), true),
        ];
        for ((tty, no, force, cli), want) in cases {
            let got = color_with(tty, no, force, cli);
            assert_eq!(got, want, "{tty} {no:?} {force:?} {cli:?}");
        }
    }

    #[test]
    fn full_backlog_drops_lines_and_counts_them() {
        let p = Printer::new(&["a".to_string()], false);
        p.backlog.fetch_add(BACKLOG, Relaxed);
        p.line("a", "x");
        assert_eq!(p.dropped.load(Relaxed), 1);
        assert_eq!(p.backlog.load(Relaxed), BACKLOG);
    }
}
