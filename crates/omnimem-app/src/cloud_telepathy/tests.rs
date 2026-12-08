//! Telepathy against an in-process relay that keeps the contract's
//! semantics: one ordered log per group, `seq` from 1, a machine's own
//! batches left out of its pulls while `head` moves past them, the group's
//! key fixed by the first push, and 402, 409 and 413 where the relay sends
//! them.

use std::collections::BTreeMap;
use std::sync::Mutex;

use omnimem_store::{AuditLevel, AuditQuery, Fields, Store, TOPICS_KEY, field_syncs};

use super::*;

const GROUP: &str = "grp_home";
const MODEL: &str = "sentence-transformers/all-MiniLM-L6-v2";

#[derive(Default)]
struct Log {
    batches: Vec<Incoming>,
    key_id: Option<String>,
    off: bool,
}

#[derive(Clone, Default)]
struct Cloud(Arc<Mutex<Log>>);

impl Cloud {
    fn relay(&self, me: &str) -> FakeRelay {
        FakeRelay {
            log: self.0.clone(),
            me: me.to_owned(),
        }
    }

    /// Every byte the relay holds.
    fn stored(&self) -> Vec<u8> {
        let log = self.0.lock().unwrap();
        log.batches.iter().flat_map(|b| b.data.clone()).collect()
    }
}

struct FakeRelay {
    log: Arc<Mutex<Log>>,
    me: String,
}

fn refused(status: u16) -> anyhow::Error {
    Refused { status, said: None }.into()
}

impl Relay for FakeRelay {
    fn ask(&self, _key_id: Option<&str>) -> Result<Asked> {
        let log = self.log.lock().unwrap();
        Ok(Asked {
            on: !log.off,
            group_id: Some(GROUP.to_owned()),
            key_id: log.key_id.clone(),
            head: log.batches.len() as u64,
            floor: 0,
            machines: ["inst_a", "inst_b", "inst_c", "inst_d"]
                .iter()
                .map(|id| Machine {
                    instance_id: (*id).to_owned(),
                    label: Some(format!("{id}-laptop")),
                    pushed_at: None,
                    pulled_at: None,
                })
                .collect(),
            again: Duration::from_secs(300),
        })
    }

    fn push(&self, key_id: &str, sealed: &[u8]) -> Result<u64> {
        let mut log = self.log.lock().unwrap();
        if log.off {
            return Err(refused(402));
        }
        if log.key_id.as_deref().is_some_and(|k| k != key_id) {
            return Err(refused(409));
        }
        if sealed.len() > MAX_SEALED {
            return Err(refused(413));
        }
        log.key_id.get_or_insert_with(|| key_id.to_owned());
        let seq = log.batches.len() as u64 + 1;
        log.batches.push(Incoming {
            seq,
            from: self.me.clone(),
            at: 0,
            data: sealed.to_vec(),
        });
        Ok(seq)
    }

    fn pull(&self, after: u64, _wait: u64) -> Result<Pulled> {
        let log = self.log.lock().unwrap();
        if log.off {
            return Err(refused(402));
        }
        Ok(Pulled {
            batches: log
                .batches
                .iter()
                .filter(|b| b.seq > after && b.from != self.me)
                .cloned()
                .collect(),
            head: log.batches.len() as u64,
            more: false,
        })
    }
}

fn backup_key() -> SyncKey {
    SyncKey::derive(&[7; 32])
}

/// A store that has joined as `id`.
fn machine(id: &str) -> Store {
    let store = Store::open_in_memory().unwrap();
    store.telepathy_join(id).unwrap();
    store
}

fn me<'a>(store: &'a Store, relay: &'a FakeRelay) -> Telepath<'a> {
    Telepath {
        store,
        relay,
        instance_id: relay.me.clone(),
        key: backup_key(),
        model: MODEL.to_owned(),
        embedder: None,
    }
}

fn sync(store: &Store, relay: &FakeRelay) {
    me(store, relay).turn(0).unwrap();
}

