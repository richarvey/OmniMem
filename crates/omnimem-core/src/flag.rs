//! Every yes-or-no setting, declared once: its name, what it is when it is
//! unset, and which words switch it.
//!
//! Each reader asks its [`Flag`] rather than matching words itself, so a
//! setting reads the same in every crate that reads it. The word lists are
//! not all alike: each is the one its setting has always taken, kept so that
//! no value changes meaning. `UPDATE_CHECK=off`, for one, leaves the check on,
//! because `off` was never one of its words.

use crate::env;

/// Which values switch a flag, compared without case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Words {
    /// On for `true`, `1` or `yes`; off for anything else.
    OnForTrueOneYes,
    /// On for `true`, `1`, `yes` or `on`; off for anything else.
    OnForTrueOneYesOn,
    /// Off for `false`, `0` or `no`; on for anything else.
    OffForFalseZeroNo,
    /// Off for `false`, `0`, `no` or `off`; on for anything else.
    OffForFalseZeroNoOff,
}

impl Words {
    /// What `value` says, taken exactly as given apart from case. A blank
    /// value is a value here; [`Flag::parse`] is what treats it as unset.
    pub fn reads_on(self, value: &str) -> bool {
        let value = value.to_ascii_lowercase();
        let value = value.as_str();
        match self {
            Self::OnForTrueOneYes => matches!(value, "true" | "1" | "yes"),
            Self::OnForTrueOneYesOn => matches!(value, "true" | "1" | "yes" | "on"),
            Self::OffForFalseZeroNo => !matches!(value, "false" | "0" | "no"),
            Self::OffForFalseZeroNoOff => !matches!(value, "false" | "0" | "no" | "off"),
        }
    }
}

/// A yes-or-no setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flag {
    pub name: &'static str,
    /// What it is when unset or blank.
    pub default: bool,
    pub words: Words,
}

impl Flag {
    const fn new(name: &'static str, default: bool, words: Words) -> Self {
        Self {
            name,
            default,
            words,
        }
    }

    /// The setting as OmniMem sees it now (see [`env::var`]).
    pub fn get(self) -> bool {
        self.parse(env::var(self.name).as_deref())
    }

    /// A value read some other way: unset, empty or only space is the
    /// default, and anything else is trimmed and read by [`Words`].
    pub fn parse(self, raw: Option<&str>) -> bool {
        match raw.map(str::trim).filter(|v| !v.is_empty()) {
            None => self.default,
            Some(value) => self.words.reads_on(value),
        }
    }
}

use Words::{OffForFalseZeroNo, OffForFalseZeroNoOff, OnForTrueOneYes, OnForTrueOneYesOn};

/// Sign in with OAuth.
pub const OAUTH_ENABLED: Flag = Flag::new("OAUTH_ENABLED", false, OnForTrueOneYes);
/// Serve the settings panel at `/admin`.
pub const ADMIN_PANEL: Flag = Flag::new("ADMIN_PANEL", true, OnForTrueOneYes);
/// Let the panel sign in over plain HTTP from another machine.
pub const ADMIN_ALLOW_HTTP: Flag = Flag::new("ADMIN_ALLOW_HTTP", false, OnForTrueOneYes);
pub const ENRICHMENT_BATCH_MODE: Flag = Flag::new("ENRICHMENT_BATCH_MODE", false, OnForTrueOneYes);
pub const RECALL_EXPAND_QUERIES: Flag = Flag::new("RECALL_EXPAND_QUERIES", false, OnForTrueOneYes);
pub const RSS_REQUIRE_LICENCE: Flag = Flag::new("RSS_REQUIRE_LICENCE", false, OnForTrueOneYes);
pub const RSS_ALLOW_PRIVATE_HOSTS: Flag =
    Flag::new("RSS_ALLOW_PRIVATE_HOSTS", false, OnForTrueOneYes);
pub const HF_HUB_OFFLINE: Flag = Flag::new("HF_HUB_OFFLINE", false, OnForTrueOneYesOn);
pub const DAYDREAM_LLM: Flag = Flag::new("DAYDREAM_LLM", false, OnForTrueOneYesOn);
/// Read Cursor's own chat store. The transcripts crate gets its value
/// through the adapter's `Env`, and reads it with [`Flag::parse`].
pub const DAYDREAM_CURSOR_STORE: Flag =
    Flag::new("DAYDREAM_CURSOR_STORE", false, OnForTrueOneYesOn);
pub const UPDATE_CHECK: Flag = Flag::new("UPDATE_CHECK", true, OffForFalseZeroNo);
pub const SKILL_SCAN_CROSS_PROJECT: Flag =
    Flag::new("SKILL_SCAN_CROSS_PROJECT", true, OffForFalseZeroNo);
