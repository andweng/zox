//! The inline live TUI's board: each node's state, and the layout of one frame
//! of the live block for a given size. No terminal I/O, so every layout rule is unit-tested.

mod labels;

use crate::sched::{Outcome, RunStop};
use indexmap::IndexMap;
pub(crate) use labels::Labels;
use std::cell::{Ref, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

/// Lines kept per node's current section: its tail and, if it fails, the end of its output
/// shown during the run.
/// `ponytail:` 256 lines cap what a failure shows during the run; the end of the run replays the
/// whole section from the log.
pub const RING: usize = 256;
const DOTS: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// SGR colors, or none.
pub struct Paint(pub bool);

impl Paint {
    pub fn code(&self, sgr: &str, s: &str) -> String {
        match self.0 && !sgr.is_empty() {
            true => format!("\x1b[{sgr}m{s}\x1b[0m"),
            false => s.to_string(),
        }
    }
}

enum Piece<'a> {
    Char(char),
    Sgr(&'a str),
}

/// What a terminal would show of one line: the text after its last `\r`, without control
/// characters or escape sequences other than SGR colors, which come out whole. With `raw`, only
/// the escape sequences go.
fn pieces(s: &str, raw: bool) -> impl Iterator<Item = Piece<'_>> {
    let s = match raw {
        true => s,
        false => {
            let s = s.trim_end_matches('\r');
            s.rsplit('\r').next().unwrap_or(s)
        }
    };
    let mut i = 0;
    std::iter::from_fn(move || {
        loop {
            let c = s[i..].chars().next()?;
            if c != '\x1b' {
                i += c.len_utf8();
                if raw || !c.is_control() {
                    return Some(Piece::Char(c));
                }
                continue;
            }
            let rest = &s[i + 1..];
            let len = match rest.as_bytes().first() {
                // CSI: parameters, then one final byte in @..~.
                Some(b'[') => rest
                    .bytes()
                    .skip(1)
                    .position(|b| (0x40..=0x7e).contains(&b))
                    .map_or(rest.len(), |p| p + 2),
                // OSC: up to BEL or ST.
                Some(b']') => match (rest.find('\x07'), rest.find("\x1b\\")) {
                    (Some(b), Some(t)) if t < b => t + 2,
                    (Some(b), _) => b + 1,
                    (None, Some(t)) => t + 2,
                    (None, None) => rest.len(),
                },
                Some(_) => rest.chars().next().map_or(0, char::len_utf8),
                None => 0,
            };
            let code = &s[i..i + 1 + len];
            i += 1 + len;
            if code.starts_with("\x1b[") && code.ends_with('m') {
                return Some(Piece::Sgr(code));
            }
        }
    })
}

/// The text a terminal would show, without colors.
pub fn strip(s: &str) -> String {
    text(s, false)
}

/// The text without escape sequences, every other character kept: for text that is printed
/// whole, not measured.
pub fn plain(s: &str) -> String {
    text(s, true)
}

fn text(s: &str, raw: bool) -> String {
    pieces(s, raw)
        .filter_map(|p| match p {
            Piece::Char(c) => Some(c),
            Piece::Sgr(_) => None,
        })
        .collect()
}

/// `$ ` and `argv`, each argument quoted as a shell would take it back (Python's `shlex.quote`),
/// on one line: an argument with control characters (a multiline script) is quoted as bash's
/// `printf %q` writes it, `$'…'` with escapes.
pub fn command_line(argv: &[String]) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c);
    let quote = |a: &String| {
        if !a.is_empty() && a.chars().all(safe) {
            return a.clone();
        }
        if !a.chars().any(char::is_control) {
            return format!("'{}'", a.replace('\'', r"'\''"));
        }
        let mut s = String::from("$'");
        for c in a.chars() {
            match c {
                '\\' | '\'' => s.extend(['\\', c]),
                '\n' => s += r"\n",
                '\t' => s += r"\t",
                '\r' => s += r"\r",
                c if c.is_ascii_control() => s += &format!("\\x{:02x}", c as u32),
                c if c.is_control() => s += &format!("\\u{:04x}", c as u32),
                c => s.push(c),
            }
        }
        s + "'"
    };
    let quoted: Vec<String> = argv.iter().map(quote).collect();
    format!("$ {}", quoted.join(" "))
}

/// A command line with `$` dim and the command cyan; unchanged with color off.
pub fn paint_command(line: &str, color: bool) -> String {
    match line.strip_prefix("$ ") {
        Some(rest) if color => format!(
            "{} {}",
            Paint(true).code("2", "$"),
            Paint(true).code("36", rest)
        ),
        _ => line.to_string(),
    }
}

/// Columns the line takes on screen, measuring sequences whole (`❤️`, `👨‍👩‍👧`).
pub fn width(s: &str) -> usize {
    strip(s).width()
}

/// The largest `k ≤ n` for which `fits(k)` holds, `fits(0)` always holding.
fn most(n: usize, fits: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        match fits(mid) {
            true => lo = mid,
            false => hi = mid - 1,
        }
    }
    lo
}

/// What `strip` keeps, colors included, cut to `cols` columns; colors are reset at the end.
pub fn cut(s: &str, cols: usize) -> String {
    let plain = strip(s);
    // A sequence's width is not the sum of its characters' widths, so prefixes are measured whole.
    let keep = match plain.width() <= cols {
        true => usize::MAX,
        false => {
            let ends: Vec<usize> = plain
                .char_indices()
                .map(|(i, c)| i + c.len_utf8())
                .collect();
            most(ends.len(), |k| {
                plain[..k.checked_sub(1).map_or(0, |k| ends[k])].width() <= cols
            })
        }
    };
    let (mut out, mut kept, mut colored) = (String::with_capacity(s.len()), 0, false);
    for p in pieces(s, false) {
        match p {
            Piece::Sgr(code) => {
                out.push_str(code);
                colored = true;
            }
            Piece::Char(_) if kept == keep => break,
            Piece::Char(c) => {
                out.push(c);
                kept += 1;
            }
        }
    }
    if colored && !out.ends_with("\x1b[0m") {
        out.push_str("\x1b[0m");
    }
    out
}

/// Rows that lines of these widths take once a terminal rewraps them to `cols` columns: a blank
/// line still takes one.
pub fn rows_on_screen(widths: &[usize], cols: usize) -> usize {
    widths.iter().map(|&w| w.div_ceil(cols.max(1)).max(1)).sum()
}

pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// An outcome's glyph, in both modes.
pub fn glyph(o: Outcome) -> &'static str {
    match o {
        Outcome::Passed => "✓",
        Outcome::Failed => "✗",
        Outcome::Blocked => "⊘",
        Outcome::Cancelled => "–",
    }
}

pub fn code(o: Outcome) -> &'static str {
    match o {
        Outcome::Passed => "32",
        Outcome::Failed => "1;31",
        Outcome::Blocked => "33",
        Outcome::Cancelled => "2",
    }
}

/// The run's last line: its outcomes, leaving out zeros, and where its report is.
/// An outcome's glyph color, and its ID's.
fn colors(o: Outcome) -> (&'static str, &'static str) {
    match o {
        Outcome::Passed => ("32", ""),
        Outcome::Failed => ("31", "1;31"),
        Outcome::Blocked => ("33", ""),
        Outcome::Cancelled => ("2", "2"),
    }
}