fn fields(pairs: &[(&str, &str)]) -> Fields {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

type Synced = (BTreeMap<String, Fields>, Vec<String>);

/// What travels, as a store holds it: every synced field of every memory
/// that travels, and the suppressed topics.
fn synced(store: &Store) -> Synced {
    let mut memories = BTreeMap::new();
    for prefix in [
        "mem:episodic:",
        "mem:knowledge:",
        "mem:preference:",
        "mem:project:",
    ] {
        for key in store.scan_prefix(prefix).unwrap() {
            let all = store.get(&key).unwrap().unwrap();
            memories.insert(
                key,
                all.into_iter().filter(|(n, _)| field_syncs(n)).collect(),
            );
        }
    }
    (memories, store.set_members(TOPICS_KEY).unwrap())
}

#[test]
fn a_batch_seals_to_a_fixed_layout_and_opens_again() {
    let key = backup_key();
    let batch_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let nonce = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let plain = br#"{"v":1,"model":"m","records":[]}"#;
    let sealed = seal_with(&key, GROUP, "inst_a", batch_id, nonce, plain).unwrap();
    assert_eq!(sealed[0], 1);
    assert_eq!(&sealed[1..27], batch_id.as_bytes());
    assert_eq!(&sealed[27..39], &nonce);
    assert_eq!(sealed.len(), 39 + plain.len() + 16);
    let hex: String = sealed.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(key.id(), FIXED_KEY_ID);
    assert_eq!(hex, FIXED_VECTOR);
    let (id, opened) = open(&key, GROUP, "inst_a", &sealed).unwrap();
    assert_eq!(id, batch_id);
    assert_eq!(opened, plain);
}

/// The sync key's id and a sealed batch for backup key bytes `[7; 32]`,
/// pinned so the layout and the derivation can't drift unnoticed. Both were
/// also worked out apart from this code, from the spec's words alone, with
/// Python's `cryptography` (HKDF, ChaCha20Poly1305), and agree.
const FIXED_KEY_ID: &str = "ef63d4ef5a875eb0";
const FIXED_VECTOR: &str = concat!(
    "01303141525a334e44454b545356345252464651363947354641560102030405060708090a0b0c",
    "b7849a4e581a54a9efe79834f4b72c979d724f96f3bcdcb7b48c707f92a324b448ee3e24b927bb4e",
    "125eaf6daa4cf588"
);

#[test]
fn the_sync_key_is_not_the_backup_key_and_says_only_its_id() {
    let backup = [7u8; 32];
    let sync = SyncKey::derive(&backup);
    assert_ne!(sync.0, backup);
    assert_eq!(sync.id().len(), 16);
    assert_eq!(format!("{sync:?}"), format!("SyncKey({})", sync.id()));
    assert_ne!(SyncKey::derive(&[8; 32]).id(), sync.id());
}

#[test]
fn a_tampered_batch_doesnt_open() {
    let key = backup_key();
    let (_, sealed) = seal(&key, GROUP, "inst_a", b"{}").unwrap();
    assert!(open(&key, GROUP, "inst_a", &sealed).is_ok());
    for at in [5, 30, sealed.len() - 1] {
        let mut bad = sealed.clone();
        bad[at] ^= 1;
        assert!(open(&key, GROUP, "inst_a", &bad).is_err(), "byte {at}");
    }
    // Under another machine's name, or moved to another group.
    assert_eq!(open(&key, GROUP, "inst_b", &sealed), Err(Unopened::Refused));
    assert_eq!(
        open(&key, "grp_work", "inst_a", &sealed),
        Err(Unopened::Refused)
    );
    assert_eq!(
        open(&SyncKey::derive(&[8; 32]), GROUP, "inst_a", &sealed),
        Err(Unopened::Refused)
    );
    let mut newer = sealed.clone();
    newer[0] = 2;
    assert_eq!(
        open(&key, GROUP, "inst_a", &newer),
        Err(Unopened::NewerFormat(2))
    );
    assert_eq!(
        open(&key, GROUP, "inst_a", &sealed[..20]),
        Err(Unopened::Malformed)
    );
}

#[test]
fn nothing_is_recorded_before_joining() {
    let store = Store::open_in_memory().unwrap();
    store
        .set_fields("mem:episodic:01A", &fields(&[("content", "x")]))
        .unwrap();
    store.set_add(TOPICS_KEY, &["redis".to_owned()]).unwrap();
    store.delete("mem:episodic:01A").unwrap();
    assert_eq!(store.telepathy_state().unwrap(), None);
    assert!(store.telepathy_pending(100).unwrap().is_empty());
}

#[test]
fn joining_seeds_what_is_already_here_and_leaving_keeps_it() {
    let store = Store::open_in_memory().unwrap();
    store
        .set_fields("mem:episodic:01A", &fields(&[("content", "x")]))
        .unwrap();
    store
        .set_fields("mem:skill:gen:rust", &fields(&[("content", "a skill")]))
        .unwrap();
    store.set_add(TOPICS_KEY, &["redis".to_owned()]).unwrap();
    assert_eq!(
        store.telepathy_join("inst_a").unwrap(),
        2,
        "skills wait for phase 3"
    );
    let pending = store.telepathy_pending(100).unwrap();
    let kinds: Vec<_> = pending
        .iter()
        .map(|p| (p.kind.as_str(), p.key.as_str()))
        .collect();
    assert!(kinds.contains(&("memory", "mem:episodic:01A")));
    assert!(kinds.contains(&("topic", "redis")));
    let dir = std::env::temp_dir().join(format!("omnimem-telepathy-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("cloud")).unwrap();
    std::fs::write(state_path(&dir), "{}").unwrap();
    assert!(leave(&dir, &store).unwrap());
    assert!(!state_path(&dir).exists());
    assert_eq!(store.telepathy_state().unwrap(), None);
    assert!(store.telepathy_pending(100).unwrap().is_empty());
    assert!(
        store.get("mem:episodic:01A").unwrap().is_some(),
        "every memory stays"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_applied_change_is_never_sent_back() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "from a")]))
        .unwrap();
    sync(&a, &ra);
    sync(&b, &rb);
    assert_eq!(
        b.get("mem:episodic:01A").unwrap().unwrap()["content"],
        "from a"
    );
    assert!(b.telepathy_pending(100).unwrap().is_empty(), "no echo");
    sync(&b, &rb);
    assert_eq!(cloud.0.lock().unwrap().batches.len(), 1);
    // It is in B's audit log as telepathy's, naming A by its label.
    b.set_audit_level(AuditLevel::Writes);
    a.set_fields("mem:episodic:01A", &fields(&[("project", "apollo")]))
        .unwrap();
    sync(&a, &ra);
    sync(&b, &rb);
    let rows = b
        .audit_entries(&AuditQuery {
            key: Some("mem:episodic:01A".into()),
            ..AuditQuery::default()
        })
        .unwrap();
    assert_eq!(rows[0].actor, "telepathy");
    assert_eq!(rows[0].client, "inst_a-laptop");
}

