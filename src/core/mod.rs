//! Core domain modules for `BaRenamer`.

pub mod cli;
pub mod collision;
pub mod config;
pub mod csv_io;
pub mod diff;
pub mod error;
pub mod executor;
pub mod list_ops;
pub mod metadata;
pub mod model;
pub mod pipeline;
pub mod preset;
pub mod regex_tools;
pub mod scanner;
pub mod shell_ext;
pub mod tags;
pub mod undo;
pub mod updater;
pub(crate) mod util;
