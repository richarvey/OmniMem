//! What must hold for any input at all, not just the ones in the corpus.

use omnimem_scrub::{KnownSecrets, PiiClass, RawText, Scrubber};
use proptest::prelude::*;

const KNOWN: &str = "house-format-secret-0042";

fn gate() -> &'static Scrubber {
    static GATE: std::sync::OnceLock<Scrubber> = std::sync::OnceLock::new();
    GATE.get_or_init(|| {
        let mut known = KnownSecrets::new(b"property-tests".to_vec());
        known.add("house", KNOWN).unwrap();
        Scrubber::builder()
            .placeholder_key([9; 32])
            .pii_classes(PiiClass::ALL)
            .known_secrets(known)
            .build()
            .unwrap()
    })
}

/// A token in a format a built-in rule knows, random where a real one is.
fn secret() -> impl Strategy<Value = String> {
    prop_oneof![
        "[A-Za-z0-9]{36}".prop_map(|s| format!("ghp_{s}")),
        "[A-Za-z0-9_-]{40}".prop_map(|s| format!("sk-ant-api03-{s}")),
        "[A-Z2-7]{16}".prop_map(|s| format!("AKIA{s}")),
        "[A-Za-z0-9]{24}".prop_map(|s| format!("sk_live_{s}")),
        "[A-Za-z0-9_-]{22}".prop_map(|s| format!("glpat-{s}")),
        (
            "[A-Za-z0-9_-]{12}",
            "[A-Za-z0-9_-]{12}",
            "[A-Za-z0-9_-]{12}"
        )
            .prop_map(|(a, b, c)| format!("eyJ{a}.{b}.{c}")),
        Just(KNOWN.to_owned()),
    ]
}

/// The things secrets sit next to, the gate's own placeholders (real and
/// forged) and plain noise.
fn fragment() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => any::<String>(),
        4 => "[ -~]{0,40}",
        2 => prop::sample::select(vec![
            "password: ", "PASSWORD=", "token=", "\"api_key\": \"", "secret = '", "Authorization: Bearer ",
            "Cookie: sid=", "postgres://user:", "@host/db", "--password ", "mysql -u root -p", "export ",
            "\n", "\r\n", "\t", " ", "\"", "'", "=", ":", "://", "-----BEGIN PRIVATE KEY-----\n",
            "-----END PRIVATE KEY-----", "[redacted:", "[redacted:jwt#0a1b]", "[redacted:known-secret#ffff]",
            "[redacted:private-key:segment]", "[redacted:nonsense#zzzz]", "]", "#", "ric@example.org",
            "192.168.1.20", "+44 20 7946 0958", "box.tail1234.ts.net",
        ]).prop_map(str::to_owned),
        2 => secret(),
    ]
}

fn text() -> impl Strategy<Value = String> {
    prop::collection::vec(fragment(), 0..14).prop_map(|parts| parts.concat())
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(400) })]

    /// Nothing any rule matches survives: scanning the output finds nothing
    /// and changes nothing.
    #[test]
    fn a_second_scan_finds_nothing(input in text()) {
        let gate = gate();
        let (once, _) = gate.scan(&RawText::from(input.as_str()));
        let (twice, report) = gate.scan(&RawText::from(once.as_str()));
        prop_assert_eq!(report.total(), 0, "rules still matching: {:?}", report.counts.keys().collect::<Vec<_>>());
        prop_assert_eq!(once, twice);
    }

    /// A planted secret never comes out, whatever is around it.
    #[test]
    fn a_planted_secret_never_survives(before in text(), secret in secret(), after in text()) {
        // Whitespace around it, as a token in a log has; glued to arbitrary
        // bytes it stops being that token.
        let input = format!("{before} {secret} {after}");
        let (clean, _) = gate().scan(&RawText::from(input.as_str()));
        prop_assert!(!clean.as_str().contains(&secret), "a secret of {} bytes survived", secret.len());
    }

    /// The output can't run away: each byte in becomes at most one
    /// placeholder's worth out.
    #[test]
    fn the_output_is_bounded(input in text()) {
        let gate = gate();
        let longest_id = gate.rules().iter().map(|r| r.id.len()).max().unwrap_or(0).max(16);
        let (clean, _) = gate.scan(&RawText::from(input.as_str()));
        prop_assert!(clean.len() <= input.len() * (16 + longest_id) + 96);
    }

    /// The same rules, key and input always give the same output and report.
    #[test]
    fn scanning_is_deterministic(input in text()) {
        let gate = gate();
        let a = gate.scan(&RawText::from(input.as_str()));
        let b = gate.scan(&RawText::from(input.as_str()));
        prop_assert_eq!(a, b);
    }

    /// A report never holds a piece of what it reports on.
    #[test]
    fn the_report_never_quotes(before in "[ -~]{0,30}", secret in secret(), after in "[ -~]{0,30}") {
        let input = format!("{before} {secret} {after}");
        let (_, report) = gate().scan(&RawText::from(input.as_str()));
        let json = serde_json::to_string(&report).unwrap();
        prop_assert!(!json.contains(&secret));
    }
}