#[test]
fn a_batch_applied_once_is_never_applied_again() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    sync(&a, &ra);
    sync(&b, &rb);
    b.set_fields("mem:episodic:01A", &fields(&[("content", "two")]))
        .unwrap();
    // The relay replays A's batch at a new seq.
    {
        let mut log = cloud.0.lock().unwrap();
        let mut again = log.batches[0].clone();
        again.seq = log.batches.len() as u64 + 1;
        log.batches.push(again);
    }
    let report = me(&b, &rb).pull(GROUP, 0, &BTreeMap::new()).unwrap();
    assert_eq!(report.applied, 1, "opened, seen before, changed nothing");
    assert_eq!(
        b.get("mem:episodic:01A").unwrap().unwrap()["content"],
        "two"
    );
}

#[test]
fn a_batch_that_doesnt_open_is_refused_and_passed_over() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    sync(&a, &ra);
    {
        let mut log = cloud.0.lock().unwrap();
        // A flipped bit, and the batch moved under another machine's name.
        let mut flipped = log.batches[0].clone();
        flipped.data[40] ^= 1;
        flipped.seq = 2;
        let mut moved = log.batches[0].clone();
        moved.from = "inst_c".into();
        moved.seq = 3;
        log.batches[0].data[45] ^= 1;
        log.batches.push(flipped);
        log.batches.push(moved);
    }
    let report = me(&b, &rb).pull(GROUP, 0, &BTreeMap::new()).unwrap();
    assert_eq!((report.applied, report.refused), (0, 3));
    assert!(b.get("mem:episodic:01A").unwrap().is_none());
    assert_eq!(position(&b).after, 3);
}

