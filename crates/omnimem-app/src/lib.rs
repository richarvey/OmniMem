//! What the headless server and the desktop app share.
//!
//! Both run the same services (the engine, the enrichment worker, the RSS
//! scheduler and the MCP server) from [`run_services`]. The server runs it on
//! the main thread and stops on a signal; the desktop app runs it on a
//! background thread, because the platform event loop must own the main
//! thread, and stops it from the tray's Quit. This crate has no GUI
//! dependencies, so it builds and tests everywhere.

pub mod client_files;
pub mod cloud;
pub mod cloud_backup;
pub mod cloud_telepathy;
pub mod cloud_tunnel;
pub mod cloudflared;
pub mod codex;
pub mod cursor;
pub mod daydream;
pub mod hermes;
mod instance;
pub mod kiro;
pub mod opencode;
mod services;
pub mod shell;
mod update;
pub mod vibe;

pub use instance::{Instance, InstanceLock, acquire, request_show, take_show_request};
pub use omnimem_mcp::{ContextOverhead, context_overhead};
pub use services::{
    ServiceState, data_dir, default_data_dir, feeds_path, load_embedder, local_mcp_url,
    open_engine, run_services, run_stdio,
};
pub use update::{check_once, run_update_checks};

/// The lock every test in this crate holds while it sets a variable in the
/// process environment, or runs something that reads its settings from it.
/// Tests run in parallel threads of one process, so without it one test's
/// `MCP_HOST` or `UPDATE_CHECK` is another's.
#[cfg(test)]
pub(crate) fn test_env_lock() -> std::sync::MutexGuard<'static, ()> {
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ENV.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Environment variables set for one test, under [`test_env_lock`], and put
/// back as they were when this is dropped.
#[cfg(test)]
pub(crate) struct TestEnv {
    before: Vec<(String, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestEnv {
    /// Set each variable to its value, or unset it for `None`.
    pub(crate) fn set(values: &[(&str, Option<&std::ffi::OsStr>)]) -> Self {
        let lock = test_env_lock();
        let before = values
            .iter()
            .map(|(name, _)| ((*name).to_owned(), std::env::var_os(name)))
            .collect();
        for (name, value) in values {
            // SAFETY: every test that sets a variable, or reads one of
            // these, holds the lock.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        Self {
            before,
            _lock: lock,
        }
    }
}

#[cfg(test)]
impl Drop for TestEnv {
    fn drop(&mut self) {
        for (name, value) in &self.before {
            // SAFETY: the lock is held until after this.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}
