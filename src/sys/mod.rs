//! What differs between Unix and Windows: starting and stopping commands, the signals that stop
//! a run, the terminal, program lookup, and file identity. Each platform's module has the same
//! items; the rest of zox calls them without `cfg`.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// What stopped a run from outside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopCause {
    /// Ctrl+C: SIGINT on Unix, the console's Ctrl+C on Windows.
    Interrupt,
    /// The Windows console's Ctrl+Break.
    Break,
    /// SIGTERM.
    Terminate,
    /// SIGHUP.
    Hangup,
}

impl StopCause {
    /// Its number in `report.json`: the C runtime's signal number, SIGBREAK's for Ctrl+Break.
    pub fn number(self) -> i32 {
        match self {
            StopCause::Interrupt => 2,
            StopCause::Break => 21,
            StopCause::Terminate => 15,
            StopCause::Hangup => 1,
        }
    }

    /// How the display names it.
    pub fn label(self) -> &'static str {
        match self {
            StopCause::Interrupt => "Ctrl+C",
            StopCause::Break => "Ctrl+Break",
            StopCause::Terminate => "SIGTERM",
            StopCause::Hangup => "SIGHUP",
        }
    }
}

impl serde::Serialize for StopCause {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i32(self.number())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_causes_keep_their_numbers_and_names() {
        use StopCause::*;
        assert_eq!(
            [Interrupt, Break, Terminate, Hangup].map(StopCause::number),
            [2, 21, 15, 1]
        );
        assert_eq!(
            [Interrupt, Break, Terminate, Hangup].map(StopCause::label),
            ["Ctrl+C", "Ctrl+Break", "SIGTERM", "SIGHUP"]
        );
        let stop = crate::sched::RunStop::Signal { signal: Interrupt };
        assert_eq!(
            serde_json::to_string(&stop).unwrap(),
            r#"{"reason":"signal","signal":2}"#
        );
    }
}