#[test]
fn a_batch_from_another_model_stops_the_pull_there() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    let a_on_bge = Telepath {
        model: "BAAI/bge-small-en-v1.5".into(),
        ..me(&a, &ra)
    };
    a_on_bge.turn(0).unwrap();
    let problem = me(&b, &rb).turn(0).unwrap_err();
    assert!(problem.downcast_ref::<Stopped>().is_some(), "{problem:#}");
    assert!(why(&problem).contains("EMBEDDING_MODEL"), "{problem:#}");
    assert_eq!(position(&b).after, 0, "it stays before the batch");
    assert!(b.get("mem:episodic:01A").unwrap().is_none());
    assert!(
        status(&b)
            .unwrap()
            .stopped
            .unwrap()
            .contains("EMBEDDING_MODEL")
    );
}

#[test]
fn a_newer_format_or_an_unknown_record_stops_the_pull_too() {
    for plaintext in [
        serde_json::json!({"v": 2, "model": MODEL, "records": []}),
        serde_json::json!({"v": 1, "model": MODEL, "records": [{"kind": "trust", "key": "mem:episodic:01A"}]}),
    ] {
        let cloud = Cloud::default();
        let b = machine("inst_b");
        let rb = cloud.relay("inst_b");
        let (_, sealed) = seal(
            &backup_key(),
            GROUP,
            "inst_a",
            &serde_json::to_vec(&plaintext).unwrap(),
        )
        .unwrap();
        cloud
            .relay("inst_a")
            .push(&backup_key().id(), &sealed)
            .unwrap();
        let problem = me(&b, &rb).pull(GROUP, 0, &BTreeMap::new()).unwrap_err();
        assert!(why(&problem).contains("update OmniMem"), "{problem:#}");
        assert_eq!(position(&b).after, 0);
    }
}

#[test]
fn a_machine_with_another_recovery_code_is_told_so() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    sync(&a, &ra);
    b.set_fields("mem:episodic:01B", &fields(&[("content", "two")]))
        .unwrap();
    let other = Telepath {
        key: SyncKey::derive(&[9; 32]),
        ..me(&b, &rb)
    };
    let problem = other.turn(0).unwrap_err();
    assert_eq!(why(&problem), ANOTHER_KEY);
    assert_eq!(status(&b).unwrap().stopped.as_deref(), Some(ANOTHER_KEY));
    assert_eq!(
        b.telepathy_state().unwrap().unwrap().outbox,
        1,
        "kept to send"
    );
}

#[test]
fn a_group_switched_off_neither_pushes_nor_pulls() {
    let cloud = Cloud::default();
    cloud.0.lock().unwrap().off = true;
    let a = machine("inst_a");
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    let asked = me(&a, &cloud.relay("inst_a")).turn(0).unwrap();
    assert!(!asked.on);
    assert_eq!(a.telepathy_state().unwrap().unwrap().outbox, 1);
    assert!(cloud.stored().is_empty());
}