pub const CLOUD_TUNNEL: Flag = Flag::new("CLOUD_TUNNEL", true, OffForFalseZeroNoOff);
pub const CLOUD_BACKUP: Flag = Flag::new("CLOUD_BACKUP", true, OffForFalseZeroNoOff);
pub const CLOUD_RESTORE: Flag = Flag::new("CLOUD_RESTORE", true, OffForFalseZeroNoOff);
/// This machine fetches the reading list for its telepathy group. Only read
/// while the machine has joined a group with telepathy on.
pub const TELEPATHY_FEEDS: Flag = Flag::new("TELEPATHY_FEEDS", false, OnForTrueOneYesOn);

/// Every flag above.
pub const ALL: [Flag; 16] = [
    OAUTH_ENABLED,
    ADMIN_PANEL,
    ADMIN_ALLOW_HTTP,
    ENRICHMENT_BATCH_MODE,
    RECALL_EXPAND_QUERIES,
    RSS_REQUIRE_LICENCE,
    RSS_ALLOW_PRIVATE_HOSTS,
    HF_HUB_OFFLINE,
    DAYDREAM_LLM,
    DAYDREAM_CURSOR_STORE,
    UPDATE_CHECK,
    SKILL_SCAN_CROSS_PROJECT,
    CLOUD_TUNNEL,
    CLOUD_BACKUP,
    CLOUD_RESTORE,
    TELEPATHY_FEEDS,
];

/// The flag called `name`, if it is one.
pub fn named(name: &str) -> Option<Flag> {
    ALL.into_iter().find(|flag| flag.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUTS: [Option<&str>; 16] = [
        None,
        Some(""),
        Some("   "),
        Some("true"),
        Some("TRUE"),
        Some(" yes "),
        Some("1"),
        Some("on"),
        Some("On"),
        Some("false"),
        Some("0"),
        Some("no"),
        Some("off"),
        Some("OFF"),
        Some("2"),
        Some("enabled"),
    ];

    /// What each setting read before the registry, one column per input
    /// above (`T` is on). The rows were generated from each reader as it
    /// stood, not from this module, so they pin the old behaviour.
    #[test]
    fn every_flag_reads_every_value_as_it_did_before() {
        let table: [(Flag, &str); 16] = [
            (OAUTH_ENABLED, "...TTTT........."),
            (ADMIN_PANEL, "TTTTTTT........."),
            (ADMIN_ALLOW_HTTP, "...TTTT........."),
            (ENRICHMENT_BATCH_MODE, "...TTTT........."),
            (RECALL_EXPAND_QUERIES, "...TTTT........."),
            (RSS_REQUIRE_LICENCE, "...TTTT........."),
            (RSS_ALLOW_PRIVATE_HOSTS, "...TTTT........."),
            (HF_HUB_OFFLINE, "...TTTTTT......."),
            (DAYDREAM_LLM, "...TTTTTT......."),
            (DAYDREAM_CURSOR_STORE, "...TTTTTT......."),
            (UPDATE_CHECK, "TTTTTTTTT...TTTT"),
            (SKILL_SCAN_CROSS_PROJECT, "TTTTTTTTT...TTTT"),
            (CLOUD_TUNNEL, "TTTTTTTTT.....TT"),
            (CLOUD_BACKUP, "TTTTTTTTT.....TT"),
            (CLOUD_RESTORE, "TTTTTTTTT.....TT"),
            (TELEPATHY_FEEDS, "...TTTTTT......."),
        ];
        for (flag, row) in table {
            let row: Vec<bool> = row.chars().map(|c| c == 'T').collect();
            assert_eq!(row.len(), INPUTS.len(), "{}", flag.name);
            for (input, expected) in INPUTS.iter().zip(&row) {
                assert_eq!(flag.parse(*input), *expected, "{} = {input:?}", flag.name);
            }
        }
    }

    #[test]
    fn every_flag_is_listed_once() {
        for flag in ALL {
            assert_eq!(named(flag.name), Some(flag));
            assert_eq!(ALL.iter().filter(|f| f.name == flag.name).count(), 1);
        }
    }

    #[test]
    fn words_read_a_value_as_given_apart_from_case() {
        // The panel's Tunnel page reads OAUTH_ENABLED from the environment
        // untrimmed, as it always has.
        assert!(Words::OnForTrueOneYes.reads_on("TRUE"));
        assert!(!Words::OnForTrueOneYes.reads_on(" true"));
        assert!(Words::OffForFalseZeroNo.reads_on(""));
    }
}
