//! The settings this crate reads, set for one test at a time.
//!
//! Tests run in parallel threads of one process and the environment is the
//! process's, so a test that needs a setting holds [`Settings`] for as long
//! as anything it calls might read one. Every setting the crate reads is
//! unset first, so what the machine running the tests has set doesn't leak
//! in, and put back as it was afterwards.

use std::ffi::OsString;
use std::sync::{Mutex, MutexGuard};

static ENV: Mutex<()> = Mutex::new(());

/// Everything read through `omnimem_core::env` in this crate.
const NAMES: [&str; 12] = [
    "EMBEDDING_MODEL",
    "EMBEDDING_ONNX_FILE",
    "EMBEDDING_MODEL_REVISION",
    "EMBEDDING_MAX_SEQ_LENGTH",
    "EMBEDDING_THREADS",
    "EMBEDDING_QUERY_PREFIX",
    "EMBEDDING_PASSAGE_PREFIX",
    "HF_HUB_CACHE",
    "HF_HOME",
    "HF_HUB_OFFLINE",
    "HF_ENDPOINT",
    "HF_TOKEN",
];

pub(crate) struct Settings {
    before: Vec<(&'static str, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl Settings {
    /// Only these settings, until the value is dropped.
    pub(crate) fn only(values: &[(&str, &str)]) -> Self {
        let lock = ENV
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = NAMES
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        for name in NAMES {
            // SAFETY: every test that reads or sets these holds `ENV`.
            unsafe { std::env::remove_var(name) };
        }
        for (name, value) in values {
            assert!(NAMES.contains(name), "{name} is not one of the settings");
            // SAFETY: as above.
            unsafe { std::env::set_var(name, value) };
        }
        Self {
            before,
            _lock: lock,
        }
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        for (name, value) in &self.before {
            // SAFETY: the lock is still held; it is released after this.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}