/// A task's row in the end table.
pub struct Recap {
    pub id: String,
    pub end: Finish,
    /// Its log as shown, and whether a write to it failed.
    pub log: String,
    pub incomplete: bool,
}

/// The end of the run, in both modes.
pub struct Summary {
    /// In plan order.
    pub tasks: Vec<Recap>,
    pub seconds: f64,
    pub report: String,
}

impl Summary {
    /// At `w` columns on a terminal: a dim rule, every task with its outcome and time (passes,
    /// then skipped tasks, then failures, each with its log under it), the outcomes counted with
    /// the run's time, and the report's path. With no terminal, as a pipe or CI log shows it: at
    /// 80 columns, with whole IDs, wider only as a long ID needs.
    pub fn lines(&self, w: Option<usize>, color: bool) -> Vec<String> {
        let p = Paint(color);
        let ids = self.tasks.iter().map(|t| t.id.as_str());
        let labels = match w {
            Some(w) => Labels::terminal(ids, w),
            None => Labels::whole(ids),
        };
        let idw = labels.width.max(8);
        // An ID column of up to 39 leaves the rest of a row 40 of 80 columns; a wider one widens
        // the table.
        let w = w.unwrap_or(79.max(idw + 40));
        let label = |s: &str| p.code("2", &format!("{s:<pad$}", pad = idw + 4));
        let mut out = vec![];
        if !self.tasks.is_empty() {
            out.extend([String::new(), p.code("2", &"─".repeat(w))]);
            let mut tasks: Vec<&Recap> = self.tasks.iter().collect();
            // Failures last, so what failed and where its log is sit just above the counts.
            tasks.sort_by_key(|t| match t.end.outcome {
                Outcome::Passed => 0,
                Outcome::Failed => 2,
                _ => 1,
            });
            for t in tasks {
                out.push(recap_row(&p, t, &labels, w));
                if t.end.outcome == Outcome::Failed {
                    let log = match t.incomplete {
                        true => format!("{} (incomplete)", t.log),
                        false => t.log.clone(),
                    };
                    let indent = " ".repeat(idw + 4);
                    out.push(format!(
                        "{indent}{} {}",
                        p.code("2", "└─ log:"),
                        p.code("2;31", &log)
                    ));
                }
            }
            out.push(String::new());
        }
        let outcomes = [
            Outcome::Passed,
            Outcome::Failed,
            Outcome::Blocked,
            Outcome::Cancelled,
        ];
        let counts: Vec<String> = outcomes
            .into_iter()
            .filter_map(|o| {
                let n = self.tasks.iter().filter(|t| t.end.outcome == o).count();
                (n > 0).then(|| p.code(code(o), &format!("{n} {}", o.as_str())))
            })
            .collect();
        let body = match counts.is_empty() {
            true => "nothing to run".to_string(),
            false => counts.join(", "),
        };
        let total = p.code("2", &format!("(total {})", clock(self.seconds)));
        out.push(format!("{}{body} {total}", label("Summary:")));
        out.push(format!("{}{}", label("Report:"), self.report));
        out
    }
}

/// `✓ lint      passed      0:01`, `✗ doctest   failed (exit 1)`, `⊘ docs      blocked (by
/// doctest)`, at most `w` columns.
fn recap_row(p: &Paint, t: &Recap, labels: &Labels, w: usize) -> String {
    let o = t.end.outcome;
    let (g_code, id_code) = colors(o);
    let mut l = Line::default();
    l.push(glyph(o), p.code(g_code, glyph(o)));
    l.push(" ", " ".into());
    let id = labels.padded(&t.id);
    l.push(&id, p.code(id_code, &id));
    l.push("  ", "  ".into());
    match (o, t.end.detail.strip_prefix("blocked by ")) {
        (Outcome::Blocked, Some(culprit)) => {
            let culprit = labels.get(culprit);
            l.push("blocked (by ", p.code(g_code, "blocked (by "));
            l.push(culprit, p.code("31", culprit));
            l.push(")", p.code(g_code, ")"));
        }
        _ => {
            let word = match o {
                Outcome::Failed if !t.end.detail.is_empty() => {
                    format!("failed ({})", t.end.detail)
                }
                _ => o.as_str().to_string(),
            };
            l.push(&word, p.code(g_code, &word));
        }
    }
    let timed = match o {
        Outcome::Passed | Outcome::Failed => true,
        Outcome::Cancelled => t.end.seconds > 0.0,
        Outcome::Blocked => false,
    };
    let time = clock(t.end.seconds);
    if timed && l.width + 1 + width(&time) <= w {
        let pad = " ".repeat(w - l.width - width(&time));
        l.push(&pad, pad.clone());
        l.push(&time, p.code("2", &time));
    }
    fit(l.s, w).0
}

/// A node's end, as the run reports it.
#[derive(Clone)]
pub struct Finish {
    pub outcome: Outcome,
    pub seconds: f64,
    /// `exit 1`, `blocked by lint`, `cancelled`; empty for a pass.
    pub detail: String,
}

/// The end of the run, in order: lines, and ranges of a log to replay.
#[derive(Debug, PartialEq)]
pub enum End {
    Line(String),
    Replay {
        log: PathBuf,
        from: u64,
        to: Option<u64>,
    },
}

struct Node {
    log: PathBuf,
    start: Option<Instant>,
    stage: String,
    /// The current section's last lines, and how many it has had.
    ring: VecDeque<String>,
    lines: usize,
    /// The current section's log offsets, and whether it is still open.
    section: Option<(u64, Option<u64>)>,
    /// The log's length, counted from the lines written to it, and the ranges of it kept off the
    /// terminal while the block was drawn.
    written: u64,
    hidden: Vec<(u64, u64)>,
    log_error: Option<String>,
    done: Option<Finish>,
}

/// What fills a row's space before its time.
#[derive(Clone, Copy)]
enum Gap {
    Blank,
    /// A faint red rule, over failure output.
    Rule,
}

/// A line being built: its painted text and its width on screen.
#[derive(Default)]
struct Line {
    width: usize,
    s: String,
}

impl Line {
    fn push(&mut self, plain: &str, painted: String) {
        self.width += width(plain);
        self.s += &painted;
    }
}

/// The run's nodes as the live block shows them.
pub struct Board {
    nodes: IndexMap<String, Node>,
    /// In start order.
    running: Vec<String>,
    /// In finish order.
    fails: Vec<String>,
    skips: Vec<String>,
    /// Why the run is stopping, once it is.
    stopping: Option<RunStop>,
    t0: Instant,
    tail: usize,
    paint: Paint,
    /// One node at a time: its output streams above the block.
    streaming: bool,
    /// The IDs' labels at the width they were made for; a resize makes them again.
    labels: RefCell<Option<(usize, Labels)>>,
}

impl Board {
    /// `nodes` are every node of the plan, in plan order, with their logs.
    pub fn new(nodes: &[(String, PathBuf)], tail: usize, color: bool, now: Instant) -> Board {
        let node = |log: &PathBuf| Node {
            log: log.clone(),
            start: None,
            stage: String::new(),
            ring: VecDeque::new(),
            lines: 0,
            section: None,
            written: 0,
            hidden: vec![],
            log_error: None,
            done: None,
        };
        Board {
            nodes: nodes
                .iter()
                .map(|(id, log)| (id.clone(), node(log)))
                .collect(),
            running: vec![],
            fails: vec![],
            skips: vec![],
            stopping: None,
            t0: now,
            tail,
            paint: Paint(color),
            streaming: false,
            labels: RefCell::new(None),
        }
    }

