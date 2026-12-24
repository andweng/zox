//! What a finished run leaves for CI hosts, beside `report.json`: a JUnit file, and a table on
//! the run's page on GitHub Actions.

use crate::exec::Report;
use crate::sched::{Outcome, RunStop};
use crate::sys::StopCause;
use crate::tui::{Finish, Summary, clock, glyph};
use anyhow::Context;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// How much of a failed task's log the table shows, and for how many of them.
const LINES: usize = 50;
const BYTES: usize = 16 * 1024;
const FAILURES: usize = 20;
/// The largest summary GitHub takes from a step.
const LIMIT: u64 = 1 << 20;
/// How much of a log's end is read to find those lines.
/// ponytail: a log whose colors fill this shows fewer lines; read further back if one does.
const READ: u64 = 1 << 20;

/// Every task and build as a JUnit test case, in plan order. It holds no output: a CI host masks
/// secrets in a job's log, but not in a file the job uploads.
pub fn junit(s: &Summary) -> String {
    let count = |outcomes: &[Outcome]| {
        let hit = |t: &&crate::tui::Recap| outcomes.contains(&t.end.outcome);
        s.tasks.iter().filter(hit).count()
    };
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites time=\"{0:.3}\">\n  \
         <testsuite name=\"zox\" tests=\"{1}\" failures=\"{2}\" errors=\"0\" skipped=\"{3}\" \
         time=\"{0:.3}\">\n",
        s.seconds,
        s.tasks.len(),
        count(&[Outcome::Failed]),
        count(&[Outcome::Blocked, Outcome::Cancelled]),
    );
    for t in &s.tasks {
        let (id, why) = (xml(&t.id), xml(&reason(&t.end)));
        out += &format!(
            "    <testcase classname=\"zox\" name=\"{id}\" time=\"{:.3}\"",
            t.end.seconds
        );
        // GitLab shows the element's text, other readers its `message`.
        out += &match t.end.outcome {
            Outcome::Passed => "/>\n".to_string(),
            Outcome::Failed => format!(
                ">\n      <failure message=\"{why}\">{why}; see {id} in the job's log</failure>\n    \
                 </testcase>\n"
            ),
            Outcome::Blocked | Outcome::Cancelled => {
                format!(">\n      <skipped message=\"{why}\">{why}</skipped>\n    </testcase>\n")
            }
        };
    }
    out + "  </testsuite>\n</testsuites>\n"
}

/// `failed (exit 1)`, `blocked by lint`, `cancelled`, `passed`.
fn reason(end: &Finish) -> String {
    match end.outcome {
        Outcome::Failed if !end.detail.is_empty() => format!("failed ({})", end.detail),
        Outcome::Blocked if !end.detail.is_empty() => end.detail.clone(),
        o => o.as_str().to_string(),
    }
}

/// `s` as XML text or an attribute's value; a character XML 1.0 forbids becomes U+FFFD.
fn xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out += "&amp;",
            '<' => out += "&lt;",
            '>' => out += "&gt;",
            '"' => out += "&quot;",
            '\t' | '\n' | '\r' => out.push(c),
            '\0'..='\x1f' | '\u{fffe}' | '\u{ffff}' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// The run as Markdown for a GitHub job's page: every task's outcome in plan order, and the end
