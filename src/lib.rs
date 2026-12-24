//! zox: a uv-native Python task runner that resolves its plan before running anything.

pub mod cache;
pub mod ci;
pub mod cli;
pub mod cond;
pub mod config;
pub mod dev;
pub mod edit;
pub mod exec;
pub mod ir;
pub mod options;
pub mod output;
pub mod proc;
pub mod report;
pub mod scaffold;
pub mod sched;
pub mod select;
pub mod sys;
pub mod template;
pub mod term;
pub mod tui;
pub mod uv;

/// Writes `text` to stdout. A reader that has gone away (`zox list | head -1`) is not an error.
pub fn emit(text: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}