    pub fn start(&mut self, id: &str, now: Instant) {
        if let Some(n) = self.nodes.get_mut(id) {
            n.start = Some(now);
            self.running.push(id.to_string());
        }
    }

    pub fn stage(&mut self, id: &str, stage: &str) {
        if let Some(n) = self.nodes.get_mut(id) {
            n.stage = stage.to_string();
        }
    }

    /// A command or `uv` call begins, its output at log offset `from`.
    pub fn section(&mut self, id: &str, from: u64) {
        if let Some(n) = self.nodes.get_mut(id) {
            n.section = Some((from, None));
            n.ring.clear();
            n.lines = 0;
        }
    }

    pub fn section_end(&mut self, id: &str, to: u64) {
        if let Some(n) = self.nodes.get_mut(id)
            && let Some((from, None)) = n.section
        {
            n.section = Some((from, Some(to)));
        }
    }

    /// One line of output, as written to the log, kept while a section is open; `hidden` when it
    /// was kept off the terminal.
    pub fn output(&mut self, id: &str, line: &str, hidden: bool) {
        let Some(n) = self.nodes.get_mut(id) else {
            return;
        };
        let at = n.written;
        n.written += line.len() as u64 + 1;
        if hidden {
            match n.hidden.last_mut() {
                Some((_, to)) if *to == at => *to = n.written,
                _ => n.hidden.push((at, n.written)),
            }
        }
        if matches!(n.section, Some((_, None))) {
            if n.ring.len() == RING {
                n.ring.pop_front();
            }
            n.ring.push_back(cut(line, 512));
            n.lines += 1;
        }
    }

    /// Marks `id`'s log failed with `error`; returns the log, and the ranges of it never shown.
    pub fn log_failed(&mut self, id: &str, error: &str) -> Option<(PathBuf, Vec<(u64, u64)>)> {
        let n = self.nodes.get_mut(id)?;
        n.log_error.get_or_insert_with(|| error.to_string());
        Some((n.log.clone(), std::mem::take(&mut n.hidden)))
    }

    /// A section's command line, as written to the log; tails and failure output show it painted.
    pub fn command(&mut self, id: &str, line: &str, hidden: bool) {
        self.output(id, line, hidden);
        let painted = cut(&paint_command(line, self.paint.0), 512);
        if let Some(n) = self.nodes.get_mut(id)
            && matches!(n.section, Some((_, None)))
            && let Some(l) = n.ring.back_mut()
        {
            *l = painted;
        }
    }

    /// From now on no two nodes run at once, so their output streams above the block whole: no
    /// tails, and no failure output under the rows or at the end.
    pub fn stream(&mut self) {
        (self.streaming, self.tail) = (true, 0);
    }

    pub fn streaming(&self) -> bool {
        self.streaming
    }

    /// Whether `id`'s log failed, so its output goes above the block, prefixed.
    pub fn streams(&self, id: &str) -> bool {
        self.nodes.get(id).is_some_and(|n| n.log_error.is_some())
    }

    pub fn finish(&mut self, id: &str, f: Finish) {
        let Some(n) = self.nodes.get_mut(id) else {
            return;
        };
        self.running.retain(|r| r != id);
        match f.outcome {
            // It leaves the block: the summary line counts it, the end table lists it.
            Outcome::Passed => {}
            Outcome::Failed => self.fails.push(id.to_string()),
            Outcome::Blocked | Outcome::Cancelled => self.skips.push(id.to_string()),
        }
        n.done = Some(f);
    }

    pub fn stop(&mut self, reason: RunStop) {
        self.stopping = Some(reason);
    }

