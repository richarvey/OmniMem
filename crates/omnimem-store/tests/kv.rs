//! The non-memory records through the store's public calls: counters at
//! their limits, entries that expire, the maintenance lease, and every call
//! refusing a key that holds another kind of record.

use std::time::Duration;

use omnimem_store::{Fields, Store, StoreError};

fn fields(pairs: &[(&str, &str)]) -> Fields {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn members(m: &[&str]) -> Vec<String> {
    m.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn deleting_fields_keeps_the_rest_and_removes_a_hash_left_empty() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.hash_delete_fields("meta:none", &["a"]).unwrap(), 0);

    store
        .hash_set_expiring(
            "meta:proposal",
            &fields(&[("body", "draft"), ("domain", "rust"), ("user", "local")]),
            Duration::from_hours(1),
        )
        .unwrap();
    assert_eq!(
        store
            .hash_delete_fields("meta:proposal", &["body", "missing"])
            .unwrap(),
        1
    );
    assert_eq!(
        store.hash_get_all("meta:proposal").unwrap().unwrap(),
        fields(&[("domain", "rust"), ("user", "local")])
    );
    // The expiry it had is kept: winding it to now makes the rest go too.
    assert!(store.expire("meta:proposal", Duration::ZERO).unwrap());
    assert_eq!(store.hash_get_all("meta:proposal").unwrap(), None);

    store.hash_set("meta:pair", &fields(&[("a", "1")])).unwrap();
    assert_eq!(store.hash_delete_fields("meta:pair", &["a"]).unwrap(), 1);
    assert_eq!(store.hash_get_all("meta:pair").unwrap(), None);
    assert!(
        store.scan_prefix("meta:pair").unwrap().is_empty(),
        "an emptied hash is gone, not an empty record"
    );
}

#[test]
fn counters_stop_at_the_edge_rather_than_wrapping() {
    let store = Store::open_in_memory().unwrap();
    let max = i64::MAX.to_string();
    store
        .hash_set(
            "meta:metrics",
            &fields(&[("calls", &max), ("spaced", " 41 ")]),
        )
        .unwrap();
    assert_eq!(
        store.hash_incr("meta:metrics", "calls", 5).unwrap(),
        i64::MAX
    );
    assert_eq!(store.hash_incr("meta:metrics", "spaced", 1).unwrap(), 42);
    assert_eq!(store.hash_incr("meta:metrics", "fresh", -3).unwrap(), -3);

    store
        .hash_incr_many(
            "meta:metrics",
            &[("calls", 1), ("fresh", 3), ("new", 7)],
            &fields(&[("last_called_at", "9")]),
        )
        .unwrap();
    let all = store.hash_get_all("meta:metrics").unwrap().unwrap();
    assert_eq!(all["calls"], max);
    assert_eq!(all["fresh"], "0");
    assert_eq!(all["new"], "7");
    assert_eq!(all["last_called_at"], "9");
}

#[test]
fn several_increments_skip_a_field_that_is_not_a_number() {
    let store = Store::open_in_memory().unwrap();
    store
        .hash_set(
            "meta:metrics",
            &fields(&[("calls", "many"), ("errors", "2")]),
        )
        .unwrap();
    store
        .hash_incr_many(
            "meta:metrics",
            &[("calls", 1), ("errors", 1)],
            &Fields::new(),
        )
        .unwrap();
    assert_eq!(
        store.hash_get_all("meta:metrics").unwrap().unwrap(),
        fields(&[("calls", "many"), ("errors", "3")]),
        "the text is left as it was and the rest still count"
    );
    // On a key with nothing there yet, it makes the hash.
    store
        .hash_incr_many(
            "meta:fresh",
            &[("calls", 2)],
            &fields(&[("tool", "recall")]),
        )
        .unwrap();
    assert_eq!(
        store.hash_get_all("meta:fresh").unwrap().unwrap(),
        fields(&[("calls", "2"), ("tool", "recall")])
    );
}

#[test]
fn a_hash_written_with_a_lifetime_goes_when_it_ends_and_merging_keeps_it() {
    let store = Store::open_in_memory().unwrap();
    store
        .hash_set_expiring("log:recall:1", &fields(&[("query", "q")]), Duration::ZERO)
        .unwrap();
    assert_eq!(store.hash_get_all("log:recall:1").unwrap(), None);

    store
        .hash_set_expiring(
            "log:recall:2",
            &fields(&[("query", "q")]),
            Duration::from_hours(1),
        )
        .unwrap();
    // A plain merge keeps the lifetime the hash already has.
    store
        .hash_set("log:recall:2", &fields(&[("results", "3")]))
        .unwrap();
    assert_eq!(store.purge_expired().unwrap(), 0);
    assert!(store.expire("log:recall:2", Duration::ZERO).unwrap());
    assert_eq!(store.purge_expired().unwrap(), 1);
    assert_eq!(store.hash_get_all("log:recall:2").unwrap(), None);
}