#[test]
fn moving_to_another_group_starts_its_log_from_the_beginning() {
    let b = machine("inst_b");
    keep_position(
        &b,
        &Position {
            group_id: "grp_old".into(),
            after: 40,
        },
    )
    .unwrap();
    let cloud = Cloud::default();
    me(&b, &cloud.relay("inst_b"))
        .pull(GROUP, 0, &BTreeMap::new())
        .unwrap();
    assert_eq!(
        position(&b),
        Position {
            group_id: GROUP.into(),
            after: 0
        }
    );
    // A position past the log's head is taken back to it.
    keep_position(
        &b,
        &Position {
            group_id: GROUP.into(),
            after: 40,
        },
    )
    .unwrap();
    let a = machine("inst_a");
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    sync(&a, &cloud.relay("inst_a"));
    me(&b, &cloud.relay("inst_b"))
        .pull(GROUP, 0, &BTreeMap::new())
        .unwrap();
    assert_eq!(position(&b).after, 1);
}

#[test]
fn a_relay_answer_is_read_as_the_contract_spells_it() {
    let asked = read_ask(&serde_json::json!({
        "on": false, "group_id": null, "ask_again_seconds": 15
    }));
    assert!(!asked.on);
    assert_eq!(asked.group_id, None);
    assert_eq!(asked.again, Duration::from_secs(15));
    let asked = read_ask(&serde_json::json!({
        "on": true, "group_id": "grp_x", "key_id": "0123456789abcdef", "head": 42, "floor": 0,
        "machines": [{"instance_id": "inst_a", "label": "laptop", "pushed_at": 1796000000, "pulled_at": 1796000100}],
        "ask_again_seconds": 300
    }));
    assert_eq!(asked.group_id.as_deref(), Some("grp_x"));
    assert_eq!(asked.key_id.as_deref(), Some("0123456789abcdef"));
    assert_eq!(asked.machines[0].label.as_deref(), Some("laptop"));
    let pulled = read_pull(&serde_json::json!({
        "batches": [{"seq": 43, "from": "inst_a", "at": 1796000200, "data": "AQID"}],
        "head": 43, "more": false
    }))
    .unwrap();
    assert_eq!(pulled.batches[0].data, [1, 2, 3]);
    assert_eq!(pulled.head, 43);
    assert!(
        read_pull(
            &serde_json::json!({"batches": [{"seq": 1, "from": "a/b", "data": ""}], "head": 1})
        )
        .is_err()
    );
}