    /// The IDs as the block shows them at `w` columns.
    pub(crate) fn labels(&self, w: usize) -> Ref<'_, Labels> {
        if self.labels.borrow().as_ref().is_none_or(|(at, _)| *at != w) {
            let ids = self.nodes.keys().map(String::as_str);
            *self.labels.borrow_mut() = Some((w, Labels::terminal(ids, w)));
        }
        Ref::map(self.labels.borrow(), |l| &l.as_ref().expect("made above").1)
    }

    /// The live block at `w` columns on a terminal of `h` rows: failures, each with the end of its
    /// output that fits, then skipped tasks, then the running rows and the summary.
    pub fn frame(&self, now: Instant, w: usize, h: usize) -> Vec<(String, usize)> {
        let labels = self.labels(w);
        let max = h.saturating_sub(1).max(1);
        let mut skipped: Vec<String> = self
            .skips
            .iter()
            .filter_map(|id| self.finished(id, &labels, w, Gap::Blank))
            .collect();
        // Failed and skipped rows take at most half the block: past that, skipped tasks fold into
        // one row, then the oldest failures into one, the newest keeping their own rows.
        let cap = (max / 2).max(2);
        if self.fails.len() + skipped.len() > cap && skipped.len() > 1 {
            let names: Vec<&str> = self.skips.iter().map(|id| labels.get(id)).collect();
            let text = format!("{} skipped: {}", self.skips.len(), names.join(", "));
            skipped = vec![format!(
                "{} {}",
                self.paint.code("33", "⊘"),
                self.paint.code("2", &text)
            )];
        }
        let own = cap.saturating_sub(skipped.len()).max(1);
        let (older, fails) = match self.fails.len() > own {
            true => self.fails.split_at(self.fails.len() - (own - 1)),
            false => (&[][..], &self.fails[..]),
        };
        let reserved = !older.is_empty() as usize + fails.len() + skipped.len();
        let block = self.block(now, &labels, w, max.saturating_sub(reserved));
        let mut room = max.saturating_sub(reserved + block.len());
        // Room is shared a line at a time, newest failure first, each taking the end of its output.
        let outs: Vec<Vec<String>> = fails.iter().map(|id| self.failure_lines(id, w)).collect();
        let totals: Vec<usize> = fails.iter().map(|id| self.failure_total(id)).collect();
        let mut shares = vec![0; outs.len()];
        loop {
            let before = room;
            for k in (0..outs.len()).rev() {
                if room > 0 && shares[k] < outs[k].len() {
                    shares[k] += 1;
                    room -= 1;
                }
            }
            if room == before {
                break;
            }
        }
        let mut lines = vec![];
        if !older.is_empty() {
            let more = if fails.is_empty() { "" } else { " more" };
            let names: Vec<&str> = older.iter().map(|id| labels.get(id)).collect();
            let text = format!("{}{more} failed: {}", older.len(), names.join(", "));
            lines.push(format!(
                "{} {}",
                self.paint.code("31", "✗"),
                self.paint.code("31", &text)
            ));
        }
        let gap = match self.streaming {
            true => Gap::Blank,
            false => Gap::Rule,
        };
        for (((id, out), &total), &n) in fails.iter().zip(&outs).zip(&totals).zip(&shares) {
            lines.extend(self.finished(id, &labels, w, gap));
            let shown = &out[out.len() - n..];
            if n >= 2 && n < total {
                let more = format!(
                    "⋮ {} earlier lines, in full when the run ends",
                    total - n + 1
                );
                lines.push(self.paint.code("2", &more));
                lines.extend(shown[1..].iter().cloned());
            } else {
                lines.extend(shown.iter().cloned());
            }
        }
        lines.extend(skipped);
        lines.extend(block);
        // The summary is last: if nothing else fits, it is what stays.
        let drop = lines.len().saturating_sub(max);
        lines.drain(..drop);
        lines.into_iter().map(|l| fit(l, w)).collect()
    }

    /// What a failure shows under its row during the run: its last section's lines, or why its
    /// log is incomplete.
    fn failure_lines(&self, id: &str, w: usize) -> Vec<String> {
        let n = &self.nodes[id];
        if self.streaming {
            return vec![];
        }
        match &n.log_error {
            Some(e) => vec![self.incomplete(e, w)],
            None => n
                .ring
                .iter()
                .map(|l| {
                    if self.paint.0 {
                        cut(l, w)
                    } else {
                        cut(&strip(l), w)
                    }
                })
                .collect(),
        }
    }

    fn failure_total(&self, id: &str) -> usize {
        let n = &self.nodes[id];
        if n.log_error.is_some() { 1 } else { n.lines }
    }

    fn incomplete(&self, error: &str, w: usize) -> String {
        let text = cut(&format!("log incomplete: {error}; output above"), w);
        self.paint.code("2;31", &text)
    }

    /// The running rows, each with its tail, then why the run is stopping, given 4 lines, and the
    /// summary, in at most `max` lines.
    fn block(&self, now: Instant, labels: &Labels, w: usize, max: usize) -> Vec<String> {
        let active = &self.running;
        let max = max.max(1);
        let notice = self.notice(labels, w).filter(|_| max >= 4);
        let fixed = 1 + notice.is_some() as usize;
        let (mut tail, mut shown) = (self.tail.min(max), active.len());
        while fixed + shown * (1 + tail) + (shown < active.len()) as usize > max
            && (tail > 0 || shown > 0)
        {
            if tail > 0 {
                tail -= 1;
            } else {
                shown -= 1;
            }
        }
        let ms = now.saturating_duration_since(self.t0).as_millis();
        let spin = DOTS[(ms / 80 % 10) as usize];
        let mut out = vec![];
        for id in &active[..shown] {
            let n = &self.nodes[id];
            let (stage, stage_code) = match &n.log_error {
                Some(_) => ("log write failed", "31"),
                None if self.stopping.is_some() => ("stopping", "33"),
                None if n.stage.starts_with("waiting for lock") => (n.stage.as_str(), "33"),
                None if n.stage.starts_with("running ") => (n.stage.as_str(), ""),
                None => (n.stage.as_str(), "2"),
            };
            let time = n
                .start
                .map(|s| clock(now.saturating_duration_since(s).as_secs_f64()));
            out.push(self.row(
                (spin, "36"),
                labels,
                id,
                "1",
                stage,
                stage_code,
                time,
                Gap::Blank,
                w,
            ));
            let lines = n.ring.iter().skip(n.ring.len().saturating_sub(tail));
            out.extend(lines.map(|l| {
                format!(
                    "  {}",
                    self.paint.code("2", &cut(&strip(l), w.saturating_sub(2)))
                )
            }));
            out.extend(std::iter::repeat_n(
                String::new(),
                tail.saturating_sub(n.ring.len()),
            ));
        }
        if shown < active.len() {
            out.push(
                self.paint
                    .code("2", &format!("  +{} more running", active.len() - shown)),
            );
        }
        let summary = self.summary(now, w, notice.is_some());
        out.extend(notice);
        out.push(summary);
        out
    }

    /// `stopping after Ctrl+C`, `stopping after lint failed (--fail-fast)`.
    fn notice(&self, labels: &Labels, w: usize) -> Option<String> {
        let cause = match self.stopping.as_ref()? {
            RunStop::FailFast { task } => {
                format!("after {} failed (--fail-fast)", labels.get(task))
            }
            RunStop::Signal { signal } => match *signal {
                libc::SIGINT => "after Ctrl+C".into(),
                libc::SIGTERM => "after SIGTERM".into(),
                libc::SIGHUP => "after SIGHUP".into(),
                n => format!("after signal {n}"),
            },
        };
        Some(self.paint.code("33", &cut(&format!("stopping {cause}"), w)))
    }

    /// Outcomes and running and queued tasks, then the run's time and how to stop it; `stopping`
    /// leads unless the `notice` line above says why.
    fn summary(&self, now: Instant, w: usize, notice: bool) -> String {
        let count = |o: Outcome| {
            self.nodes
                .values()
                .filter(|n| n.done.as_ref().is_some_and(|d| d.outcome == o))
                .count()
        };
        let queued = self
            .nodes
            .values()
            .filter(|n| n.start.is_none() && n.done.is_none())
            .count();
        let mut parts = vec![
            (count(Outcome::Passed), "passed", "32"),
            (count(Outcome::Failed), "failed", "1;31"),
            (count(Outcome::Blocked), "blocked", "33"),
            (count(Outcome::Cancelled), "cancelled", "2"),
            (self.running.len(), "running", "36"),
            (queued, "queued", "2"),
        ];
        parts.retain(|p| p.0 > 0);
        let mut words: Vec<(String, &str)> = parts
            .into_iter()
            .map(|(n, word, c)| (format!("{n} {word}"), c))
            .collect();
        if self.stopping.is_some() && !notice {
            words.insert(0, ("stopping".into(), "33"));
        }
        let mut l = Line::default();
        for (text, c) in &words {
            if l.width > 0 {
                l.push(" · ", self.paint.code("2", " · "));
            }
            l.push(text, self.paint.code(c, text));
        }
        let elapsed = clock(now.saturating_duration_since(self.t0).as_secs_f64());
        // A fail-fast stop is not the user's first Ctrl+C, so the next one does not kill.
        let right = match self.stopping {
            Some(RunStop::Signal { .. }) => format!("{elapsed} · ctrl+c again to kill"),
            Some(RunStop::FailFast { .. }) => elapsed.clone(),
            None => format!("{elapsed} · ctrl+c to stop"),
        };
        if let Some(right) = [&right, &elapsed]
            .into_iter()
            .find(|r| l.width + width(r) + 2 <= w)
        {
            let pad = " ".repeat(w - l.width - width(right));
            l.push(&pad, pad.clone());
            l.push(right, self.paint.code("2", right));
        }
        l.s
    }

    /// A finished node's row: `✓`/`✗`/`⊘`/`–`, its ID, its detail, and its time.
    fn finished(&self, id: &str, labels: &Labels, w: usize, gap: Gap) -> Option<String> {
        let n = self.nodes.get(id)?;
        let f = n.done.as_ref()?;
        let (g_code, id_code) = colors(f.outcome);
        let g = glyph(f.outcome);
        let time = match f.outcome {
            Outcome::Blocked => None,
            Outcome::Cancelled if n.start.is_none() => None,
            _ => Some(clock(f.seconds)),
        };
        let detail = match f.detail.strip_prefix("blocked by ") {
            Some(culprit) => format!("blocked by {}", labels.get(culprit)),
            None => f.detail.clone(),
        };
        let row = (g, g_code);
        Some(self.row(row, labels, id, id_code, &detail, g_code, time, gap, w))
    }

    /// `g id  detail ... time`, at most `w` columns: a detail that does not fit shortened
    /// (`run pytest`, `uv sync`, `waiting for lock`), then cut with `…`; below 40 columns without
    /// the time.
    #[allow(clippy::too_many_arguments)]
    fn row(
        &self,
        g: (&str, &str),
        labels: &Labels,
        id: &str,
        id_code: &str,
        detail: &str,
        detail_code: &str,
        time: Option<String>,
        gap: Gap,
        w: usize,
    ) -> String {
        let mut l = Line::default();
        l.push(g.0, self.paint.code(g.1, g.0));
        l.push(" ", " ".into());
        let id = labels.padded(id);
        l.push(&id, self.paint.code(id_code, &id));
        let time = time.filter(|_| w >= 40);
        let room = w.saturating_sub(l.width + 2 + time.as_ref().map_or(0, |t| width(t) + 1));
        let short;
        let detail = match detail {
            d if width(d) <= room => d,
            d if d.starts_with("waiting for lock") => "waiting for lock",
            d => match d.strip_prefix("running ") {
                Some(program) => {
                    short = format!("run {program}");
                    &short
                }
                None => d
                    .strip_prefix("provisioning (")
                    .and_then(|d| d.strip_suffix(')'))
                    .unwrap_or(d),
            },
        };
        let detail = elide(detail, room);
        if !detail.is_empty() {
            l.push("  ", "  ".into());
            // A blocked task's culprit in red, a running task's program in cyan.
            let split = [("blocked by ", "31"), ("running ", "36"), ("run ", "36")]
                .into_iter()
                .find_map(|(p, c)| detail.strip_prefix(p).map(|rest| (p, rest, c)));
            match split {
                Some((p, rest, c)) => {
                    l.push(p, self.paint.code(detail_code, p));
                    l.push(rest, self.paint.code(c, rest));
                }
                None => l.push(&detail, self.paint.code(detail_code, &detail)),
            }
        }
        if let Some(t) = time {
            let n = w.saturating_sub(l.width + width(&t));
            match gap {
                Gap::Rule if n >= 3 => {
                    let line = "─".repeat(n - 2);
                    l.push(
                        &format!(" {line} "),
                        format!(" {} ", self.paint.code("2;31", &line)),
                    );
                }
                _ => {
                    let pad = " ".repeat(n);
                    l.push(&pad, pad.clone());
                }
            }
            l.push(&t, self.paint.code("2", &t));
        }
        fit(l.s, w).0
    }

    /// The end of the run, replacing the block: each failure's row and the output of its
    /// last section that was not shown. The end table (`Summary`) follows.
    pub fn ending(&self, w: usize) -> Vec<End> {
        let labels = self.labels(w);
        let mut v = vec![];
        // Streamed, the failures' output is above already.
        for id in self.fails.iter().filter(|_| !self.streaming) {
            v.extend(self.finished(id, &labels, w, Gap::Rule).map(End::Line));
            let n = &self.nodes[id];
            match (&n.log_error, n.section) {
                (Some(e), _) => v.push(End::Line(self.incomplete(e, w))),
                // Only what the block kept off the terminal: the rest was shown as it came.
                (None, Some((from, to))) => v.extend(n.hidden.iter().filter_map(|&(a, b)| {
                    let (a, b) = (a.max(from), to.map_or(b, |to| b.min(to)));
                    (a < b).then(|| End::Replay {
                        log: n.log.clone(),
                        from: a,
                        to: Some(b),
                    })
                })),
                (None, None) => {}
            }
        }
        v
    }
}

