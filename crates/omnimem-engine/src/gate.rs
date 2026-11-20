//! The scrub gate as this store and these settings configure it.

use omnimem_scrub::Scrubber;
use omnimem_store::Store;

use crate::error::invalid;
use crate::{Engine, Result};

/// Build the gate: the store's placeholder key, registered secrets, rule
/// files and allowlist, then what the settings add (`SCRUB_RULES_FILE`,
/// `SCRUB_PII`, `SCRUB_QUARANTINE_BLOCKS`, and OmniMem's own secrets).
///
/// It fails closed. A rule file that can't be read or a rule that doesn't
/// compile is an error for whatever wanted the gate, never a gate with fewer
/// rules. The message names the file and the rule, which are a person's own
/// configuration and safe to show.
pub fn scrub_gate(store: &Store) -> Result<Scrubber> {
    store
        .gate_builder()?
        .with_settings(&|name| omnimem_core::env::var(name))
        .and_then(omnimem_scrub::ScrubberBuilder::build)
        .map_err(|e| {
            invalid(format!(
                "the scrub gate couldn't be built, so nothing was read: {e}"
            ))
        })
}

impl Engine {
    /// [`scrub_gate`] for this engine's store.
    pub fn scrub_gate(&self) -> Result<Scrubber> {
        scrub_gate(&self.store)
    }
}
