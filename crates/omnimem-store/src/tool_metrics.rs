//! Where the per-tool counters live in kv: one hash a tool, at
//! `meta:tool_metrics:{tool}`, as 6.x's telemetry middleware kept them.
//!
//! The MCP server writes them and the settings panel's telemetry page reads
//! them, in different crates, so the layout is named here once. The names
//! come from 6.x and are in backups: never change one.

/// The prefix of every tool's counters, followed by the tool's name.
pub const PREFIX: &str = "meta:tool_metrics:";
/// When the counters were last reset. No trailing colon, so a scan of
/// [`PREFIX`] never includes it.
pub const RESET_KEY: &str = "meta:tool_metrics_reset";

/// Calls, failed or not.
pub const CALL_COUNT: &str = "call_count";
/// Calls that failed.
pub const ERROR_COUNT: &str = "error_count";
/// Milliseconds spent in calls that succeeded.
pub const TOTAL_DURATION_MS: &str = "total_duration_ms";
/// Characters returned by calls that succeeded.
pub const TOTAL_RESPONSE_CHARS: &str = "total_response_chars";
/// When the tool was last called, as a 6.x timestamp string.
pub const LAST_CALLED_AT: &str = "last_called_at";

/// The key of one tool's counters.
pub fn key(tool: &str) -> String {
    format!("{PREFIX}{tool}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_layout_is_6x_s() {
        assert_eq!(super::key("recall"), "meta:tool_metrics:recall");
        assert!(!super::RESET_KEY.starts_with(super::PREFIX));
    }
}
