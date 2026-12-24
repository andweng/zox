//! What a finished run leaves for CI hosts, beside `report.json`: a JUnit file.

use crate::sched::Outcome;
use crate::tui::{Finish, Summary};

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
}
