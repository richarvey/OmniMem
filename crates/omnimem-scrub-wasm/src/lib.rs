//! The scrub gate for the browser.
//!
//! The settings panel's Logs page scans a file with this before it uploads
//! it, so a person sees what the gate finds while the file is still on their
//! machine. The server scans again on arrival: this is a courtesy, never the
//! thing the store relies on.
//!
//! No wasm-bindgen, so the build needs nothing but the
//! `wasm32-unknown-unknown` target: the page calls five plain exports and
//! passes UTF-8 in the module's memory.
//!
//! - `omm_alloc(len) -> ptr` and `omm_free(ptr, len)`: memory for an argument
//!   or a result.
//! - `omm_configure(ptr, len) -> packed`: build the gate from a JSON
//!   [`Config`]. Answers `{"ok":true,"rules":N}` or `{"error":"..."}`.
//! - `omm_scan(ptr, len) -> packed`: scan one segment, answering its clean
//!   text. Segments share a report until `omm_finish`.
//! - `omm_finish() -> packed`: the session's findings report as JSON, and
//!   start a new session.
//!
//! `packed` is `(ptr << 32) | len` of a UTF-8 result the caller frees with
//! `omm_free`. Input that isn't UTF-8 is read lossily, as the server reads it.

#![deny(clippy::disallowed_macros)]

use std::sync::Mutex;

use omnimem_scrub::{PiiClass, RawText, Report, Scrubber};
use serde::Deserialize;

/// What `omm_configure` takes.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 64 hex characters: the key placeholders are hashed with. The page
    /// draws it from `crypto.getRandomValues`.
    pub key: String,
    /// A gitleaks-format rule file to merge with the built-in rules.
    pub rules: Option<String>,
    /// `SCRUB_PII`'s value: `off`, or a comma list of classes.
    pub pii: Option<String>,
    pub quarantine_blocks: Option<u32>,
}

struct State {
    gate: Scrubber,
    report: Report,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn parse_key(hex: &str) -> Result<[u8; 32], String> {
    let hex = hex.trim();
    if hex.len() != 64 || !hex.is_ascii() {
        return Err("key must be 64 hex characters".to_owned());
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|_| "key must be 64 hex characters".to_owned())?;
    }
    Ok(key)
}

/// Build the gate. The number of rules in force, or why it couldn't be built.
pub fn configure(json: &str) -> Result<usize, String> {
    let config: Config =
        serde_json::from_str(json).map_err(|e| format!("not a valid configuration: {e}"))?;
    let mut builder = Scrubber::builder().placeholder_key(parse_key(&config.key)?);
    if let Some(rules) = config.rules.filter(|r| !r.trim().is_empty()) {
        builder = builder.rules_toml("custom rules", rules);
    }
    if let Some(pii) = config.pii {
        builder = builder.pii_classes(PiiClass::parse_list(&pii).map_err(|e| e.to_string())?);
    }
    if let Some(blocks) = config.quarantine_blocks {
        builder = builder.quarantine_blocks(blocks);
    }
    let gate = builder.build().map_err(|e| e.to_string())?;
    let rules = gate.rules().len();
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State {
        gate,
        report: Report::default(),
    });
    Ok(rules)
}

/// Scan one segment of the current session. `None` before `configure`.
pub fn scan(segment: &[u8]) -> Option<String> {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = state.as_mut()?;
    let raw = RawText::new(String::from_utf8_lossy(segment).into_owned());
    let mut session = state.gate.resume(std::mem::take(&mut state.report));
    let clean = session.scan(&raw);
    state.report = session.finish();
    Some(clean.into_string())
}

/// The current session's report as JSON, and start a new session.
pub fn finish() -> String {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let report = state
        .as_mut()
        .map(|s| std::mem::take(&mut s.report))
        .unwrap_or_default();
    serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_owned())
}

fn pack(text: String) -> u64 {
    let bytes = text.into_bytes().into_boxed_slice();
    let len = bytes.len() as u64;
    let ptr = Box::into_raw(bytes) as *mut u8 as usize as u64;
    (ptr << 32) | len
}

/// # Safety
/// `ptr` and `len` must describe memory from `omm_alloc`, or be zero.
unsafe fn input<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: the caller's contract.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn omm_alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()) as *mut u8
}

/// # Safety
/// `ptr` and `len` must be exactly what `omm_alloc` or a packed result gave.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn omm_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        // SAFETY: the caller's contract; this is the box `omm_alloc` leaked.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
    }
}

/// # Safety
/// `ptr` and `len` must describe memory from `omm_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn omm_configure(ptr: *const u8, len: usize) -> u64 {
    // SAFETY: the caller's contract.
    let json = String::from_utf8_lossy(unsafe { input(ptr, len) }).into_owned();
    pack(match configure(&json) {
        Ok(rules) => serde_json::json!({ "ok": true, "rules": rules }).to_string(),
        Err(error) => serde_json::json!({ "error": error }).to_string(),
    })
}

/// # Safety
/// `ptr` and `len` must describe memory from `omm_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn omm_scan(ptr: *const u8, len: usize) -> u64 {
    // SAFETY: the caller's contract.
    pack(scan(unsafe { input(ptr, len) }).unwrap_or_default())
}

#[unsafe(no_mangle)]
pub extern "C" fn omm_finish() -> u64 {
    pack(finish())
}