/// of each failed task's log. `s` and `r` hold the same tasks in the same order.
pub fn table(s: &Summary, r: &Report) -> String {
    let count = |o| s.tasks.iter().filter(|t| t.end.outcome == o).count();
    let counts: Vec<String> = [
        Outcome::Failed,
        Outcome::Blocked,
        Outcome::Cancelled,
        Outcome::Passed,
    ]
    .into_iter()
    .filter(|&o| count(o) > 0)
    .map(|o| format!("{} {}", count(o), o.as_str()))
    .collect();
    let mark = match count(Outcome::Passed) == s.tasks.len() {
        true => Outcome::Passed,
        false => Outcome::Failed,
    };
    let counts = match counts.is_empty() {
        true => "nothing to run".to_string(),
        false => counts.join(", "),
    };
    let mut out = format!("### {} zox: {counts} ({})\n", glyph(mark), clock(s.seconds));
    match &r.stop {
        None => {}
        Some(RunStop::FailFast { task }) => {
            out += &format!("\nStopped after {} failed (`--fail-fast`).\n", span(task));
        }
        Some(RunStop::Signal { signal }) => {
            // Nobody pressed Ctrl+C: a cancelled job sends the signal.
            let name = match signal {
                StopCause::Interrupt if cfg!(unix) => "SIGINT",
                s => s.label(),
            };
            out += &format!("\nStopped by {name}.\n");
        }
    }
    if s.tasks.is_empty() {
        return out;
    }
    out += "\n| Task | Result | Time |\n| --- | --- | --- |\n";
    for t in &s.tasks {
        let o = t.end.outcome;
        let result = match (o, t.end.detail.strip_prefix("blocked by ")) {
            (Outcome::Blocked, Some(culprit)) => format!("blocked by {}", span(culprit)),
            _ => reason(&t.end),
        };
        let time = match o {
            Outcome::Passed | Outcome::Failed => clock(t.end.seconds),
            Outcome::Cancelled if t.end.seconds > 0.0 => clock(t.end.seconds),
            _ => String::new(),
        };
        out += &format!("| {} | {} {result} | {time} |\n", span(&t.id), glyph(o));
    }
    let failed = || r.tasks.iter().filter(|t| t.outcome == Outcome::Failed);
    for t in failed().take(FAILURES) {
        let id = span(&t.id);
        out += &match end_of_log(&t.log, t.whole_from) {
            Err(_) => format!("\n{id}: its log can't be read.\n"),
            Ok(lines) if lines.is_empty() => {
                format!("\n{id}: its log has no lines short enough to show here.\n")
            }
            Ok(lines) => {
                let text = lines.join("\n");
                let fence = "`".repeat(3.max(backticks(&text) + 1));
                format!(
                    "\n<details><summary>{}: the end of its log</summary>\n\n{fence}text\n{text}\n\
                     {fence}\n\n</details>\n",
                    xml(&t.id)
                )
            }
        };
    }
    match failed().count().saturating_sub(FAILURES) {
        0 => {}
        1 => out += "\n1 more task failed; the job's log has its output.\n",
        n => out += &format!("\n{n} more tasks failed; the job's log has their output.\n"),
    }
    out
}

/// Adds `md` to a GitHub step's summary `file`, below what the step's other programs wrote there.
pub fn append(file: &Path, md: &str) -> anyhow::Result<()> {
    let old = std::fs::metadata(file).map_or(0, |m| m.len());
    // The blank line ends whatever block the text above left open.
    let text = match old {
        0 => md.to_string(),
        _ => format!("\n\n{md}"),
    };
    if old + text.len() as u64 > LIMIT {
        anyhow::bail!("the job's summary would pass GitHub's 1 MiB limit; zox left its table out");
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .with_context(|| format!("cannot write {}", file.display()))
}

/// The last lines of `log`, without colors: at most `LINES` of them and `BYTES` bytes. GitHub
/// masks secrets in the summary, but would miss a piece of one, so no line is ever cut, and those
/// before `whole_from`, where the log itself holds a piece of a line, are left out.
fn end_of_log(log: &Path, whole_from: u64) -> anyhow::Result<Vec<String>> {
    let mut file = std::fs::File::open(log)?;
    let tail = file.metadata()?.len().saturating_sub(READ);
    let from = tail.max(whole_from);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = vec![];
    file.take(READ).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    // Reading from the middle, the first line may be a piece of one.
    let whole = match from == whole_from {
        true => &text[..],
        false => text.split_once('\n').map_or("", |(_, rest)| rest),
    };
    let (mut out, mut size) = (vec![], 0);
    for line in whole.split_terminator('\n').rev().take(LINES) {
        let line = uncolored(line);
        size += line.len() + 1;
        if size > BYTES {
            break;
        }
        out.push(line);
    }
    out.reverse();
    Ok(out)
}

/// `line` without its color codes, and without the ESC of any other sequence. Taking those out
/// whole, as the terminal display does, could take the first character of a secret printed after
/// a stray ESC, and GitHub would no longer know the rest for a secret.
fn uncolored(line: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(line.len()), line);
    while let Some((before, after)) = rest.split_once('\x1b') {
        out += before;
        rest = after
            .strip_prefix('[')
            .map(|s| s.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';'))
            .and_then(|s| s.strip_prefix('m'))
            .unwrap_or(after);
    }
    out + rest
}