#[test]
fn only_a_record_that_is_there_and_not_a_memory_can_be_given_a_lifetime() {
    let store = Store::open_in_memory().unwrap();
    assert!(
        !store
            .expire("meta:missing", Duration::from_mins(1))
            .unwrap()
    );
    store
        .set_fields("mem:episodic:01A", &fields(&[("content", "kept")]))
        .unwrap();
    assert!(!store.expire("mem:episodic:01A", Duration::ZERO).unwrap());
    assert!(store.get("mem:episodic:01A").unwrap().is_some());
    // An entry already past its time is not there to be renewed.
    store
        .string_set("meta:spent", "x", Some(Duration::ZERO))
        .unwrap();
    assert!(!store.expire("meta:spent", Duration::from_hours(1)).unwrap());
    assert_eq!(store.string_get("meta:spent").unwrap(), None);
}

#[test]
fn setting_a_string_again_without_a_lifetime_makes_it_permanent() {
    let store = Store::open_in_memory().unwrap();
    // Written already expired, then written again with no lifetime: were
    // the old expiry kept, it would read as gone.
    store
        .string_set("meta:cache", "old", Some(Duration::ZERO))
        .unwrap();
    store.string_set("meta:cache", "new", None).unwrap();
    assert_eq!(
        store.string_get("meta:cache").unwrap().as_deref(),
        Some("new")
    );
    assert_eq!(store.purge_expired().unwrap(), 0);
    assert!(store.kv_delete("meta:cache").unwrap());
    assert!(!store.kv_delete("meta:cache").unwrap());
    assert_eq!(store.string_get("meta:cache").unwrap(), None);
}

#[test]
fn removing_the_last_member_removes_the_set() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(
        store.set_remove("topics:none", &members(&["a"])).unwrap(),
        0
    );
    assert!(store.set_members("topics:none").unwrap().is_empty());

    store
        .set_add("topics:suppressed", &members(&["a", "b"]))
        .unwrap();
    assert_eq!(
        store
            .set_remove("topics:suppressed", &members(&["b", "a", "zz"]))
            .unwrap(),
        2
    );
    assert!(store.set_members("topics:suppressed").unwrap().is_empty());
    assert!(store.scan_prefix("topics:").unwrap().is_empty());
    // Adding nothing new adds nothing.
    store
        .set_add("topics:suppressed", &members(&["a"]))
        .unwrap();
    assert_eq!(
        store
            .set_add("topics:suppressed", &members(&["a"]))
            .unwrap(),
        0
    );
    assert_eq!(store.set_add("topics:suppressed", &[]).unwrap(), 0);
}

#[test]
fn every_call_refuses_a_key_that_holds_another_kind_of_record() {
    let store = Store::open_in_memory().unwrap();
    store.string_set("meta:string", "x", None).unwrap();
    store.hash_set("meta:hash", &fields(&[("a", "1")])).unwrap();
    store.set_add("topics:set", &members(&["a"])).unwrap();
    let wrong = |result: Result<(), StoreError>, expected: &str, actual: &str| match result {
        Err(StoreError::WrongType {
            expected: e,
            actual: a,
            ..
        }) => assert_eq!((e, a), (expected, actual)),
        other => panic!("expected a wrong type, got {other:?}"),
    };

    wrong(
        store.hash_set("meta:string", &fields(&[("a", "1")])),
        "hash",
        "string",
    );
    wrong(
        store.hash_incr("topics:set", "a", 1).map(|_| ()),
        "hash",
        "set",
    );
    wrong(
        store.hash_incr_many("meta:string", &[("a", 1)], &Fields::new()),
        "hash",
        "string",
    );
    wrong(
        store.hash_delete_fields("topics:set", &["a"]).map(|_| ()),
        "hash",
        "set",
    );
    wrong(
        store.set_add("meta:hash", &members(&["a"])).map(|_| ()),
        "set",
        "hash",
    );
    wrong(
        store
            .set_remove("meta:string", &members(&["a"]))
            .map(|_| ()),
        "set",
        "string",
    );
    wrong(store.string_get("meta:hash").map(|_| ()), "string", "hash");
    wrong(store.string_get("topics:set").map(|_| ()), "string", "set");
    // Nothing was changed by a refused call.
    assert_eq!(
        store.string_get("meta:string").unwrap().as_deref(),
        Some("x")
    );
    assert_eq!(store.set_members("topics:set").unwrap(), ["a"]);
    assert_eq!(
        store.hash_get_all("meta:hash").unwrap().unwrap(),
        fields(&[("a", "1")])
    );
}