/// A forget racing an edit on another machine: the memory is gone
/// everywhere, and no machine's audit log still holds what it said.
#[test]
fn a_forget_wins_over_a_racing_edit_and_is_scrubbed_everywhere() {
    let cloud = Cloud::default();
    let stores = [machine("inst_a"), machine("inst_b"), machine("inst_c")];
    let relays = [
        cloud.relay("inst_a"),
        cloud.relay("inst_b"),
        cloud.relay("inst_c"),
    ];
    for store in &stores {
        store.set_audit_level(AuditLevel::Full);
    }
    let key = "mem:episodic:01SECRET";
    stores[0]
        .set_fields(key, &fields(&[("content", "the launch code is 7291")]))
        .unwrap();
    for (s, r) in stores.iter().zip(&relays) {
        sync(s, r);
    }
    // B edits while A forgets, neither having seen the other.
    stores[1]
        .set_fields(
            key,
            &fields(&[
                ("content", "the launch code is 8302"),
                ("tags", r#"["ops"]"#),
            ]),
        )
        .unwrap();
    stores[0].delete(key).unwrap();
    for _ in 0..2 {
        for (s, r) in stores.iter().zip(&relays) {
            sync(s, r);
        }
    }
    for store in &stores {
        assert!(store.get(key).unwrap().is_none());
        for row in store.audit_entries(&AuditQuery::default()).unwrap() {
            let text = format!("{}{}", row.from, row.to);
            assert!(!text.contains("7291") && !text.contains("8302"), "{text}");
        }
    }
}

/// A tiny deterministic generator, so a failing seed can be run again.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Three machines make random changes and reach the relay at random, some
/// staying away for a while. Once each has pushed and pulled, all three
/// hold the same synced data. A fourth then takes every batch out of order
/// and twice over, and holds the same too. And the relay never held a word.
#[test]
fn three_machines_converge_however_their_changes_arrive() {
    for seed in [1, 2, 3, 42, 1234] {
        converge(seed);
    }
}

fn converge(seed: u64) {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let cloud = Cloud::default();
    let ids = ["inst_a", "inst_b", "inst_c"];
    let stores: Vec<Store> = ids.iter().map(|id| machine(id)).collect();
    let relays: Vec<FakeRelay> = ids.iter().map(|id| cloud.relay(id)).collect();
    let topics = ["redis", "mongodb", "kafka"];
    let mut made = 0;
    let mut words = vec!["rust".to_owned(), "decision".to_owned()];
    for step in 0..300 {
        let store = &stores[dice.below(3)];
        let keys = store.scan_prefix("mem:episodic:").unwrap();
        match dice.below(10) {
            0..=2 => {
                made += 1;
                let key = format!("mem:episodic:01CONV{seed}X{made:04}");
                let content = format!("memory {made} of seed {seed}");
                let project = format!("projectname{}", made % 3);
                words.extend([content.clone(), project.clone(), key.clone()]);
                store
                    .set_fields(
                        &key,
                        &fields(&[
                            ("content", &content),
                            ("project", &project),
                            ("tags", r#"["rust","decision"]"#),
                        ]),
                    )
                    .unwrap();
            }
            3..=5 if !keys.is_empty() => {
                let key = &keys[dice.below(keys.len())];
                let content = format!("edited at step {step}");
                let change = match dice.below(4) {
                    0 => {
                        words.push(content.clone());
                        fields(&[("content", &content)])
                    }
                    1 => fields(&[("tags", &format!(r#"["tagword{}"]"#, dice.below(5)))]),
                    2 => fields(&[(
                        "state",
                        ["active", "archived", "deprioritised"][dice.below(3)],
                    )]),
                    _ => fields(&[("licence", "open"), ("valid_to", "1800000000")]),
                };
                store.set_fields(key, &change).unwrap();
            }
            6 if !keys.is_empty() => {
                let key = keys[dice.below(keys.len())].clone();
                store.delete(&key).unwrap();
            }
            7 => {
                let topic = topics[dice.below(3)].to_owned();
                if dice.below(2) == 0 {
                    store.set_add(TOPICS_KEY, &[topic]).unwrap();
                } else {
                    store.set_remove(TOPICS_KEY, &[topic]).unwrap();
                }
            }
            _ => {
                // Somebody reaches the relay; the others are away.
                let who = dice.below(3);
                sync(&stores[who], &relays[who]);
            }
        }
    }
    for _ in 0..3 {
        for (s, r) in stores.iter().zip(&relays) {
            sync(s, r);
        }
    }
    let expected = synced(&stores[0]);
    assert!(!expected.0.is_empty(), "seed {seed} made nothing");
    for (i, store) in stores.iter().enumerate().skip(1) {
        assert_eq!(synced(store), expected, "seed {seed}, machine {i}");
    }
    for store in &stores {
        assert!(store.telepathy_pending(10).unwrap().is_empty());
    }

    // A late fourth machine, given every batch shuffled and twice over.
    let d = machine("inst_d");
    let rd = cloud.relay("inst_d");
    let late = me(&d, &rd);
    let mut batches = cloud.0.lock().unwrap().batches.clone();
    batches.extend(batches.clone());
    for i in (1..batches.len()).rev() {
        batches.swap(i, dice.below(i + 1));
    }
    for batch in &batches {
        assert!(late.apply(GROUP, batch, &batch.from).unwrap());
    }
    assert_eq!(synced(&d), expected, "seed {seed}, out of order");

    // Every byte the relay holds, searched for every key, content, tag,
    // project and topic.
    let held = cloud.stored();
    let has = |needle: &str| held.windows(needle.len()).any(|w| w == needle.as_bytes());
    words.extend(topics.iter().map(|t| (*t).to_owned()));
    words.extend((0..5).map(|n| format!("tagword{n}")));
    for word in &words {
        assert!(!has(word), "the relay holds {word:?}");
    }
}