/// The longest run of backticks in `s`.
fn backticks(s: &str) -> usize {
    s.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// `id` as code in a table's cell.
fn span(id: &str) -> String {
    let ticks = "`".repeat(backticks(id) + 1);
    let pad = match id.starts_with('`') || id.ends_with('`') {
        true => " ",
        false => "",
    };
    format!("{ticks}{pad}{}{pad}{ticks}", id.replace('|', "\\|"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::Recap;

    /// A run of `rows`, each an ID, its outcome, its seconds and its detail, that took 41.2 s.
    fn summary(rows: &[(&str, Outcome, f64, &str)]) -> Summary {
        let recap = |&(id, outcome, seconds, detail): &(&str, Outcome, f64, &str)| Recap {
            id: id.into(),
            end: Finish {
                outcome,
                seconds,
                detail: detail.into(),
            },
            log: String::new(),
            incomplete: false,
        };
        Summary {
            tasks: rows.iter().map(recap).collect(),
            seconds: 41.2,
            report: String::new(),
        }
    }

    #[test]
    fn junit_has_a_case_per_task_and_no_log() {
        let s = summary(&[
            ("lint", Outcome::Passed, 2.1, ""),
            ("test[python=3.12]", Outcome::Failed, 31.0, "exit 1"),
            (
                "docs",
                Outcome::Blocked,
                0.0,
                "blocked by test[python=3.12]",
            ),
            ("slow", Outcome::Cancelled, 5.0, "cancelled"),
        ]);
        assert_eq!(
            junit(&s),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites time="41.200">
  <testsuite name="zox" tests="4" failures="1" errors="0" skipped="2" time="41.200">
    <testcase classname="zox" name="lint" time="2.100"/>
    <testcase classname="zox" name="test[python=3.12]" time="31.000">
      <failure message="failed (exit 1)">failed (exit 1); see test[python=3.12] in the job's log</failure>
    </testcase>
    <testcase classname="zox" name="docs" time="0.000">
      <skipped message="blocked by test[python=3.12]">blocked by test[python=3.12]</skipped>
    </testcase>
    <testcase classname="zox" name="slow" time="5.000">
      <skipped message="cancelled">cancelled</skipped>
    </testcase>
  </testsuite>
</testsuites>
"#
        );
    }

    #[test]
    fn junit_escapes_what_xml_cannot_hold() {
        let s = summary(&[("a&b<c>|d", Outcome::Failed, 0.0, "say \"no\"\u{1}\u{ffff}")]);
        let xml = junit(&s);
        assert!(xml.contains(r#"name="a&amp;b&lt;c&gt;|d""#), "{xml}");
        assert!(xml.contains("say &quot;no&quot;\u{fffd}\u{fffd}"), "{xml}");
    }

    /// `summary(rows)` and its report, stopped by `stop`; a failed task's log holds what `logs`
    /// gives for its ID, and is missing if it gives none.
    fn run(
        rows: &[(&str, Outcome, f64, &str)],
        logs: &[(&str, &str)],
        stop: Option<RunStop>,
    ) -> (Summary, Report, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().unwrap();
        let s = summary(rows);
        let tasks = s.tasks.iter().enumerate().map(|(i, t)| {
            let log = dir.path().join(format!("{i}.log"));
            if let Some((_, text)) = logs.iter().find(|(id, _)| *id == t.id) {
                std::fs::write(&log, text).unwrap();
            }
            crate::exec::TaskReport {
                id: t.id.clone(),
                runtime: crate::ir::Runtime::Host,
                outcome: t.end.outcome,
                seconds: t.end.seconds,
                exit_code: None,
                env_id: None,
                provision_seconds: None,
                command_seconds: vec![],
                log,
                blocked_by: None,
                log_error: None,
                whole_from: 0,
            }
        });
        let r = Report {
            version: crate::exec::REPORT_VERSION,
            run_id: "1-1".into(),
            seconds: s.seconds,
            stop,
            tasks: tasks.collect(),
            signal: None,
        };
        (s, r, dir)
    }

    /// The table of a run of one task `t`, which failed with this log.
    fn failed(log: &str) -> String {
        let (s, r, _dir) = run(
            &[("t", Outcome::Failed, 1.0, "exit 1")],
            &[("t", log)],
            None,
        );
        table(&s, &r)
    }

    #[test]
    fn the_table_shows_every_outcome() {
        let (s, r, _dir) = run(
            &[
                ("lint", Outcome::Passed, 2.1, ""),
                ("test[python=3.12]", Outcome::Failed, 31.0, "exit 1"),
                (
                    "docs",
                    Outcome::Blocked,
                    0.0,
                    "blocked by test[python=3.12]",
                ),
                ("slow", Outcome::Cancelled, 5.0, "cancelled"),
                ("never", Outcome::Cancelled, 0.0, "cancelled"),
            ],
            &[(
                "test[python=3.12]",
                "$ pytest\n\x1b[31mE   assert 0\x1b[0m\n",
            )],
            Some(RunStop::FailFast {
                task: "test[python=3.12]".into(),
            }),
        );
        assert_eq!(
            table(&s, &r),
            "### ✗ zox: 1 failed, 1 blocked, 2 cancelled, 1 passed (0:41)

Stopped after `test[python=3.12]` failed (`--fail-fast`).

| Task | Result | Time |
| --- | --- | --- |
| `lint` | ✓ passed | 0:02 |
| `test[python=3.12]` | ✗ failed (exit 1) | 0:31 |
| `docs` | ⊘ blocked by `test[python=3.12]` |  |
| `slow` | – cancelled | 0:05 |
| `never` | – cancelled |  |

<details><summary>test[python=3.12]: the end of its log</summary>

```text
$ pytest
E   assert 0
```

</details>
"
        );
    }

    #[test]
    fn a_pass_and_an_empty_run_are_marked_passed() {
        let (s, r, _dir) = run(&[("lint", Outcome::Passed, 2.0, "")], &[], None);
        let md = table(&s, &r);
        assert!(md.starts_with("### ✓ zox: 1 passed (0:41)\n\n|"), "{md}");
        let (s, r, _dir) = run(&[], &[], None);
        assert_eq!(table(&s, &r), "### ✓ zox: nothing to run (0:41)\n");
    }

    #[test]
    fn a_signal_is_named() {
        let stop = RunStop::Signal {
            signal: StopCause::Terminate,
        };
        let (s, r, _dir) = run(&[("a", Outcome::Cancelled, 1.0, "")], &[], Some(stop));
        let md = table(&s, &r);
        assert!(md.contains("\n\nStopped by SIGTERM.\n\n|"), "{md}");
    }

    #[test]
    fn ids_cannot_break_the_table() {
        let (s, r, _dir) = run(
            &[
                ("a|b", Outcome::Passed, 1.0, ""),
                ("a`b", Outcome::Passed, 1.0, ""),
                ("`c", Outcome::Passed, 1.0, ""),
                ("<b>&", Outcome::Failed, 1.0, "exit 1"),
            ],
            &[("<b>&", "x\n")],
            None,
        );
        let md = table(&s, &r);
        assert!(md.contains("| `a\\|b` | ✓"), "{md}");
        assert!(md.contains("| ``a`b`` | ✓"), "{md}");
        assert!(md.contains("| `` `c `` | ✓"), "{md}");
        assert!(md.contains("| `<b>&` | ✗"), "{md}");
        assert!(md.contains("<summary>&lt;b&gt;&amp;: the end"), "{md}");
    }

    #[test]
    fn the_fence_is_longer_than_the_logs_backticks() {
        let md = failed("````\n</details>\n");
        assert!(
            md.contains("\n`````text\n````\n</details>\n`````\n"),
            "{md}"
        );
    }

    #[test]
    fn a_log_keeps_its_last_whole_lines() {
        let numbered: String = (1..=60).map(|n| format!("line {n}\n")).collect();
        let md = failed(&numbered);
        assert!(md.contains("```text\nline 11\n"), "{md}");
        assert!(md.contains("\nline 60\n```"), "{md}");
        let long = "x".repeat(20 * 1024);
        let md = failed(&format!("first\n{long}\nnext\nlast\n"));
        assert!(md.contains("```text\nnext\nlast\n```"), "{md}");
        for log in [format!("first\n{long}\n"), String::new()] {
            let md = failed(&log);
            let none = "\n\n`t`: its log has no lines short enough to show here.\n";
            assert!(md.ends_with(none), "{md}");
        }
        // Only the last 1 MiB is read, and the line that cuts through is left out.
        let md = failed(&format!("{}\nlast\n", "x".repeat(2 << 20)));
        assert!(md.contains("```text\nlast\n```"), "{md}");
    }

    #[test]
    fn a_line_cut_by_the_read_is_never_shown() {
        // Without its colors all of this fits, so only the read's own cut can lose anything: it
        // starts 1 MiB from the end, between `hunter2` and `secret`.
        let colors = "\x1b[0m".repeat((READ as usize - "secret\n".len() - "last\n".len()) / 4);
        let log = format!("hunter2secret\n{colors}last\n");
        assert_eq!(log.len() - "hunter2".len(), READ as usize);
        let md = failed(&log);
        assert!(md.contains("```text\nlast\n```"), "{md}");
        assert!(!md.contains("secret"), "{md}");
    }

    #[test]
    fn only_colors_and_the_escape_itself_are_removed() {
        for (line, want) in [
            ("\x1b[1;31mred\x1b[0m!", "red!"),
            ("\x1b[mplain", "plain"),
            // Whole, a secret after a stray escape still matches GitHub's mask.
            ("\x1bhunter2", "hunter2"),
            ("\x1b[2Khunter2", "[2Khunter2"),
            ("\x1b]0;t\x07x", "]0;t\x07x"),
            ("end\x1b", "end"),
            ("end\x1b[31", "end[31"),
        ] {
            assert_eq!(uncolored(line), want, "{line:?}");
        }
    }

    #[test]
    fn twenty_failures_show_their_logs() {
        for (n, more) in [
            (20, ""),
            (21, "\n1 more task failed; the job's log has its output.\n"),
            (
                23,
                "\n3 more tasks failed; the job's log has their output.\n",
            ),
        ] {
            let ids: Vec<String> = (0..n).map(|i| format!("t{i}")).collect();
            let rows: Vec<_> = ids
                .iter()
                .map(|id| (id.as_str(), Outcome::Failed, 1.0, "exit 1"))
                .collect();
            let logs: Vec<_> = ids.iter().map(|id| (id.as_str(), "x\n")).collect();
            let (s, r, _dir) = run(&rows, &logs, None);
            let md = table(&s, &r);
            assert_eq!(md.matches("<details>").count(), 20);
            assert!(md.ends_with(&format!("</details>\n{more}")), "{md}");
        }
    }

    #[test]
    fn a_missing_log_leaves_a_sentence() {
        let (s, r, _dir) = run(&[("t", Outcome::Failed, 1.0, "exit 1")], &[], None);
        let md = table(&s, &r);
        assert!(md.contains("| `t` | ✗ failed (exit 1) | 0:01 |"), "{md}");
        assert!(md.ends_with("\n\n`t`: its log can't be read.\n"), "{md}");
    }

    #[test]
    fn append_keeps_what_is_there() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("summary.md");
        append(&file, "### one\n").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "### one\n");
        std::fs::write(&file, "# mine").unwrap();
        append(&file, "### two\n").unwrap();
        let want = "# mine\n\n### two\n";
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        // GitHub rejects the whole file above 1 MiB, the other program's part included.
        let full = "x".repeat((1 << 20) - 5);
        std::fs::write(&file, &full).unwrap();
        let e = append(&file, "four").unwrap_err();
        assert!(e.to_string().contains("1 MiB"), "{e}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), full);
        append(&file, "3is").unwrap();
    }
}
