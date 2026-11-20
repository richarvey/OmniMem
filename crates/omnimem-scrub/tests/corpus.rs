//! The gate against two corpora: planted secrets, which must all go, and
//! ordinary developer text, which must nearly all stay.

use omnimem_scrub::{RawText, Scrubber};

const SECRETS: &str = include_str!("corpus/secrets.txt");
const ORDINARY: &str = include_str!("corpus/ordinary.txt");

/// Lines of the ordinary corpus the gate may touch, in a hundred. The corpus
/// is the kind of text a session log is made of (hashes, lockfiles, code that
/// names a token without holding one), so anything redacted there is a
/// transcript made harder to read for nothing.
const MAX_FALSE_POSITIVE_PERCENT: usize = 3;

fn gate() -> Scrubber {
    Scrubber::builder()
        .placeholder_key([3; 32])
        .build()
        .unwrap()
}

/// The planted secrets, whole. The file holds the one GitHub's push protection
/// would refuse as a live key broken by a marker, which is taken out here.
fn secrets() -> &'static str {
    static JOINED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    JOINED.get_or_init(|| SECRETS.replace("<:cut:>", ""))
}

/// (rule id, secret, line holding it)
fn planted() -> Vec<(&'static str, &'static str, String)> {
    secrets()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.splitn(3, '\t');
            let (rule, secret, line) = (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            );
            (rule, secret, line.replace("{}", secret))
        })
        .collect()
}

#[test]
fn every_planted_secret_goes() {
    let gate = gate();
    for (rule, secret, line) in planted() {
        let (clean, report) = gate.scan(&RawText::from(line.as_str()));
        // Name the rule, never the text: a failure means the secret survived.
        assert!(
            !clean.as_str().contains(secret),
            "{rule}: the secret survived"
        );
        assert!(report.total() > 0, "{rule}: nothing reported");
        assert!(
            clean.as_str().contains("[redacted:"),
            "{rule}: no placeholder"
        );
    }
}

#[test]
fn every_builtin_rule_has_a_planted_secret() {
    let gate = gate();
    let covered: std::collections::BTreeSet<&str> = planted().iter().map(|p| p.0).collect();
    for rule in gate.rules() {
        // Their fixtures are whole blocks, tested in the crate itself.
        if ["private-key", "cloudflare-origin-ca-key"].contains(&rule.id.as_str()) {
            continue;
        }
        assert!(
            covered.contains(rule.id.as_str()),
            "no planted secret for {}",
            rule.id
        );
    }
}

#[test]
fn the_rule_named_in_the_corpus_is_the_one_that_fires() {
    let gate = gate();
    for (rule, _, line) in planted() {
        let (_, report) = gate.scan(&RawText::from(line.as_str()));
        assert!(
            report.counts.contains_key(rule),
            "{rule} didn't fire; fired: {:?}",
            report.counts.keys().collect::<Vec<_>>()
        );
    }
}

#[test]
fn all_of_them_together_go_too() {
    let gate = gate();
    let all: String = planted().iter().map(|p| format!("{}\n", p.2)).collect();
    let mut session = gate.session();
    // One line a segment, as a transcript's turns would be.
    let clean: Vec<_> = all
        .lines()
        .map(|l| session.scan(&RawText::from(l)))
        .collect();
    let joined: String = clean.iter().map(|c| format!("{c}\n")).collect();
    for (rule, secret, _) in planted() {
        assert!(!joined.contains(secret), "{rule}: the secret survived");
    }
    assert!(!session.quarantined());
}

#[test]
fn ordinary_text_stays_readable() {
    let gate = gate();
    let lines: Vec<&str> = ORDINARY.lines().filter(|l| !l.trim().is_empty()).collect();
    let touched: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| gate.scan(&RawText::from(*l)).0.as_str() != *l)
        .collect();
    let allowed = lines.len() * MAX_FALSE_POSITIVE_PERCENT / 100;
    // Ordinary text is safe to print, which is the point of the corpus.
    assert!(
        touched.len() <= allowed,
        "{} of {} ordinary lines were redacted (at most {allowed} allowed):\n{}",
        touched.len(),
        lines.len(),
        touched.join("\n")
    );
}
