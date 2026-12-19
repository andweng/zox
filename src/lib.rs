//! zox: a uv-native Python task runner that resolves its plan before running anything.

pub mod cache;
pub mod cli;
pub mod cond;
pub mod config;
pub mod dev;
pub mod exec;
pub mod ir;
pub mod options;
pub mod output;
pub mod pnpm;
pub mod proc;
pub mod sched;
pub mod select;
pub mod sys;
pub mod template;
pub mod term;
pub mod tui;
pub mod uv;
