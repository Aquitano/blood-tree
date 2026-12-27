//! Everything blood-tree knows about a disk, without any user interface.

pub mod actions;
#[cfg(windows)]
pub mod autostart;
mod builder;
pub mod cleanup;
pub mod duplicates;
pub mod elevation;
pub mod export;
pub mod import;
pub mod index;
pub mod kind;
mod names;
pub mod query;
pub mod report;
pub mod saved;
pub mod scan;
#[cfg(windows)]
pub mod shell_menu;
pub mod snapshot;
pub mod volumes;
