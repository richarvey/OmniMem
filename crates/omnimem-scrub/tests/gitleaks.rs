//! gitleaks compatibility: its own rule file loads, and its own test cases
//! come out as gitleaks says they should.
//!
//! `fixtures/gitleaks.toml` is gitleaks' default configuration at the commit
//! named in `fixtures/README.md` (MIT, `fixtures/gitleaks-LICENSE`), and
//! `fixtures/gitleaks-cases.tsv` is every true and false positive its rule
//! generators spell out as a literal (`fixtures/extract_gitleaks_cases.py`).

use std::collections::BTreeMap;

use omnimem_scrub::{RawText, Scrubber};

const UPSTREAM: &str = include_str!("fixtures/gitleaks.toml");
const CASES: &str = include_str!("fixtures/gitleaks-cases.tsv");

/// The file holds gitleaks' sample 1Password and OpenAI tokens broken by this
/// marker, which is taken out here. Whole, GitHub's push protection reads
/// them as live credentials and refuses any push that carries the file.
const SPLIT: &str = "<:cut:>";

/// Cases OmniMem deliberately answers differently, with the reason.
const DIFFERENT: &[(&str, &str, &str)] = &[];

fn upstream() -> Scrubber {
    Scrubber::builder()
        .without_builtin()
        .placeholder_key([5; 32])
        .rules_toml("gitleaks.toml", UPSTREAM)
        .build()
        .expect("gitleaks' own rule file loads")
}

fn cases() -> Vec<(String, bool, String)> {
    CASES
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let l = l.replace(SPLIT, "");
            let mut parts = l.splitn(3, '\t');
            let rule = parts.next().unwrap().to_owned();
            let positive = parts.next().unwrap() == "tp";
            let text: String = serde_json::from_str(parts.next().unwrap()).unwrap();
            (rule, positive, text)
        })
        .collect()
}

#[test]
fn the_upstream_rule_file_loads() {
    let gate = upstream();
    let declared = UPSTREAM.matches("[[rules]]").count();
    // Every rule with a regex compiles; the rest match on a path alone, which
    // means nothing for a transcript.
    assert_eq!(gate.rules().len() + gate.skipped_rules(), declared);
    assert!(
        gate.rules().len() >= 200,
        "{} rules loaded",
        gate.rules().len()
    );
    assert!(
        gate.skipped_rules() <= 5,
        "{} rules skipped",
        gate.skipped_rules()
    );
}

#[test]
fn the_upstream_rules_merge_with_the_builtin_ones() {
    let gate = Scrubber::builder()
        .placeholder_key([5; 32])
        .rules_toml("gitleaks.toml", UPSTREAM)
        .build()
        .unwrap();
    let (clean, _) = gate.scan(&RawText::from("password: hunter2correcthorse"));
    assert!(clean.as_str().contains("[redacted:"));
}

#[test]
fn gitleaks_own_cases_pass() {
    let gate = upstream();
    let rules: Vec<String> = gate.rules().into_iter().map(|r| r.id).collect();
    let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut checked, mut unsupported) = (0, 0);
    for (index, (rule, positive, text)) in cases().into_iter().enumerate() {
        if !rules.contains(&rule) {
            unsupported += 1;
            continue;
        }
        if DIFFERENT.iter().any(|d| d.0 == rule && d.1 == text) {
            continue;
        }
        checked += 1;
        if gate
            .matching_rules(&RawText::from(text.as_str()))
            .contains(&rule)
            != positive
        {
            // gitleaks' cases are made up for its tests, so they can be shown.
            wrong.entry(rule).or_default().push(format!(
                "line {} ({}): {text:?}",
                index + 1,
                if positive { "missed" } else { "false positive" }
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {checked} cases wrong:\n{wrong:#?}",
        wrong.values().map(Vec::len).sum::<usize>()
    );
    assert!(
        checked > 300,
        "only {checked} cases checked ({unsupported} for rules not loaded)"
    );
}
