//! Launch: build the JVM command line and supervise the game process.
//!
//! # Why process supervision matters
//!
//! A launcher that returns as soon as `spawn()` succeeds loses the exit code, the
//! crash report path and the game log. MCL spawns the JVM with piped stdio, pumps
//! both streams through a bounded channel (so a chatty Forge log cannot stall the
//! game and a slow UI cannot grow memory without bound), and reports the exit
//! status. Log lines are also scanned for the well-known crash markers so the
//! front-end can surface a useful error instead of "exit code 1".

pub mod command;
pub mod process;

pub use command::{CommandSpec, JavaOptions, build_plan};
pub use process::{ChildHandle, ExitStatus, LogLine, LogStream, spawn};