#[test]
fn writes_refuse_a_key_outside_the_stores_prefixes() {
    let store = Store::open_in_memory().unwrap();
    let f = fields(&[("a", "1")]);
    let invalid = |result: Result<(), StoreError>| {
        assert!(
            matches!(result, Err(StoreError::InvalidKey(_))),
            "{result:?}"
        );
    };
    invalid(store.hash_set("secret:x", &f));
    invalid(store.hash_set_expiring("secret:x", &f, Duration::from_mins(1)));
    invalid(store.hash_incr("secret:x", "a", 1).map(|_| ()));
    invalid(store.hash_incr_many("secret:x", &[("a", 1)], &f));
    invalid(store.set_add("secret:x", &members(&["a"])).map(|_| ()));
    // A project name that can't be part of a key can't claim a pass.
    invalid(store.claim_maintenance("bad\nname", 1).map(|_| ()));
    assert!(store.scan_prefix("secret:").unwrap().is_empty());
}

#[test]
fn a_pass_is_claimed_when_enough_briefings_have_been_counted() {
    let store = Store::open_in_memory().unwrap();
    let key = "meta:maintenance:omnimem";
    let count = |store: &Store| store.hash_get_all(key).unwrap().unwrap()["briefing_count"].clone();

    // Switched off, nothing is counted at all.
    assert_eq!(store.claim_maintenance("omnimem", 0).unwrap(), None);
    assert_eq!(store.claim_maintenance("omnimem", -5).unwrap(), None);
    assert_eq!(store.hash_get_all(key).unwrap(), None);

    assert_eq!(store.claim_maintenance("omnimem", 3).unwrap(), None);
    assert_eq!(store.claim_maintenance("omnimem", 3).unwrap(), None);
    assert_eq!(count(&store), "2");
    let token = store.claim_maintenance("omnimem", 3).unwrap().unwrap();
    assert_eq!(count(&store), "0", "the claim starts the next interval");

    // While the pass runs, briefings count towards the next one but don't
    // claim, however many there are.
    for _ in 0..4 {
        assert_eq!(store.claim_maintenance("omnimem", 3).unwrap(), None);
    }
    assert_eq!(count(&store), "4");

    // Somebody else's token publishes nothing and frees nothing.
    store
        .finish_maintenance("omnimem", "01NOTTHETOKEN", "111", "{}")
        .unwrap();
    assert!(
        !store
            .hash_get_all(key)
            .unwrap()
            .unwrap()
            .contains_key("last_maintenance_at")
    );
    assert_eq!(store.claim_maintenance("omnimem", 3).unwrap(), None);

    store
        .finish_maintenance("omnimem", &token, "222", r#"{"duplicates_archived": 1}"#)
        .unwrap();
    let report = store.hash_get_all(key).unwrap().unwrap();
    assert_eq!(report["last_maintenance_at"], "222");
    assert_eq!(
        report["last_maintenance_summary"],
        r#"{"duplicates_archived": 1}"#
    );
    assert_eq!(report["briefing_count"], "5", "later briefings are kept");
    // The lease is free and the count is already past the interval.
    let next = store.claim_maintenance("omnimem", 3).unwrap().unwrap();
    assert_ne!(next, token);
    // Another project's count is its own.
    assert_eq!(store.claim_maintenance("elsewhere", 2).unwrap(), None);
}

#[test]
fn a_briefing_count_that_is_not_a_number_is_an_error_not_a_reset() {
    let store = Store::open_in_memory().unwrap();
    store
        .hash_set(
            "meta:maintenance:omnimem",
            &fields(&[("briefing_count", "several"), ("last_maintenance_at", "9")]),
        )
        .unwrap();
    match store.claim_maintenance("omnimem", 1) {
        Err(StoreError::NotAnInteger { key, field }) => {
            assert_eq!(key, "meta:maintenance:omnimem");
            assert_eq!(field, "briefing_count");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        store
            .hash_get_all("meta:maintenance:omnimem")
            .unwrap()
            .unwrap()["briefing_count"],
        "several"
    );
    assert_eq!(
        store.string_get("meta:maintenance_claim:omnimem").unwrap(),
        None
    );

    // A record of another kind under the counter's key is refused too.
    store
        .string_set("meta:maintenance:other", "x", None)
        .unwrap();
    assert!(matches!(
        store.claim_maintenance("other", 1),
        Err(StoreError::WrongType { .. })
    ));
}
