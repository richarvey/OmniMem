//! The panel's refusals and edge cases through `Panel::handle`: what each
//! page answers before the engine is there, for a bad name or a torn upload,
//! and when a file it needs can't be read. One file a page, as the tests of
//! the ordinary paths are.

mod backups;
mod cloud_backups;
mod configuration;
mod dashboard;
mod feeds;
mod logs;
mod management;
mod preview;
mod skills;
mod support;
mod telepathy;
mod tunnel;