/// `text` in `w` columns, ending in `…` when cut.
fn elide(text: &str, w: usize) -> String {
    match w == 0 || width(text) <= w {
        true => cut(text, w),
        false => format!("{}…", cut(text, w - 1)),
    }
}

/// `line` cut to `w` columns if wider, with its width.
fn fit(line: String, w: usize) -> (String, usize) {
    let n = width(&line);
    match n > w {
        true => {
            let l = cut(&line, w);
            let n = width(&l);
            (l, n)
        }
        false => (line, n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sched::Outcome::{self, *};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};
    use unicode_width::UnicodeWidthStr;

    const S: Duration = Duration::from_secs(1);

    fn board(ids: &[&str], tail: usize) -> (Board, Instant) {
        colored(ids, tail, false)
    }

    fn colored(ids: &[&str], tail: usize, color: bool) -> (Board, Instant) {
        let t0 = Instant::now();
        let nodes: Vec<(String, PathBuf)> = ids
            .iter()
            .map(|id| {
                (
                    id.to_string(),
                    PathBuf::from(format!("/r/.zox/logs/1/{id}.log")),
                )
            })
            .collect();
        (Board::new(&nodes, tail, color, t0), t0)
    }

    fn text(f: &[(String, usize)]) -> Vec<String> {
        f.iter().map(|l| l.0.trim_end().to_string()).collect()
    }

    fn row(w: usize, left: &str, right: &str) -> String {
        format!(
            "{left}{}{right}",
            " ".repeat(w - width(left) - width(right))
        )
    }

    fn rule(w: usize, left: &str, right: &str) -> String {
        let n = w - width(left) - width(right) - 2;
        format!("{left} {} {right}", "─".repeat(n))
    }

    fn done(outcome: Outcome, secs: u64, detail: &str) -> Finish {
        Finish {
            outcome,
            seconds: secs as f64,
            detail: detail.into(),
        }
    }

    fn recap(id: &str, end: Finish, incomplete: bool) -> Recap {
        Recap {
            id: id.into(),
            end,
            log: format!(".zox/logs/1/{id}.log"),
            incomplete,
        }
    }

    /// `id` ran, printed `lines` lines (`line 1`…), and failed with exit 1 after `secs`.
    fn fail(b: &mut Board, id: &str, t0: Instant, lines: usize, secs: u64) {
        b.start(id, t0);
        b.section(id, 0);
        for i in 1..=lines {
            b.output(id, &format!("line {i}"), true);
        }
        b.section_end(id, 100);
        b.finish(id, done(Failed, secs, "exit 1"));
    }

    fn run(b: &mut Board, id: &str, t0: Instant, stage: &str, lines: usize) {
        b.start(id, t0);
        b.stage(id, stage);
        b.section(id, 0);
        for i in 1..=lines {
            b.output(id, &format!("{id} {i}"), true);
        }
    }

    #[test]
    fn running_rows_keep_their_tail_rows_from_the_start() {
        let (mut b, t0) = board(&["lint", "test"], 2);
        b.start("lint", t0);
        b.stage("lint", "running ruff");
        b.section("lint", 0);
        b.output("lint", "checking", true);
        b.start("test", t0);
        b.stage("test", "provisioning (uv sync)");
        assert_eq!(
            text(&b.frame(t0 + 7 * S, 79, 24)),
            [
                row(79, "⠧ lint      running ruff", "0:07"),
                "  checking".into(),
                "".into(),
                row(79, "⠧ test      provisioning (uv sync)", "0:07"),
                "".into(),
                "".into(),
                row(79, "2 running", "0:07 · ctrl+c to stop"),
            ]
        );
    }

    #[test]
    fn summary_leaves_out_zeros_and_shows_stopping() {
        let (mut b, t0) = board(&["a", "b", "c"], 0);
        b.start("a", t0);
        b.finish("a", done(Passed, 1, ""));
        b.start("b", t0);
        let last = |b: &Board| text(&b.frame(t0 + 3 * S, 79, 24)).pop().unwrap();
        assert_eq!(
            last(&b),
            row(
                79,
                "1 passed · 1 running · 1 queued",
                "0:03 · ctrl+c to stop"
            )
        );
        b.stop(RunStop::Signal {
            signal: libc::SIGINT,
        });
        let f = text(&b.frame(t0 + 3 * S, 79, 24));
        assert_eq!(
            f[f.len() - 3..],
            [
                row(79, "⠧ b         stopping", "0:03"),
                "stopping after Ctrl+C".into(),
                row(
                    79,
                    "1 passed · 1 running · 1 queued",
                    "0:03 · ctrl+c again to kill"
                ),
            ]
        );
        // Without room for the notice, the summary says it.
        let f = text(&b.frame(t0 + 3 * S, 79, 4));
        assert_eq!(
            f.last().unwrap(),
            &row(
                79,
                "stopping · 1 passed · 1 running · 1 queued",
                "0:03 · ctrl+c again to kill"
            )
        );
    }

    #[test]
    fn a_fail_fast_stop_names_the_failure_and_does_not_offer_a_kill() {
        let (mut b, t0) = board(&["tests", "lint"], 0);
        run(&mut b, "tests", t0, "running pytest", 0);
        fail(&mut b, "lint", t0, 0, 1);
        b.stop(RunStop::FailFast {
            task: "lint".into(),
        });
        let f = text(&b.frame(t0 + 2 * S, 79, 12));
        assert_eq!(
            f[1..],
            [
                row(79, "⠴ tests     stopping", "0:02"),
                "stopping after lint failed (--fail-fast)".into(),
                row(79, "1 failed · 1 running", "0:02"),
            ]
        );
    }

    fn doctest_and_test(h: usize) -> Vec<String> {
        let (mut b, t0) = board(&["doctest", "test"], 5);
        fail(&mut b, "doctest", t0, 30, 18);
        run(&mut b, "test", t0, "running pytest", 5);
        text(&b.frame(t0 + 7 * S, 79, h))
    }

    #[test]
    fn a_failure_shows_the_end_of_its_output_that_fits() {
        let mut want = vec![
            rule(79, "✗ doctest   exit 1", "0:18"),
            "⋮ 26 earlier lines, in full when the run ends".into(),
        ];
        want.extend((27..=30).map(|i| format!("line {i}")));
        want.push(row(79, "⠧ test      running pytest", "0:07"));
        want.extend((1..=5).map(|i| format!("  test {i}")));
        want.push(row(79, "1 failed · 1 running", "0:07 · ctrl+c to stop"));
        assert_eq!(doctest_and_test(14), want);
    }

    #[test]
    fn a_failure_with_room_for_one_line_shows_its_last_line() {
        let f = doctest_and_test(10);
        assert_eq!(f[1], "line 30");
        assert!(!f.iter().any(|l| l.starts_with('⋮')), "{f:#?}");
    }

    #[test]
    fn skipped_tasks_fold_then_old_failures_fold() {
        let ids = ["f1", "f2", "f3", "f4", "f5", "s1", "s2", "s3"];
        let (mut b, t0) = board(&ids, 5);
        for f in ["f1", "f2", "f3", "f4"] {
            fail(&mut b, f, t0, 0, 1);
        }
        for s in ["s1", "s2", "s3"] {
            b.finish(s, done(Blocked, 0, "blocked by f1"));
        }
        let f = text(&b.frame(t0 + 9 * S, 79, 12));
        assert_eq!(f.len(), 6, "{f:#?}");
        for (l, id) in f.iter().zip(["f1", "f2", "f3", "f4"]) {
            assert!(l.starts_with(&format!("✗ {id}")) && l.contains('─'), "{l}");
        }
        assert_eq!(f[4], "⊘ 3 skipped: s1, s2, s3");
        // f5 has not run yet.
        assert_eq!(
            f[5],
            row(
                79,
                "4 failed · 3 blocked · 1 queued",
                "0:09 · ctrl+c to stop"
            )
        );

        fail(&mut b, "f5", t0, 0, 1);
        let f = text(&b.frame(t0 + 9 * S, 79, 12));
        assert_eq!(f[0], "✗ 2 more failed: f1, f2");
        for (l, id) in f[1..4].iter().zip(["f3", "f4", "f5"]) {
            assert!(l.starts_with(&format!("✗ {id}")) && l.contains('─'), "{l}");
        }
        let f = text(&b.frame(t0 + 9 * S, 79, 4));
        assert_eq!(f[0], "✗ 5 failed: f1, f2, f3, f4, f5");
    }

    #[test]
    fn running_rows_shrink_tails_then_fold() {
        let ids: Vec<String> = (0..30).map(|i| format!("t{i:02}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let (mut b, t0) = board(&ids[..6], 5);
        for id in &ids[..6] {
            run(&mut b, id, t0, "running pytest", 5);
        }
        assert_eq!(b.frame(t0 + S, 79, 24).len(), 6 * 3 + 1);
        let (mut b, t0) = board(&ids, 5);
        for id in &ids {
            run(&mut b, id, t0, "running pytest", 5);
        }
        let f = text(&b.frame(t0 + S, 79, 24));
        assert_eq!(f.len(), 23);
        assert_eq!(f[21], "  +9 more running");
    }

    #[test]
    fn long_ids_are_shortened_in_the_middle() {
        let id = "test[python=3.12,django=5.0,extra=long-value]";
        let (mut b, t0) = board(&[id], 0);
        run(&mut b, id, t0, "running pytest", 0);
        let f = text(&b.frame(t0 + S, 79, 24));
        assert!(f[0].contains("test[python=…a=long-value]"), "{}", f[0]);
    }

    #[test]
    fn colliding_labels_keep_the_values_that_differ() {
        let id = |device| format!("test[device=abcdefghijk-{device}-shared,python=3.13-ft]");
        let (gpu, cpu) = (id("GPU"), id("CPU"));
        for w in [39, 49, 79] {
            let l = Labels::terminal([gpu.as_str(), cpu.as_str()].into_iter(), w);
            assert!(
                l.get(&gpu).contains("GPU") && l.get(&cpu).contains("CPU"),
                "{w}"
            );
            assert!(width(l.get(&gpu)) <= (w / 3).max(8), "{}", l.get(&gpu));
        }
    }

    #[test]
    fn labels_keep_every_value_that_tells_ids_apart() {
        let labels = |ids: &[String], w| {
            let l = Labels::terminal(ids.iter().map(String::as_str), w);
            ids.iter()
                .map(|id| l.get(id).to_owned())
                .collect::<Vec<_>>()
        };
        // Two groups that shorten alike, apart by their python version, keep it.
        let ids = [
            ("3.12", "4.2"),
            ("3.12", "5.0"),
            ("3.13", "4.2"),
            ("3.13", "5.0"),
        ]
        .map(|(p, d)| format!("test[python={p},django={d},extra=long-value]"));
        assert_eq!(
            labels(&ids, 99),
            [
                "test[…3.12,django=4.2]",
                "test[…3.12,django=5.0]",
                "test[…3.13,django=4.2]",
                "test[…3.13,django=5.0]"
            ]
        );
        // A value stays whole, not cut where the IDs begin to differ.
        let ids = ["GPU", "GTX"].map(|d| format!("test[device={d},python=3.13-free-threaded]"));
        assert_eq!(labels(&ids, 79), ["test[…GPU]", "test[…GTX]"]);
        // Task names that differ are not shown as a matrix value.
        let ids =
            ["api", "web"].map(|n| format!("integration-tests-for-the-{n}-server[python=3.12]"));
        assert_eq!(
            labels(&ids, 79),
            ["…api-server[python=3.12]", "…web-server[python=3.12]"]
        );
    }

    #[test]
    fn without_a_terminal_the_end_table_keeps_whole_ids() {
        let id = "a-task-name-much-longer-than-half-of-eighty-columns";
        let s = Summary {
            tasks: vec![recap(id, done(Passed, 1, ""), false)],
            seconds: 1.0,
            report: "r".into(),
        };
        let row = &s.lines(None, false)[2];
        assert!(row.starts_with(&format!("✓ {id}  passed ")), "{row}");
        // Wider than 80 columns only as the ID needs: the rest of the row keeps 40.
        assert_eq!(width(row), id.len() + 40, "{row}");
        let row = &s.lines(Some(79), false)[2];
        assert!(!row.contains(id) && width(row) == 79, "{row}");
    }

    #[test]
    fn narrow_terminals_shorten_the_stage_then_drop_the_time() {
        let (mut b, t0) = board(&["lint", "doctest", "docs"], 0);
        run(&mut b, "lint", t0, "running ruff --fix --unsafe-fixes", 0);
        fail(&mut b, "doctest", t0, 0, 2);
        b.finish("docs", done(Blocked, 0, "blocked by doctest"));
        let f = text(&b.frame(t0 + 7 * S, 49, 24));
        assert_eq!(f[0], rule(49, "✗ doctest   exit 1", "0:02"));
        assert_eq!(f[1], "⊘ docs      blocked by doctest");
        assert_eq!(
            f[2],
            row(49, "⠧ lint      run ruff --fix --unsafe-fixes", "0:07")
        );
        assert_eq!(
            text(&b.frame(t0 + 7 * S, 39, 24))[2],
            "⠧ lint      run ruff --fix --unsafe-fi…"
        );
        assert_eq!(
            text(&b.frame(t0 + 7 * S, 30, 24))[2],
            "⠧ lint      run ruff --fix --…"
        );
    }

    #[test]
    fn the_end_shows_every_failure_with_its_output() {
        let (mut b, t0) = board(&["f1", "f2", "s1"], 5);
        b.start("f1", t0);
        b.output("f1", "before", true);
        b.section("f1", 7);
        // Its second line was shown while the block was not on screen.
        for (line, hidden) in [
            ("x".repeat(99), true),
            ("y".repeat(39), false),
            ("z".repeat(99), true),
        ] {
            b.output("f1", &line, hidden);
        }
        b.section_end("f1", 247);
        b.finish("f1", done(Failed, 18, "exit 1"));
        b.start("f2", t0);
        b.log_failed("f2", "No space left on device (os error 28)");
        assert!(b.streams("f2") && !b.streams("f1"));
        b.finish("f2", done(Failed, 2, "log write failed"));
        b.finish("s1", done(Blocked, 0, "blocked by f1"));
        assert_eq!(
            b.ending(79),
            vec![
                End::Line(rule(79, "✗ f1        exit 1", "0:18")),
                End::Replay {
                    log: "/r/.zox/logs/1/f1.log".into(),
                    from: 7,
                    to: Some(107)
                },
                End::Replay {
                    log: "/r/.zox/logs/1/f1.log".into(),
                    from: 147,
                    to: Some(247)
                },
                End::Line(rule(79, "✗ f2        log write failed", "0:02")),
                End::Line(
                    "log incomplete: No space left on device (os error 28); output above".into()
                ),
            ]
        );
    }

    #[test]
    fn the_end_table_lists_passes_then_skipped_then_failures() {
        let s = Summary {
            tasks: vec![
                recap("lint", done(Passed, 1, ""), false),
                recap("doctest", done(Failed, 4, "exit 1"), false),
                recap("docs", done(Blocked, 0, "blocked by doctest"), false),
                recap("unit", done(Passed, 3, ""), false),
                recap("big", done(Failed, 2, "log write failed"), true),
                recap("slow", done(Cancelled, 5, "cancelled"), false),
                recap("never", done(Cancelled, 0, "cancelled"), false),
            ],
            seconds: 8.0,
            report: ".zox/logs/1/report.json".into(),
        };
        assert_eq!(
            s.lines(Some(79), false),
            [
                String::new(),
                "─".repeat(79),
                row(79, "✓ lint      passed", "0:01"),
                row(79, "✓ unit      passed", "0:03"),
                "⊘ docs      blocked (by doctest)".into(),
                row(79, "– slow      cancelled", "0:05"),
                "– never     cancelled".into(),
                row(79, "✗ doctest   failed (exit 1)", "0:04"),
                "            └─ log: .zox/logs/1/doctest.log".into(),
                row(79, "✗ big       failed (log write failed)", "0:02"),
                "            └─ log: .zox/logs/1/big.log (incomplete)".into(),
                String::new(),
                "Summary:    2 passed, 2 failed, 1 blocked, 2 cancelled (total 0:08)".into(),
                "Report:     .zox/logs/1/report.json".into(),
            ]
        );
        let empty = Summary {
            tasks: vec![],
            seconds: 0.0,
            report: "r.json".into(),
        };
        assert_eq!(
            empty.lines(Some(79), false),
            [
                "Summary:    nothing to run (total 0:00)",
                "Report:     r.json"
            ]
        );
    }

    #[test]
    fn a_failed_row_is_bold_red_with_a_faint_red_rule() {
        let mut rows = vec![];
        for color in [true, false] {
            let (mut b, t0) = colored(&["f1"], 5, color);
            fail(&mut b, "f1", t0, 0, 18);
            rows.push(b.frame(t0 + S, 79, 24)[0].0.clone());
        }
        let (on, off) = (&rows[0], &rows[1]);
        for code in ["\x1b[1;31mf1", "\x1b[2;31m─", "\x1b[2m0:18\x1b[0m"] {
            assert!(on.contains(code), "{on:?} lacks {code:?}");
        }
        assert_eq!(&strip(on), off);
        assert!(!off.contains('\x1b'));
        let s = Summary {
            tasks: vec![
                recap("f1", done(Failed, 18, "exit 1"), false),
                recap("ok", done(Passed, 1, ""), false),
                recap("s1", done(Blocked, 0, "blocked by f1"), false),
            ],
            seconds: 20.0,
            report: "r.json".into(),
        };
        let c = s.lines(Some(79), true).join("\n");
        for code in [
            "\x1b[2m───",
            "\x1b[32m✓\x1b[0m",
            "\x1b[31m✗\x1b[0m \x1b[1;31mf1",
            "\x1b[31mfailed (exit 1)\x1b[0m",
            "\x1b[2m0:18\x1b[0m",
            "\x1b[2m└─ log:\x1b[0m \x1b[2;31m.zox/logs/1/f1.log\x1b[0m",
            "\x1b[33mblocked (by \x1b[0m\x1b[31mf1\x1b[0m\x1b[33m)\x1b[0m",
            "\x1b[32m1 passed\x1b[0m",
            "\x1b[1;31m1 failed\x1b[0m",
            "\x1b[2mSummary:",
        ] {
            assert!(c.contains(code), "{c:?} lacks {code:?}");
        }
        let plain: Vec<String> = s.lines(Some(79), true).iter().map(|l| strip(l)).collect();
        assert_eq!(plain, s.lines(Some(79), false));
    }

    #[test]
    fn block_lines_keep_what_a_terminal_would_show() {
        let (mut b, t0) = board(&["t", "u"], 2);
        run(&mut b, "t", t0, "running pytest", 0);
        b.output("t", "\x1b[32mPASSED\x1b[0m 50%\r\x1b[1m 60%\x07", true);
        b.output("t", "done\r", true);
        let f = text(&b.frame(t0 + S, 79, 24));
        assert_eq!(f[1..3], ["   60%", "  done"]);
        let (mut b, t0) = colored(&["f"], 0, true);
        b.start("f", t0);
        b.section("f", 0);
        b.output("f", "\x1b[31mred", true);
        b.section_end("f", 10);
        b.finish("f", done(Failed, 1, "exit 1"));
        assert_eq!(b.frame(t0 + S, 79, 24)[1].0, "\x1b[31mred\x1b[0m");
    }

    #[test]
    fn no_line_is_wider_than_the_screen() {
        let long = "test[python=3.12,django=5.0,extra=long-value]";
        let (mut b, t0) = board(&[long, "rocket", "heart", "f", "s"], 5);
        run(&mut b, long, t0, "running pytest", 0);
        b.output(long, &"界".repeat(100), true);
        run(&mut b, "rocket", t0, "running pytest", 0);
        b.output("rocket", &"🚀".repeat(100), true);
        run(&mut b, "heart", t0, "running pytest", 0);
        b.output("heart", &"❤️".repeat(100), true);
        fail(&mut b, "f", t0, 3, 2);
        b.finish("s", done(Blocked, 0, "blocked by f"));
        let f = text(&b.frame(t0 + S, 79, 24));
        let count = |c: char| f.iter().map(|l| l.matches(c).count()).max().unwrap();
        assert_eq!((count('界'), count('🚀')), (38, 38));
        for w in [1, 5, 19, 39, 59, 79] {
            for h in [2, 24] {
                let f = b.frame(t0 + S, w, h);
                assert!(f.len() < h, "{w}x{h}: {} lines", f.len());
                for (l, n) in &f {
                    assert!(cols(l) <= w && *n == cols(l), "{w}x{h}: {l:?}");
                }
            }
            for e in b.ending(w) {
                if let End::Line(l) = e {
                    assert!(cols(&l) <= w, "{w}: {l:?}");
                }
            }
        }
    }

    /// Columns as `unicode-width` measures the whole visible text: the check `width` must pass.
    fn cols(s: &str) -> usize {
        UnicodeWidthStr::width(strip(s).as_str())
    }

    #[test]
    fn sequences_are_measured_and_cut_whole() {
        for unit in [
            "❤️",
            "1️⃣",
            "👍🏽",
            "🏳️‍🌈",
            "👨‍👩‍👧",
            "\u{644}\u{627}",
            "e\u{301}",
            "界",
            "a",
        ] {
            let s = format!("\x1b[31m{}", unit.repeat(100));
            assert_eq!(width(&s), cols(&s), "{unit}");
            for n in [0, 1, 2, 5, 39, 79] {
                let c = cut(&s, n);
                assert!(cols(&c) <= n, "{unit} at {n}: {} columns", cols(&c));
                assert!(
                    cols(&c) + 2 > n,
                    "{unit} at {n}: only {} columns kept",
                    cols(&c)
                );
            }
        }
    }

    #[test]
    fn wide_ids_are_shortened_and_padded_by_columns() {
        let id = format!("test[device={}]", "界".repeat(40));
        let (mut b, t0) = board(&[&id], 0);
        run(&mut b, &id, t0, "running pytest", 0);
        let f = text(&b.frame(t0 + 7 * S, 79, 24));
        let at = f[0].find("running pytest").expect(&f[0]);
        // The glyph and its space, an ID column of 26 (a third of 79), then two spaces.
        assert_eq!(cols(&f[0][..at]), 2 + 26 + 2, "{}", f[0]);
        assert!(f[0].starts_with("⠧ test[device=…界界界界界界]"), "{}", f[0]);
    }

    #[test]
    fn a_huge_tail_fits_the_screen() {
        let (mut b, t0) = board(&["t"], usize::MAX);
        run(&mut b, "t", t0, "running pytest", 3);
        let f = text(&b.frame(t0 + S, 79, 24));
        assert_eq!(f.len(), 23);
        assert_eq!(f[1..4], ["  t 1", "  t 2", "  t 3"]);
    }

    #[test]
    fn a_failed_log_gives_the_ranges_never_shown() {
        let (mut b, _) = board(&["t"], 5);
        b.output("t", "ab", true);
        b.output("t", "c", true);
        b.output("t", "shown", false);
        b.output("t", "d", true);
        let (_, ranges) = b.log_failed("t", "e").unwrap();
        assert_eq!(ranges, [(0, 5), (11, 13)]);
    }

    #[test]
    fn command_lines_quote_what_a_shell_would_split() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            command_line(&argv(&["uv", "sync", "--locked"])),
            "$ uv sync --locked"
        );
        assert_eq!(
            command_line(&argv(&["pytest", "-k", "not slow", "it's", ""])),
            "$ pytest -k 'not slow' 'it'\\''s' ''"
        );
        assert_eq!(
            paint_command("$ uv sync", true),
            "\x1b[2m$\x1b[0m \x1b[36muv sync\x1b[0m"
        );
        assert_eq!(paint_command("$ uv sync", false), "$ uv sync");
        // One line, whatever the arguments hold, as bash's `printf %q` writes it.
        assert_eq!(
            command_line(&argv(&["python", "-c", "a\nb", "it's\t\\\x1b\u{85}"])),
            r"$ python -c $'a\nb' $'it\'s\t\\\x1b\u0085'"
        );
    }

    #[test]
    fn a_streaming_board_keeps_no_tails_and_ends_with_the_recap() {
        let (mut b, t0) = board(&["f", "t"], 5);
        b.stream();
        assert!(b.streaming());
        run(&mut b, "t", t0, "running pytest", 3);
        assert_eq!(text(&b.frame(t0 + S, 79, 24)).len(), 2);
        fail(&mut b, "f", t0, 2, 1);
        let f = text(&b.frame(t0 + S, 79, 24));
        assert!(f[0].starts_with("✗ f") && !f[0].contains('─'), "{f:#?}");
        assert!(f[1].contains("running pytest"), "{f:#?}");
        // Its output is above already; the end table lists it.
        assert_eq!(b.ending(79), []);
    }

    #[test]
    fn rows_on_screen_counts_every_line_once_at_least() {
        assert_eq!(rows_on_screen(&[0, 79, 0], 40), 4);
        assert_eq!(rows_on_screen(&[0, 0], 80), 2);
        assert_eq!(rows_on_screen(&[80], 80), 1);
    }

    #[test]
    fn a_pass_leaves_the_block_and_only_its_count_stays() {
        let (mut b, t0) = board(&["ok", "t"], 5);
        b.start("ok", t0);
        b.finish("ok", done(Passed, 1, ""));
        run(&mut b, "t", t0, "running pytest", 0);
        let f = text(&b.frame(t0 + S, 79, 24));
        assert!(!f.iter().any(|l| l.contains("ok")), "{f:#?}");
        assert!(
            f.last().unwrap().starts_with("1 passed · 1 running"),
            "{f:#?}"
        );
        assert_eq!(b.ending(79), []);
    }
}
