//! Telepathy against an in-process relay that keeps the contract's
//! semantics: one ordered log per group, `seq` from 1, a machine's own
//! batches left out of its pulls while `head` moves past them, the group's
//! key fixed by the first push, and 402, 409 and 413 where the relay sends
//! them. Phase 2's too: a snapshot due, leased to one machine at a time,
//! compacting the log and answering 410 below its floor, and pairing's
//! mailbox.

use std::collections::BTreeMap;
use std::sync::Mutex;

use omnimem_store::{AuditLevel, AuditQuery, Fields, Store, TOPICS_KEY, field_travels};

use super::*;

const GROUP: &str = "grp_home";
const MODEL: &str = "sentence-transformers/all-MiniLM-L6-v2";

#[derive(Default)]
struct Log {
    batches: Vec<Incoming>,
    key_id: Option<String>,
    off: bool,
    /// The newest `seq`, which compaction leaves where it is.
    head: u64,
    floor: u64,
    snapshot: Option<(SnapshotInfo, Vec<u8>)>,
    /// A snapshot is due: the next willing machine gets the lease.
    due: bool,
    /// The lease: its id, who holds it, and whether it has run out.
    lease: Option<(String, String, bool)>,
    snapshots_taken: usize,
    pairings: BTreeMap<String, Pairing>,
    /// Every pairing's ten minutes are up.
    pairings_expired: bool,
}

impl Log {
    fn head(&self) -> u64 {
        self.batches.last().map_or(0, |b| b.seq).max(self.head)
    }
}

/// A pairing as the relay keeps it: only what passes through.
#[derive(Clone, Default)]
struct Pairing {
    holder: String,
    slot: u16,
    msg_a: String,
    joiner: Option<String>,
    msg_b: Option<String>,
    confirm: Option<String>,
    sealed: Option<String>,
    attempts: u64,
    refused: Option<String>,
    closed: bool,
    /// Everything that ever passed through, for looking for the key in.
    seen: Vec<String>,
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

    /// Every byte the relay holds: batches, the snapshot and what passed
    /// through pairing.
    fn stored(&self) -> Vec<u8> {
        let log = self.0.lock().unwrap();
        let mut held: Vec<u8> = log.batches.iter().flat_map(|b| b.data.clone()).collect();
        if let Some((_, bytes)) = &log.snapshot {
            held.extend_from_slice(bytes);
        }
        for pairing in log.pairings.values() {
            for text in &pairing.seen {
                held.extend_from_slice(text.as_bytes());
                held.extend(URL_SAFE_NO_PAD.decode(text).unwrap_or_default());
            }
        }
        held
    }

    fn set_due(&self) {
        self.0.lock().unwrap().due = true;
    }

    fn floor(&self) -> u64 {
        self.0.lock().unwrap().floor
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
    fn ask(&self, key_id: Option<&str>, willing: bool) -> Result<Asked> {
        let mut log = self.log.lock().unwrap();
        let mut lease = None;
        let ours = key_id.is_some() && key_id == log.key_id.as_deref();
        if log.due && log.head() > log.floor && willing && ours {
            let free = match &log.lease {
                None => true,
                Some((_, holder, lapsed)) => *lapsed || *holder == self.me,
            };
            if free {
                let id = match &log.lease {
                    Some((id, holder, false)) if *holder == self.me => id.clone(),
                    _ => format!("lse_{:024}", log.snapshots_taken * 100 + log.batches.len()),
                };
                log.lease = Some((id.clone(), self.me.clone(), false));
                lease = Some(Lease {
                    id,
                    until: 0,
                    part_bytes: 1 << 20,
                });
            }
        }
        Ok(Asked {
            on: !log.off,
            group_id: Some(GROUP.to_owned()),
            key_id: log.key_id.clone(),
            head: log.head(),
            floor: log.floor,
            snapshot: log.snapshot.as_ref().map(|(info, _)| info.clone()),
            lease,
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
        let seq = log.head() + 1;
        log.head = seq;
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
        if after < log.floor {
            return Err(refused(410));
        }
        Ok(Pulled {
            batches: log
                .batches
                .iter()
                .filter(|b| b.seq > after && b.from != self.me)
                .cloned()
                .collect(),
            head: log.head(),
            more: false,
        })
    }

    fn put_snapshot(&self, lease: &Lease, seq: u64, key_id: &str, sealed: &[u8]) -> Result<u64> {
        let mut log = self.log.lock().unwrap();
        let held = matches!(&log.lease, Some((id, holder, false)) if *id == lease.id && *holder == self.me);
        if !held || log.key_id.as_deref() != Some(key_id) || seq <= log.floor || seq > log.head() {
            return Err(refused(409));
        }
        log.snapshots_taken += 1;
        let info = SnapshotInfo {
            id: format!("snp_{:024}", log.snapshots_taken),
            seq,
            from: self.me.clone(),
            size: sealed.len() as u64,
            parts: 1,
        };
        log.snapshot = Some((info, sealed.to_vec()));
        log.floor = seq;
        log.batches.retain(|b| b.seq > seq);
        log.lease = None;
        log.due = false;
        Ok(seq)
    }

    fn get_snapshot(&self, snapshot: &SnapshotInfo) -> Result<Vec<u8>> {
        let log = self.log.lock().unwrap();
        match &log.snapshot {
            Some((info, bytes)) if info == snapshot => Ok(bytes.clone()),
            _ => Err(refused(404)),
        }
    }
}

impl Mailbox for FakeRelay {
    fn pair_open(&self, msg: &str) -> Result<pairing::Opened> {
        let mut log = self.log.lock().unwrap();
        let slot = 100 + log.pairings.len() as u16;
        let id = format!("pai_{:024}", log.pairings.len());
        log.pairings.insert(
            id.clone(),
            Pairing {
                holder: self.me.clone(),
                slot,
                msg_a: msg.to_owned(),
                seen: vec![msg.to_owned()],
                ..Pairing::default()
            },
        );
        Ok(pairing::Opened {
            pairing_id: id,
            slot,
            expires_at: 600,
        })
    }

    fn pair_look(&self, pairing_id: &str) -> Result<pairing::HolderSees> {
        let log = self.log.lock().unwrap();
        let one = self.open_pairing(&log, pairing_id)?;
        Ok(if one.closed {
            pairing::HolderSees::Closed
        } else if let (Some(joiner), Some(msg), Some(confirm)) =
            (&one.joiner, &one.msg_b, &one.confirm)
        {
            pairing::HolderSees::Answered {
                joiner: joiner.clone(),
                msg: msg.clone(),
                confirm: confirm.clone(),
            }
        } else {
            pairing::HolderSees::Waiting
        })
    }

    fn pair_send(&self, pairing_id: &str, sealed: &str) -> Result<()> {
        let mut log = self.log.lock().unwrap();
        self.open_pairing(&log, pairing_id)?;
        let one = log.pairings.get_mut(pairing_id).unwrap();
        one.sealed = Some(sealed.to_owned());
        one.seen.push(sealed.to_owned());
        Ok(())
    }

    fn pair_wrong(&self, pairing_id: &str, msg: &str) -> Result<bool> {
        let mut log = self.log.lock().unwrap();
        self.open_pairing(&log, pairing_id)?;
        let one = log.pairings.get_mut(pairing_id).unwrap();
        one.attempts += 1;
        one.refused = one.joiner.take();
        one.msg_b = None;
        one.confirm = None;
        one.seen.push(msg.to_owned());
        if one.attempts >= 3 {
            one.closed = true;
            return Ok(false);
        }
        one.msg_a = msg.to_owned();
        Ok(true)
    }

    fn pair_find(&self, slot: u16) -> Result<pairing::Found> {
        let log = self.log.lock().unwrap();
        if log.pairings_expired {
            return Err(refused(404));
        }
        log.pairings
            .iter()
            .find(|(_, p)| p.slot == slot && !p.closed && p.holder != self.me && p.sealed.is_none())
            .map(|(id, p)| pairing::Found {
                pairing_id: id.clone(),
                holder: p.holder.clone(),
                msg: p.msg_a.clone(),
            })
            .ok_or_else(|| refused(404))
    }

    fn pair_answer(&self, pairing_id: &str, msg: &str, confirm: &str) -> Result<()> {
        let mut log = self.log.lock().unwrap();
        let one = self.open_pairing(&log, pairing_id)?;
        if one.joiner.is_some() || one.holder == self.me {
            return Err(refused(409));
        }
        let one = log.pairings.get_mut(pairing_id).unwrap();
        one.joiner = Some(self.me.clone());
        one.msg_b = Some(msg.to_owned());
        one.confirm = Some(confirm.to_owned());
        one.seen.extend([msg.to_owned(), confirm.to_owned()]);
        Ok(())
    }

    fn pair_wait(&self, pairing_id: &str) -> Result<pairing::JoinerSees> {
        let mut log = self.log.lock().unwrap();
        let one = self.open_pairing(&log, pairing_id)?.clone();
        if one.joiner.as_deref() == Some(&self.me) {
            if let Some(sealed) = one.sealed {
                // Fetched once, then gone.
                log.pairings.remove(pairing_id);
                return Ok(pairing::JoinerSees::Done { sealed });
            }
            return Ok(pairing::JoinerSees::Answered);
        }
        if one.refused.as_deref() == Some(&self.me) {
            return Ok(if one.closed {
                pairing::JoinerSees::Closed
            } else {
                pairing::JoinerSees::Refused {
                    tries_left: 3 - one.attempts,
                }
            });
        }
        Err(refused(404))
    }
}

impl FakeRelay {
    fn open_pairing<'l>(&self, log: &'l Log, pairing_id: &str) -> Result<&'l Pairing> {
        if log.pairings_expired {
            return Err(refused(404));
        }
        log.pairings.get(pairing_id).ok_or_else(|| refused(404))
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
        feeds: None,
        fetches_feeds: false,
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

/// The memories, the suppressed topics, and (phase 4) the reading list and
/// which machines fetch it.
type Synced = (
    BTreeMap<String, Fields>,
    Vec<String>,
    (BTreeMap<String, serde_json::Value>, BTreeMap<String, bool>),
);

/// Where two machines' synced data differ, field by field, for a failure
/// to say.
fn differences(a: &Synced, b: &Synced) -> String {
    let mut out = Vec::new();
    let keys: std::collections::BTreeSet<&String> = a.0.keys().chain(b.0.keys()).collect();
    for key in keys {
        match (a.0.get(key), b.0.get(key)) {
            (Some(x), Some(y)) => {
                let names: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
                for name in names {
                    if x.get(name) != y.get(name) {
                        out.push(format!(
                            "{key} {name}: {:?} / {:?}",
                            x.get(name),
                            y.get(name)
                        ));
                    }
                }
            }
            (x, y) => out.push(format!("{key}: {} / {}", x.is_some(), y.is_some())),
        }
    }
    if a.1 != b.1 {
        out.push(format!("topics {:?} / {:?}", a.1, b.1));
    }
    if a.2 != b.2 {
        out.push(format!("feeds {:?} / {:?}", a.2, b.2));
    }
    out.join("\n")
}

/// What travels, as a store holds it: every field that travels of every
/// memory (trust, links and skills included), and the suppressed topics.
fn synced(store: &Store) -> Synced {
    let mut memories = BTreeMap::new();
    for prefix in [
        "mem:episodic:",
        "mem:knowledge:",
        "mem:preference:",
        "mem:project:",
        "mem:skill:",
    ] {
        for key in store.scan_prefix(prefix).unwrap() {
            let all = store.get(&key).unwrap().unwrap();
            memories.insert(
                key,
                all.into_iter().filter(|(n, _)| field_travels(n)).collect(),
            );
        }
    }
    (
        memories,
        store.set_members(TOPICS_KEY).unwrap(),
        (
            store.telepathy_feeds().unwrap(),
            store.telepathy_fetchers().unwrap(),
        ),
    )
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
        3,
        "skills travel from phase 3"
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
        serde_json::json!({"v": 4, "model": MODEL, "records": []}),
        // A feed whose fields this version doesn't keep.
        serde_json::json!({"v": 3, "model": MODEL, "records": [{"kind": "feed", "url": "https://a.example/rss", "feed": {"url": "https://a.example/rss", "colour": "red"}, "hlc": "1796000000000-0000-inst_a"}]}),
        serde_json::json!({"v": 1, "model": MODEL, "records": [{"kind": "trust", "key": "mem:episodic:01A"}]}),
        serde_json::json!({"v": 2, "model": MODEL, "records": [{"kind": "memory", "key": "mem:episodic:01A", "stamps": {}, "fields": {}, "registers": {"links": []}}]}),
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
            ..Position::default()
        },
    )
    .unwrap();
    let cloud = Cloud::default();
    me(&b, &cloud.relay("inst_b"))
        .pull(GROUP, 0, &BTreeMap::new())
        .unwrap();
    let at = position(&b);
    assert_eq!((at.group_id.as_str(), at.after), (GROUP, 0));
    // A position past the log's head is taken back to it.
    keep_position(
        &b,
        &Position {
            group_id: GROUP.into(),
            after: 40,
            ..Position::default()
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

/// One random change to `store`, as a person's day makes them: a new
/// memory, an edit to one (its text, tags, state, licence and validity), a
/// forget, or a topic suppressed or let go; from phase 3 trust, links,
/// resolutions, dead ends and skills; from phase 4 a project's state, given
/// on this machine, and the reading list (a feed added, renamed or taken
/// off, as `feeds.yml` read before a push records it) and whether this
/// machine fetches it. Every word it writes goes in
/// `words`, to be looked for at the relay. `false` (three times in ten)
/// when the dice say to sync instead.
fn change(
    dice: &mut Dice,
    store: &Store,
    seed: u64,
    step: usize,
    made: &mut usize,
    words: &mut Vec<String>,
) -> bool {
    let topics = ["redis", "mongodb", "kafka"];
    let keys = store.scan_prefix("mem:episodic:").unwrap();
    // A person's changes, as the panel makes them, so trust and skills
    // travel as a person's.
    let _person = omnimem_store::enter(omnimem_store::Actor::Panel, "");
    match dice.below(17) {
        0..=2 => {
            *made += 1;
            let key = format!("mem:episodic:01CONV{seed}X{made:04}");
            let content = format!("memory {made} of seed {seed}");
            let project = format!("projectname{}", *made % 3);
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
            let content = format!("edited at step {step} of seed {seed}");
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
        // Phase 3: trust, links, resolutions, dead ends and skills.
        10 if !keys.is_empty() => {
            let key = &keys[dice.below(keys.len())];
            let trust = ["accepted", "rejected", "candidate", "disputed"][dice.below(4)];
            store.set_fields(key, &fields(&[("trust", trust)])).unwrap();
        }
        11 if keys.len() > 1 => {
            let (a, b) = (dice.below(keys.len()), dice.below(keys.len()));
            // As `link_contradiction`, which skips a pair already linked.
            let linked = store
                .get(&keys[a])
                .unwrap()
                .and_then(|row| row.get("contradictions").cloned())
                .is_some_and(|links| links.contains(&format!("\"{}\"", keys[b])));
            if a != b && !linked {
                let explanation = format!("linkword{step}x{seed}");
                words.push(explanation.clone());
                add_to_list(
                    store,
                    &keys[a],
                    "contradictions",
                    serde_json::json!({"key": keys[b], "explanation": explanation, "detected_at": format!("{step}.0")}),
                );
            }
        }
        12 if !keys.is_empty() => {
            let key = &keys[dice.below(keys.len())];
            let row = store.get(key).unwrap().unwrap_or_default();
            let mut links: Vec<serde_json::Value> = row
                .get("contradictions")
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_default();
            if !links.is_empty() {
                let at = dice.below(links.len());
                let outcome =
                    ["both_valid", "false_positive", "reopened", "supersedes"][dice.below(4)];
                let mut resolution = serde_json::json!({
                    "outcome": outcome,
                    "resolved_at": format!("{step}.{}", dice.below(1000)),
                    "resolved_by": "panel",
                    "machine": store.telepathy_origin().unwrap(),
                });
                // As `put_resolution` does: what it replaces goes in history.
                if let Some(mut prior) = links[at].as_object_mut().unwrap().remove("resolution") {
                    let history = prior
                        .as_object_mut()
                        .unwrap()
                        .remove("history")
                        .unwrap_or_else(|| serde_json::json!([]));
                    let mut history = history.as_array().cloned().unwrap_or_default();
                    history.push(prior);
                    resolution["history"] = serde_json::Value::Array(history);
                }
                links[at]["resolution"] = resolution;
                store
                    .set_fields(
                        key,
                        &fields(&[(
                            "contradictions",
                            &omnimem_core::pyjson::py_json(&serde_json::Value::Array(links)),
                        )]),
                    )
                    .unwrap();
            }
        }
        13 if !keys.is_empty() => {
            let name = format!("deadword{step}x{seed}");
            words.push(name.clone());
            add_to_list(
                store,
                &keys[dice.below(keys.len())],
                "abandoned_approaches",
                serde_json::json!({"name": name, "type": "library", "reason": "slow"}),
            );
        }
        14 => {
            let body = format!("skillbody{step}x{seed}");
            words.push(body.clone());
            store
                .set_fields(
                    &format!("mem:skill:gen:skill{}", dice.below(2)),
                    &fields(&[("body", &body), ("generated", "true"), ("domain", "rust")]),
                )
                .unwrap();
        }
        // Phase 4: a project's state from this machine, kept beside every
        // other machine's.
        15 => {
            let name = format!("convproj{}", dice.below(2));
            let state = format!("stateword{step}x{seed}");
            words.extend([state.clone(), name.clone()]);
            let mut entry = serde_json::Map::new();
            entry.insert("current_state".into(), state.clone().into());
            entry.insert("updated_at".into(), format!("{step}.0").into());
            store
                .telepathy_project_state(
                    &omnimem_core::project_context_key(&name),
                    &fields(&[
                        ("project_name", &name),
                        ("current_state", &state),
                        ("updated_at", &format!("{step}.0")),
                    ]),
                    entry,
                )
                .unwrap();
        }
        16 => {
            let urls: Vec<String> = store.telepathy_feeds().unwrap().into_keys().collect();
            match dice.below(4) {
                0 | 1 => {
                    let url = format!("https://feed{}.example/rss", dice.below(6));
                    let name = format!("feedword{step}x{seed}");
                    words.extend([url.clone(), name.clone()]);
                    let feed = serde_json::json!({"url": url, "name": name});
                    store
                        .telepathy_note_feeds(&BTreeMap::from([(url, feed)]), &[])
                        .unwrap();
                }
                2 if !urls.is_empty() => {
                    let url = urls[dice.below(urls.len())].clone();
                    store
                        .telepathy_note_feeds(&BTreeMap::new(), &[url])
                        .unwrap();
                }
                _ => {
                    store.telepathy_note_fetcher(dice.below(2) == 0).unwrap();
                }
            }
        }
        _ => return false,
    }
    true
}

/// Add `item` to the list in field `name`, as the engine adds a link or a
/// dead end.
fn add_to_list(store: &Store, key: &str, name: &str, item: serde_json::Value) {
    let row = store.get(key).unwrap().unwrap_or_default();
    let mut items: Vec<serde_json::Value> = row
        .get(name)
        .and_then(|l| serde_json::from_str(l).ok())
        .unwrap_or_default();
    items.push(item);
    store
        .set_fields(
            key,
            &fields(&[(
                name,
                &omnimem_core::pyjson::py_json(&serde_json::Value::Array(items)),
            )]),
        )
        .unwrap();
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
        let who = dice.below(3);
        if !change(&mut dice, &stores[who], seed, step, &mut made, &mut words) {
            // Somebody reaches the relay; the others are away.
            sync(&stores[who], &relays[who]);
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
        let got = synced(store);
        assert!(
            got == expected,
            "seed {seed}, machine {i}:\n{}",
            differences(&expected, &got)
        );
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
        assert!(late.apply(GROUP, batch, &batch.from).unwrap().is_some());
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

// -- phase 2: padding, snapshots, leases, compaction, pairing -----------------

#[test]
fn padding_takes_a_size_to_the_next_power_of_two_from_1_kib() {
    for (len, want) in [
        (0, 1024),
        (1, 1024),
        (1024, 1024),
        (1025, 2048),
        (3000, 4096),
        (65_536, 65_536),
        (65_537, 131_072),
    ] {
        assert_eq!(padded(len, usize::MAX), want, "{len}");
    }
    // Never past what fits, and never below what is there.
    assert_eq!(padded(600_000, MOST_PLAIN), MOST_PLAIN);
    assert_eq!(padded(MOST_PLAIN + 5, MOST_PLAIN), MOST_PLAIN + 5);
}

#[test]
fn a_batch_is_padded_before_it_is_sealed_so_its_size_says_little() {
    let cloud = Cloud::default();
    let a = machine("inst_a");
    let ra = cloud.relay("inst_a");
    let sealed_len = |from: usize| {
        cloud.0.lock().unwrap().batches[from..]
            .iter()
            .map(|b| b.data.len())
            .collect::<Vec<_>>()
    };
    a.set_fields("mem:episodic:01A", &fields(&[("content", "short")]))
        .unwrap();
    sync(&a, &ra);
    a.set_fields(
        "mem:episodic:01B",
        &fields(&[("content", "a little longer, but not much")]),
    )
    .unwrap();
    sync(&a, &ra);
    a.set_fields(
        "mem:episodic:01C",
        &fields(&[("content", &"x".repeat(3000))]),
    )
    .unwrap();
    sync(&a, &ra);
    // Header 39 and tag 16 on top of a padded plaintext: two batches of
    // different lengths look the same, and a longer one takes the next step.
    assert_eq!(sealed_len(0), [1024 + 55, 1024 + 55, 4096 + 55]);
    // It still opens and applies: JSON reads past the spaces.
    let b = machine("inst_b");
    sync(&b, &cloud.relay("inst_b"));
    assert_eq!(b.scan_prefix("mem:episodic:").unwrap().len(), 3);
}

#[test]
fn a_snapshot_seals_padded_and_opens_only_as_itself() {
    let key = backup_key();
    let records = vec![SyncRecord::Suppress {
        topic: "redis".into(),
        on: true,
        hlc: "1796000000000-0000-inst_a".into(),
    }];
    let plain = snapshot::plaintext(&records, MODEL, GROUP, 7).unwrap();
    assert!(plain.len().is_power_of_two() && plain.len() >= 1024);
    let sealed = snapshot::seal(&key, GROUP, "inst_a", 7, &plain).unwrap();
    let opened = snapshot::open(&key, GROUP, "inst_a", 7, &sealed).unwrap();
    let contents = snapshot::read(&opened, "inst_a").unwrap();
    assert_eq!(
        (
            contents.model.as_str(),
            contents.group_id.as_str(),
            contents.seq
        ),
        (MODEL, GROUP, 7)
    );
    assert_eq!(contents.records, vec![records[0].to_value()]);
    // Another group, another sender, another seq, another key, a cut or a
    // changed byte: none opens.
    assert!(snapshot::open(&key, "grp_work", "inst_a", 7, &sealed).is_err());
    assert!(snapshot::open(&key, GROUP, "inst_b", 7, &sealed).is_err());
    assert!(snapshot::open(&key, GROUP, "inst_a", 8, &sealed).is_err());
    assert!(snapshot::open(&SyncKey::derive(&[8; 32]), GROUP, "inst_a", 7, &sealed).is_err());
    assert!(snapshot::open(&key, GROUP, "inst_a", 7, &sealed[..sealed.len() - 1]).is_err());
    let mut flipped = sealed.clone();
    flipped[60] ^= 1;
    assert!(snapshot::open(&key, GROUP, "inst_a", 7, &flipped).is_err());
}

/// A machine's store as it is when a pull reaches the head: synced fully,
/// three times round so everyone has everyone's.
fn settle(stores: &[&Store], relays: &[&FakeRelay]) {
    for _ in 0..3 {
        for (s, r) in stores.iter().zip(relays) {
            sync(s, r);
        }
    }
}

#[test]
fn one_machine_at_a_time_takes_a_snapshot_and_a_lapsed_lease_is_taken_over() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    settle(&[&a, &b], &[&ra, &rb]);
    cloud.set_due();
    // A asks first and holds the lease, and then goes quiet without taking it.
    let held = ra
        .ask(Some(&backup_key().id()), true)
        .unwrap()
        .lease
        .unwrap();
    // B can't have it while it is good, so B's turn takes nothing.
    assert!(
        rb.ask(Some(&backup_key().id()), true)
            .unwrap()
            .lease
            .is_none()
    );
    sync(&b, &rb);
    assert_eq!(cloud.0.lock().unwrap().snapshots_taken, 0);
    // A machine of another key is never given it.
    cloud.0.lock().unwrap().lease.as_mut().unwrap().2 = true;
    assert!(
        rb.ask(Some(&SyncKey::derive(&[9; 32]).id()), true)
            .unwrap()
            .lease
            .is_none()
    );
    // Once it has run out, B's next turn takes it over and takes the snapshot.
    sync(&b, &rb);
    assert_eq!(cloud.0.lock().unwrap().snapshots_taken, 1);
    assert_eq!(cloud.floor(), 1);
    // A, late, can't put one in with the lease it had.
    let late = me(&a, &ra).take_snapshot(GROUP, &held, 0).unwrap_err();
    assert_eq!(refused_status(&late), Some(409));
    assert_eq!(cloud.0.lock().unwrap().snapshots_taken, 1);
}

#[test]
fn a_snapshot_waits_for_its_machine_to_be_in_step() {
    let cloud = Cloud::default();
    let a = machine("inst_a");
    let ra = cloud.relay("inst_a");
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    sync(&a, &ra);
    cloud.set_due();
    let lease = ra
        .ask(Some(&backup_key().id()), true)
        .unwrap()
        .lease
        .unwrap();
    // Something waiting to go: no snapshot, since it wouldn't cover it.
    a.set_fields("mem:episodic:01B", &fields(&[("content", "two")]))
        .unwrap();
    assert_eq!(me(&a, &ra).take_snapshot(GROUP, &lease, 0).unwrap(), None);
    // Nothing past the floor: nothing to take either.
    assert_eq!(me(&a, &ra).take_snapshot(GROUP, &lease, 1).unwrap(), None);
    sync(&a, &ra);
    assert_eq!(cloud.0.lock().unwrap().snapshots_taken, 1);
    assert_eq!(cloud.floor(), 2);
}

/// Three machines change things at random. One goes away for a while, still
/// making changes, and while it is gone another takes a snapshot and the log
/// is compacted under it. It comes back below the floor, catches up from the
/// snapshot, sends what it did while away, and all three end the same. A
/// fourth, new, starts from the snapshot and the log, and ends the same too.
#[test]
fn compaction_and_a_machine_below_the_floor_converge() {
    for seed in [1, 2, 3, 42, 1234] {
        converge_across_compaction(seed);
    }
}

fn converge_across_compaction(seed: u64) {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let cloud = Cloud::default();
    let ids = ["inst_a", "inst_b", "inst_c"];
    let stores: Vec<Store> = ids.iter().map(|id| machine(id)).collect();
    let relays: Vec<FakeRelay> = ids.iter().map(|id| cloud.relay(id)).collect();
    let (mut made, mut words) = (0, vec!["rust".to_owned()]);
    for step in 0..200 {
        let who = dice.below(3);
        if !change(&mut dice, &stores[who], seed, step, &mut made, &mut words) {
            sync(&stores[who], &relays[who]);
        }
    }
    // Everyone in step once, then C goes away, still making changes.
    settle(
        &stores.iter().collect::<Vec<_>>(),
        &relays.iter().collect::<Vec<_>>(),
    );
    for step in 200..400 {
        let who = dice.below(3);
        if !change(&mut dice, &stores[who], seed, step, &mut made, &mut words) && who < 2 {
            sync(&stores[who], &relays[who]);
        }
    }
    // A snapshot by whoever asks first while it is due, and more after it.
    for (s, r) in stores[..2].iter().zip(&relays[..2]) {
        sync(s, r);
    }
    cloud.set_due();
    sync(&stores[0], &relays[0]);
    sync(&stores[1], &relays[1]);
    let floor = cloud.floor();
    assert!(floor > 0, "seed {seed}: no snapshot was taken");
    assert!(
        cloud
            .0
            .lock()
            .unwrap()
            .batches
            .iter()
            .all(|b| b.seq > floor)
    );
    for step in 400..450 {
        let who = dice.below(2);
        if !change(&mut dice, &stores[who], seed, step, &mut made, &mut words) {
            sync(&stores[who], &relays[who]);
        }
    }
    // C, away since before the floor, comes back.
    assert!(position(&stores[2]).after < floor, "seed {seed}");
    settle(
        &stores.iter().collect::<Vec<_>>(),
        &relays.iter().collect::<Vec<_>>(),
    );
    let expected = synced(&stores[0]);
    assert!(!expected.0.is_empty(), "seed {seed} made nothing");
    for (i, store) in stores.iter().enumerate().skip(1) {
        let got = synced(store);
        assert!(
            got == expected,
            "seed {seed}, machine {i}:\n{}",
            differences(&expected, &got)
        );
        assert!(store.telepathy_pending(10).unwrap().is_empty());
    }
    // A new machine starts from the snapshot, then the log.
    let d = machine("inst_d");
    let rd = cloud.relay("inst_d");
    sync(&d, &rd);
    assert_eq!(synced(&d), expected, "seed {seed}, the new machine");
    assert!(position(&d).after >= floor);
    let held = cloud.stored();
    let has = |needle: &str| held.windows(needle.len()).any(|w| w == needle.as_bytes());
    for word in &words {
        assert!(!has(word), "seed {seed}: the relay holds {word:?}");
    }
}

/// Every record the relay still holds, opened with the key: its batches and
/// its snapshot.
fn everything_the_relay_holds(cloud: &Cloud) -> Vec<serde_json::Value> {
    let log = cloud.0.lock().unwrap();
    let key = backup_key();
    let mut records = Vec::new();
    for batch in &log.batches {
        let (_, plain) = open(&key, GROUP, &batch.from, &batch.data).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        records.extend(value["records"].as_array().unwrap().iter().cloned());
    }
    if let Some((info, bytes)) = &log.snapshot {
        let opened = snapshot::open(&key, GROUP, &info.from, info.seq, bytes).unwrap();
        records.extend(snapshot::read(&opened, "").unwrap().records);
    }
    records
}

/// A forget, then a snapshot old enough to leave its tombstone out, and a
/// machine that was away the whole time and edited the forgotten memory
/// meanwhile. The memory never comes back: not on the machine that was
/// away, not on the others, not on one that joins later, and nothing the
/// relay holds mentions it once the log is compacted.
#[test]
fn a_forget_survives_compaction_and_never_comes_back() {
    let cloud = Cloud::default();
    let (a, b, c) = (machine("inst_a"), machine("inst_b"), machine("inst_c"));
    let (ra, rb, rc) = (
        cloud.relay("inst_a"),
        cloud.relay("inst_b"),
        cloud.relay("inst_c"),
    );
    let gone = "mem:episodic:01FORGOTTEN";
    a.set_fields(
        gone,
        &fields(&[("content", "the vault code is 4417"), ("project", "vault")]),
    )
    .unwrap();
    a.set_fields("mem:episodic:01KEPT", &fields(&[("content", "kept")]))
        .unwrap();
    settle(&[&a, &b, &c], &[&ra, &rb, &rc]);
    assert!(c.get(gone).unwrap().is_some());
    // C goes away and, while away, edits the memory and makes a new one.
    c.set_fields(gone, &fields(&[("content", "the vault code is 5528")]))
        .unwrap();
    c.set_fields(
        "mem:episodic:01WHILEAWAY",
        &fields(&[("content", "made while away")]),
    )
    .unwrap();
    // A forgets it, and the others hear.
    a.delete(gone).unwrap();
    settle(&[&a, &b], &[&ra, &rb]);
    assert!(b.get(gone).unwrap().is_none());
    // A snapshot taken past the tombstone's 30 days, which leaves it out.
    cloud.set_due();
    let asked = ra.ask(Some(&backup_key().id()), true).unwrap();
    me(&a, &ra)
        .take_snapshot_since(GROUP, &asked.lease.unwrap(), asked.floor, u64::MAX)
        .unwrap()
        .unwrap();
    let held = everything_the_relay_holds(&cloud);
    assert!(!held.is_empty());
    assert!(
        held.iter().all(|r| r["key"] != gone),
        "the relay still holds something of the forgotten memory"
    );
    // C comes back below the floor, catches up, and loses the memory and its
    // edit, while what it made while away reaches everyone.
    assert!(position(&c).after < cloud.floor());
    settle(&[&a, &b, &c], &[&ra, &rb, &rc]);
    for (name, store) in [("a", &a), ("b", &b), ("c", &c)] {
        assert!(store.get(gone).unwrap().is_none(), "{name} has it back");
        assert!(
            store.get("mem:episodic:01WHILEAWAY").unwrap().is_some(),
            "{name}"
        );
        assert!(
            store.get("mem:episodic:01KEPT").unwrap().is_some(),
            "{name}"
        );
    }
    assert!(
        everything_the_relay_holds(&cloud)
            .iter()
            .all(|r| r["key"] != gone)
    );
    // And a machine that joins now never sees it.
    let d = machine("inst_d");
    sync(&d, &cloud.relay("inst_d"));
    assert!(d.get(gone).unwrap().is_none());
    assert_eq!(synced(&d), synced(&a));
}

#[test]
fn a_memory_too_large_for_the_relay_survives_catching_up() {
    let cloud = Cloud::default();
    let (a, c) = (machine("inst_a"), machine("inst_c"));
    let (ra, rc) = (cloud.relay("inst_a"), cloud.relay("inst_c"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    settle(&[&a, &c], &[&ra, &rc]);
    // One the relay refuses: it stays on C, listed as staying.
    let big = "mem:episodic:01BIG";
    c.set_fields(big, &fields(&[("content", &"y".repeat(MAX_SEALED))]))
        .unwrap();
    sync(&c, &rc);
    assert!(local_only(&c).contains(big));
    // C goes away; the log is compacted; C catches up and keeps it.
    a.set_fields("mem:episodic:01B", &fields(&[("content", "two")]))
        .unwrap();
    sync(&a, &ra);
    cloud.set_due();
    sync(&a, &ra);
    assert!(position(&c).after < cloud.floor());
    sync(&c, &rc);
    assert!(c.get(big).unwrap().is_some());
    assert!(c.get("mem:episodic:01B").unwrap().is_some());
}

#[test]
fn a_machine_on_another_model_is_refused_from_the_snapshot_and_sends_nothing() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    sync(&a, &ra);
    cloud.set_due();
    sync(&a, &ra);
    // What `omnimem telepathy join` asks before it writes anything.
    assert_eq!(
        group_model(&rb, &backup_key()).unwrap().as_deref(),
        Some(MODEL)
    );
    assert_eq!(
        group_model(&rb, &SyncKey::derive(&[9; 32]))
            .unwrap_err()
            .to_string(),
        ANOTHER_KEY
    );
    // And a running OmniMem on another model stops before it sends.
    b.set_fields("mem:episodic:01B", &fields(&[("content", "two")]))
        .unwrap();
    let pushed_before = cloud.0.lock().unwrap().head();
    let other = Telepath {
        model: "BAAI/bge-small-en-v1.5".into(),
        ..me(&b, &rb)
    };
    let problem = other.turn(0).unwrap_err();
    assert!(why(&problem).contains("EMBEDDING_MODEL"), "{problem:#}");
    assert_eq!(
        cloud.0.lock().unwrap().head(),
        pushed_before,
        "it sent nothing"
    );
    assert!(b.get("mem:episodic:01A").unwrap().is_none());
}

// Pairing, against the fake mailbox.

const BACKUP_BYTES: [u8; 32] = [42; 32];

fn paired(gift: Gift) -> (Cloud, Result<Gift>) {
    let cloud = Cloud::default();
    let (holder_relay, joiner_relay) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    let mut holder = Holder::open(&holder_relay, GROUP, "inst_a", gift).unwrap();
    let code = Code::parse(&holder.code.to_string()).unwrap();
    let joiner = Joiner::answer(&joiner_relay, GROUP, "inst_b", &code).unwrap();
    assert_eq!(joiner.step(&joiner_relay).unwrap(), Paired::Waiting);
    assert_eq!(
        holder.step(&holder_relay).unwrap(),
        Held::Sent {
            joiner: "inst_b".into()
        }
    );
    let got = match joiner.step(&joiner_relay) {
        Ok(Paired::Got(gift)) => Ok(gift),
        Ok(other) => Err(anyhow!("{other:?}")),
        Err(problem) => Err(problem),
    };
    (cloud, got)
}

#[test]
fn pairing_hands_the_key_over_and_the_relay_learns_nothing_of_it() {
    let (cloud, got) = paired(Gift::BackupKey(BACKUP_BYTES));
    assert_eq!(got.unwrap(), Gift::BackupKey(BACKUP_BYTES));
    let (_, got) = paired(Gift::SyncKey(BACKUP_BYTES));
    assert_eq!(got.unwrap(), Gift::SyncKey(BACKUP_BYTES));
    // Everything that passed through the mailbox, raw and decoded: no key,
    // in bytes or in base64url, and no sync key made from it.
    let held = cloud.stored();
    let has = |needle: &[u8]| held.windows(needle.len()).any(|w| w == needle);
    let sync = SyncKey::derive(&BACKUP_BYTES).bytes();
    for needle in [
        BACKUP_BYTES.to_vec(),
        URL_SAFE_NO_PAD.encode(BACKUP_BYTES).into_bytes(),
        sync.to_vec(),
        URL_SAFE_NO_PAD.encode(sync).into_bytes(),
    ] {
        assert!(!has(&needle[..16]));
    }
    // A code works once: the pairing is gone once fetched.
    let pairings = cloud.0.lock().unwrap().pairings.len();
    assert_eq!(pairings, 0);
}

#[test]
fn a_pairing_code_is_read_however_it_was_typed() {
    let code = Code::parse("427-K7MQ-2XWD").unwrap();
    assert_eq!(code.slot, 427);
    assert_eq!(code.to_string(), "427-K7MQ-2XWD");
    assert_eq!(Code::parse(" 427 k7mq 2xwd ").unwrap(), code);
    assert_eq!(
        Code::parse("427-K7MQ-2XWO").unwrap(),
        Code::parse("427-K7MQ-2XW0").unwrap()
    );
    for bad in [
        "",
        "427",
        "42-K7MQ-2XWD",
        "099-K7MQ-2XWD",
        "427-K7MQ-2XW",
        "427-K7MQ-2XWDX",
        "427-K7MQ-2XWU",
    ] {
        assert!(Code::parse(bad).is_err(), "{bad}");
    }
    assert_eq!(
        format!("{code:?}"),
        "Code(427-…)",
        "Debug never shows the secret"
    );
}

#[test]
fn a_wrong_code_is_refused_three_times_and_then_the_pairing_closes() {
    let cloud = Cloud::default();
    let (holder_relay, joiner_relay) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    let mut holder = Holder::open(
        &holder_relay,
        GROUP,
        "inst_a",
        Gift::BackupKey(BACKUP_BYTES),
    )
    .unwrap();
    let right = holder.code.to_string();
    let wrong = Code::parse(&format!("{}-0000-0000", holder.code.slot)).unwrap();
    for tries_left in [2, 1] {
        let joiner = Joiner::answer(&joiner_relay, GROUP, "inst_b", &wrong).unwrap();
        assert_eq!(
            holder.step(&holder_relay).unwrap(),
            Held::Wrong {
                joiner: "inst_b".into()
            }
        );
        assert_eq!(
            joiner.step(&joiner_relay).unwrap(),
            Paired::Refused { tries_left }
        );
    }
    let joiner = Joiner::answer(&joiner_relay, GROUP, "inst_b", &wrong).unwrap();
    assert_eq!(holder.step(&holder_relay).unwrap(), Held::Closed);
    assert_eq!(joiner.step(&joiner_relay).unwrap(), Paired::Closed);
    // Closed for the right code too.
    assert!(
        Joiner::answer(
            &joiner_relay,
            GROUP,
            "inst_b",
            &Code::parse(&right).unwrap()
        )
        .is_err()
    );
    // Nothing keyed by what was agreed ever went out: nothing was sealed.
    assert!(
        cloud
            .0
            .lock()
            .unwrap()
            .pairings
            .values()
            .all(|p| p.sealed.is_none())
    );
}

#[test]
fn a_pairing_is_once_and_for_ten_minutes() {
    // Used: a second machine with the same code finds nothing.
    let cloud = Cloud::default();
    let (holder_relay, joiner_relay) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    let mut holder = Holder::open(
        &holder_relay,
        GROUP,
        "inst_a",
        Gift::BackupKey(BACKUP_BYTES),
    )
    .unwrap();
    let code = Code::parse(&holder.code.to_string()).unwrap();
    let joiner = Joiner::answer(&joiner_relay, GROUP, "inst_b", &code).unwrap();
    assert!(Joiner::answer(&cloud.relay("inst_c"), GROUP, "inst_c", &code).is_err());
    holder.step(&holder_relay).unwrap();
    assert!(matches!(
        joiner.step(&joiner_relay).unwrap(),
        Paired::Got(_)
    ));
    assert!(Joiner::answer(&cloud.relay("inst_c"), GROUP, "inst_c", &code).is_err());
    assert!(joiner.step(&joiner_relay).is_err(), "fetched once");
    // Expired: neither side finds it.
    let cloud = Cloud::default();
    let holder_relay = cloud.relay("inst_a");
    let mut holder = Holder::open(
        &holder_relay,
        GROUP,
        "inst_a",
        Gift::BackupKey(BACKUP_BYTES),
    )
    .unwrap();
    let code = Code::parse(&holder.code.to_string()).unwrap();
    cloud.0.lock().unwrap().pairings_expired = true;
    assert!(Joiner::answer(&cloud.relay("inst_b"), GROUP, "inst_b", &code).is_err());
    assert!(holder.step(&holder_relay).is_err());
}

#[test]
fn a_key_from_a_pairing_joins_as_the_recovery_code_would() {
    let dir = std::env::temp_dir().join(format!("omnimem-telepathy-pair-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cloud")).unwrap();
    // A backup key becomes this machine's backup key, and the sync key is
    // the one derived from it.
    let key = keep_gift(&dir, &Gift::BackupKey(BACKUP_BYTES)).unwrap();
    assert_eq!(key, SyncKey::derive(&BACKUP_BYTES));
    assert_eq!(sync_key(&dir).unwrap(), Some(key.clone()));
    assert!(matches!(gift(&dir, false).unwrap(), Gift::BackupKey(b) if b == BACKUP_BYTES));
    assert!(matches!(gift(&dir, true).unwrap(), Gift::SyncKey(b) if b == key.bytes()));
    // Another backup key is refused, as `cloud backup setup` refuses one.
    assert!(keep_gift(&dir, &Gift::BackupKey([1; 32])).is_err());
    // A sync key alone is kept on its own, and wins over deriving.
    let other =
        std::env::temp_dir().join(format!("omnimem-telepathy-pair2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(other.join("cloud")).unwrap();
    let given = SyncKey::derive(&[5; 32]);
    keep_gift(&other, &Gift::SyncKey(given.bytes())).unwrap();
    assert_eq!(sync_key(&other).unwrap(), Some(given.clone()));
    assert!(
        crate::cloud_backup::key(&other).unwrap().is_none(),
        "no backup key came with it"
    );
    assert!(
        matches!(gift(&other, false).unwrap(), Gift::SyncKey(_)),
        "it can only pass on what it has"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other);
}

// -- phase 3: fields and conflicts --------------------------------------------

use omnimem_engine::trust::TrustAction;
use omnimem_store::{Actor, enter, trust_of};

/// An embedder for tests: every text the same unit vector.
struct Flat;

impl TextEmbedder for Flat {
    fn dimension(&self) -> usize {
        omnimem_core::VECTOR_DIM
    }

    fn embed_texts(
        &self,
        texts: &[&str],
    ) -> std::result::Result<Vec<Vec<f32>>, omnimem_core::EmbeddingError> {
        Ok(texts
            .iter()
            .map(|_| {
                let mut v = vec![0.0; omnimem_core::VECTOR_DIM];
                v[0] = 1.0;
                v
            })
            .collect())
    }
}

/// An engine on a store that has joined as `id`.
fn engine_machine(id: &str) -> Engine {
    Engine::new(
        Arc::new(machine(id)),
        Arc::new(Flat),
        omnimem_engine::EngineConfig::default(),
    )
}

/// Three machines with engines, and their relays.
fn three() -> (Cloud, [Engine; 3], [FakeRelay; 3]) {
    let cloud = Cloud::default();
    let engines = [
        engine_machine("inst_a"),
        engine_machine("inst_b"),
        engine_machine("inst_c"),
    ];
    let relays = [
        cloud.relay("inst_a"),
        cloud.relay("inst_b"),
        cloud.relay("inst_c"),
    ];
    (cloud, engines, relays)
}

fn settle_engines(engines: &[Engine], relays: &[FakeRelay]) {
    let stores: Vec<&Store> = engines.iter().map(|e| e.store().as_ref()).collect();
    let relays: Vec<&FakeRelay> = relays.iter().collect();
    settle(&stores, &relays);
}

fn trust_here(engine: &Engine, key: &str) -> String {
    trust_of(&engine.store().get(key).unwrap().unwrap()).to_owned()
}

fn conflicts_of(engine: &Engine, kind: &str) -> Vec<serde_json::Value> {
    engine
        .telepathy_conflicts()
        .unwrap()
        .into_iter()
        .filter(|c| c["kind"] == kind)
        .collect()
}

/// The side of a listed conflict whose `field` says `value`.
fn side_saying(conflict: &serde_json::Value, field: &str, value: &str) -> usize {
    conflict["sides"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s[field] == value)
        .and_then(|s| s["index"].as_u64())
        .unwrap() as usize
}

/// A person on A confirms, then a person on B, having seen that, rejects:
/// each applies everywhere with no question. Then A and B change it without
/// seeing each other: every machine puts it back in dispute and asks, each
/// side named by its machine, and a person's answer on a third settles it
/// everywhere.
#[test]
fn a_trust_change_made_after_seeing_the_last_applies_and_two_made_apart_ask_a_person() {
    let (_cloud, engines, relays) = three();
    let key = "mem:knowledge:01FACT";
    engines[0]
        .store()
        .set_fields(
            key,
            &fields(&[
                ("content", "the port is 8080"),
                ("enriched_from", "mem:episodic:01SRC"),
            ]),
        )
        .unwrap();
    settle_engines(&engines, &relays);
    let person = enter(Actor::Panel, "");
    engines[0]
        .set_trust(key, TrustAction::Confirm, None)
        .unwrap();
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(trust_here(engine, key), "accepted");
        assert!(engine.telepathy_conflicts().unwrap().is_empty());
    }
    engines[1]
        .set_trust(key, TrustAction::Reject, None)
        .unwrap();
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(
            trust_here(engine, key),
            "rejected",
            "a later change applies"
        );
        assert!(engine.telepathy_conflicts().unwrap().is_empty());
    }

    // Apart: A restores it, and B, not having seen that, marks it
    // superseded (as a person's resolution would).
    engines[0]
        .set_trust(key, TrustAction::Restore, None)
        .unwrap();
    engines[1]
        .store()
        .set_fields(key, &fields(&[("trust", "superseded")]))
        .unwrap();
    settle_engines(&engines, &relays);
    let mut sides_seen = Vec::new();
    for engine in &engines {
        assert_eq!(trust_here(engine, key), "disputed");
        let conflicts = conflicts_of(engine, "trust");
        assert_eq!(conflicts.len(), 1, "exactly one question on every machine");
        let labels: std::collections::BTreeSet<String> = conflicts[0]["sides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["label"].as_str().unwrap().to_owned())
            .collect();
        sides_seen.push(labels);
    }
    let named = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
    assert_eq!(sides_seen[2], named(&["inst_a-laptop", "inst_b-laptop"]));
    assert_eq!(sides_seen[0], named(&["this machine", "inst_b-laptop"]));

    let conflict = &conflicts_of(&engines[2], "trust")[0];
    let side = side_saying(conflict, "trust", "superseded");
    engines[2]
        .settle_conflict("trust", key, None, side, Some("B was right"), "panel")
        .unwrap();
    drop(person);
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(trust_here(engine, key), "superseded");
        assert!(engine.telepathy_conflicts().unwrap().is_empty());
    }
    // The settling is audited where it was made, as the person's.
    let rows = engines[2]
        .store()
        .audit_entries(&AuditQuery {
            key: Some(key.into()),
            actor: Some("panel".into()),
            ..AuditQuery::default()
        })
        .unwrap();
    assert!(
        rows.iter().any(|r| r.to["trust_action"] == "settle"),
        "{rows:?}"
    );
}

/// A pile of trust conflicts (what a join leaves when two machines held the
/// same memories at different trust) is settled in one go by keeping one
/// machine's side, named as the panel lists it, and only for the memories
/// the person was shown.
#[test]
fn many_trust_conflicts_settle_at_once_keeping_one_machines_side() {
    let (_cloud, engines, relays) = three();
    let keys = [
        "mem:knowledge:01ONE",
        "mem:knowledge:01TWO",
        "mem:knowledge:01NOTSHOWN",
    ];
    for key in keys {
        engines[0]
            .store()
            .set_fields(
                key,
                &fields(&[("content", key), ("enriched_from", "mem:episodic:01SRC")]),
            )
            .unwrap();
    }
    settle_engines(&engines, &relays);
    let person = enter(Actor::Panel, "");
    // Apart: A rejects each extracted fact, B confirms each.
    for key in keys {
        engines[0]
            .set_trust(key, TrustAction::Reject, None)
            .unwrap();
        engines[1]
            .set_trust(key, TrustAction::Confirm, None)
            .unwrap();
    }
    settle_engines(&engines, &relays);
    assert_eq!(conflicts_of(&engines[2], "trust").len(), 3);

    // On C, keep B's side for the two shown; the third waits.
    let shown = vec![
        keys[0].to_owned(),
        keys[1].to_owned(),
        "mem:knowledge:01GONE".to_owned(),
    ];
    let done = engines[2]
        .settle_trust_conflicts("inst_b-laptop", &shown, Some("B was right"))
        .unwrap();
    assert_eq!(
        done,
        omnimem_engine::BulkSettle {
            settled: 2,
            gone: 1,
            no_side: 0
        }
    );
    drop(person);
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(trust_here(engine, keys[0]), "accepted");
        assert_eq!(trust_here(engine, keys[1]), "accepted");
        assert_eq!(
            trust_here(engine, keys[2]),
            "disputed",
            "not shown, not settled"
        );
        assert_eq!(conflicts_of(engine, "trust").len(), 1);
    }

    // On A, its own side is "this machine".
    let _person = enter(Actor::Panel, "");
    let done = engines[0]
        .settle_trust_conflicts("this machine", &[keys[2].to_owned()], None)
        .unwrap();
    assert_eq!(done.settled, 1);
    assert_eq!(trust_here(&engines[0], keys[2]), "rejected");
    assert!(
        engines[0]
            .settle_trust_conflicts("", &[keys[2].to_owned()], None)
            .is_err()
    );
}

/// The trust a memory has on the machine that set it is the trust it has on
/// every other, raised or lowered, whoever set it there: a person, a
/// person's setting (`TRUST_ENRICHMENT=accepted`) or an agent's change. So
/// nothing has to be confirmed again on each machine, and each audit row
/// says which machine set the trust.
#[test]
fn trust_travels_as_the_machine_that_set_it_holds_it_and_the_log_names_that_machine() {
    let (_cloud, engines, relays) = three();
    let (a, b) = (&engines[0], &engines[1]);
    let fact = "mem:knowledge:01ACCEPTEDHERE";
    {
        let _worker = enter(Actor::Enrichment, "");
        a.store()
            .set_fields(
                fact,
                &fields(&[
                    ("content", "the build uses cargo"),
                    ("enriched_from", "mem:episodic:01SRC"),
                    ("trust", "accepted"),
                ]),
            )
            .unwrap();
    }
    let other = "mem:knowledge:01OTHER";
    a.store()
        .set_fields(
            other,
            &fields(&[
                ("content", "deploys go out on Fridays"),
                ("enriched_from", "mem:episodic:01SRC"),
            ]),
        )
        .unwrap();
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(
            trust_here(engine, fact),
            "accepted",
            "A's setting holds everywhere"
        );
        assert_eq!(trust_here(engine, other), "candidate");
    }

    {
        let _person = enter(Actor::Panel, "");
        a.set_trust(other, TrustAction::Confirm, None).unwrap();
    }
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(trust_here(engine, other), "accepted", "a person's confirm");
    }
    // The row on B says the trust came from A, and that a person set it.
    let rows = b
        .store()
        .audit_entries(&AuditQuery {
            key: Some(other.to_owned()),
            ..AuditQuery::default()
        })
        .unwrap();
    let row = rows
        .iter()
        .find(|r| r.to["trust"] == "accepted")
        .expect("B logs the trust it took");
    assert_eq!(row.actor, "telepathy");
    assert_eq!(row.to["trusted_on"], "inst_a");
    assert_eq!(row.to["trusted_by_person"], true);
    assert!(
        row.to["trusted_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );

    {
        let _person = enter(Actor::Panel, "");
        a.set_trust(other, TrustAction::Reject, None).unwrap();
    }
    settle_engines(&engines, &relays);
    assert_eq!(trust_here(b, other), "rejected", "lowering travels");
    {
        let _agent = enter(Actor::Mcp, "agent");
        a.store()
            .set_fields(other, &fields(&[("trust", "accepted")]))
            .unwrap();
    }
    settle_engines(&engines, &relays);
    assert_eq!(trust_here(b, other), "accepted", "as A holds it");
    let rows = b
        .store()
        .audit_entries(&AuditQuery {
            key: Some(other.to_owned()),
            ..AuditQuery::default()
        })
        .unwrap();
    assert_eq!(rows[0].to["trusted_on"], "inst_a");
    assert_eq!(
        rows[0].to["trusted_by_person"], false,
        "an agent, not a person"
    );
    // The origin is kept when the memory is forgotten: it names a machine,
    // never what the memory said.
    {
        let _person = enter(Actor::Panel, "");
        b.store().delete_many(&[other.to_owned()]).unwrap();
    }
    let rows = b
        .store()
        .audit_entries(&AuditQuery {
            key: Some(other.to_owned()),
            ..AuditQuery::default()
        })
        .unwrap();
    assert!(rows.iter().any(|r| r.to["trusted_on"] == "inst_a"));
}

/// What a machine confirmed before it joined arrives confirmed on the
/// others, so joining a second machine doesn't mean confirming everything
/// again there.
#[test]
fn trust_set_before_joining_arrives_as_it_was() {
    let cloud = Cloud::default();
    let first = Store::open_in_memory().unwrap();
    let key = "mem:knowledge:01BEFORE";
    first
        .set_fields(
            key,
            &fields(&[
                ("content", "the cluster runs on arm64"),
                ("enriched_from", "mem:episodic:01SRC"),
            ]),
        )
        .unwrap();
    {
        let _person = enter(Actor::Panel, "");
        first
            .set_fields(key, &fields(&[("trust", "accepted")]))
            .unwrap();
    }
    first.telepathy_join("inst_a").unwrap();
    let second = machine("inst_b");
    let relays = [cloud.relay("inst_a"), cloud.relay("inst_b")];
    settle(&[&first, &second], &[&relays[0], &relays[1]]);
    assert_eq!(trust_of(&second.get(key).unwrap().unwrap()), "accepted");
}

/// An earlier 7.3 build kept another machine's trust in the register but
/// held the memory back at candidate. The first turn after the upgrade
/// gives it that trust, logs which machine set it, and doesn't do it twice
/// or send anything.
#[test]
fn trust_an_earlier_build_held_back_is_taken_once() {
    let (_cloud, engines, relays) = three();
    let (a, b) = (&engines[0], &engines[1]);
    let key = "mem:knowledge:01HELDBACK";
    a.store()
        .set_fields(
            key,
            &fields(&[
                ("content", "releases are cut on the version branch"),
                ("enriched_from", "mem:episodic:01SRC"),
            ]),
        )
        .unwrap();
    {
        let _person = enter(Actor::Panel, "");
        a.set_trust(key, TrustAction::Confirm, None).unwrap();
    }
    settle_engines(&engines, &relays);
    // What the old build left: the register says accepted, the memory
    // says candidate.
    {
        let _old = enter(Actor::Telepathy, "inst_a");
        b.store()
            .set_fields(key, &fields(&[("trust", "candidate")]))
            .unwrap();
    }
    assert_eq!(trust_here(b, key), "candidate");
    // A store upgraded from that build hasn't run the repair yet (syncing
    // here already has).
    b.store().kv_delete("meta:telepathy:trust-taken").unwrap();
    let waiting = b.store().telepathy_pending(100).unwrap().len();
    assert_eq!(b.store().telepathy_take_held_trust().unwrap(), 1);
    assert_eq!(trust_here(b, key), "accepted");
    assert_eq!(
        b.store().telepathy_pending(100).unwrap().len(),
        waiting,
        "nothing to send"
    );
    let rows = b
        .store()
        .audit_entries(&AuditQuery {
            key: Some(key.to_owned()),
            ..AuditQuery::default()
        })
        .unwrap();
    assert_eq!(rows[0].to["trusted_on"], "inst_a");
    assert_eq!(rows[0].to["trusted_by_person"], true);
    // Once a store.
    {
        let _old = enter(Actor::Telepathy, "inst_a");
        b.store()
            .set_fields(key, &fields(&[("trust", "candidate")]))
            .unwrap();
    }
    assert_eq!(b.store().telepathy_take_held_trust().unwrap(), 0);
}

/// Links are only added to, so however machines add them and reach the
/// relay, every machine ends with every link, spelt the same.
#[test]
fn links_stay_a_union_however_their_changes_interleave() {
    for seed in 1..25u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let cloud = Cloud::default();
        let ids = ["inst_a", "inst_b", "inst_c"];
        let stores: Vec<Store> = ids.iter().map(|id| machine(id)).collect();
        let relays: Vec<FakeRelay> = ids.iter().map(|id| cloud.relay(id)).collect();
        let keys: Vec<String> = (0..4).map(|n| format!("mem:episodic:01LINK{n}")).collect();
        for key in &keys {
            stores[0]
                .set_fields(key, &fields(&[("content", key)]))
                .unwrap();
        }
        let store_refs: Vec<&Store> = stores.iter().collect();
        let relay_refs: Vec<&FakeRelay> = relays.iter().collect();
        settle(&store_refs, &relay_refs);
        let mut made = std::collections::BTreeSet::new();
        for step in 0..60 {
            let who = dice.below(3);
            if dice.below(3) == 0 {
                sync(&stores[who], &relays[who]);
                continue;
            }
            let (from, to) = (&keys[dice.below(4)], &keys[dice.below(4)]);
            let linked = stores[who]
                .get(from)
                .unwrap()
                .unwrap()
                .get("contradictions")
                .is_some_and(|l| l.contains(&format!("\"{to}\"")));
            if from == to || linked {
                continue;
            }
            add_to_list(
                &stores[who],
                from,
                "contradictions",
                serde_json::json!({"key": to, "explanation": format!("step {step} on {who}"), "detected_at": format!("{step}.0")}),
            );
            made.insert((from.clone(), to.clone()));
        }
        settle(&store_refs, &relay_refs);
        let expected = synced(&stores[0]);
        for store in &stores[1..] {
            let got = synced(store);
            assert!(
                got == expected,
                "seed {seed}:\n{}",
                differences(&expected, &got)
            );
        }
        for (from, to) in &made {
            let links = &expected.0[from]["contradictions"];
            assert!(
                links.contains(&format!("\"{to}\"")),
                "seed {seed}: {from} lost its link to {to}"
            );
        }
    }
}

/// Two links between memories `a` and `b`, as a model confirms a pair.
fn link_pair(store: &Store, a: &str, b: &str) {
    for (from, to) in [(a, b), (b, a)] {
        add_to_list(
            store,
            from,
            "contradictions",
            serde_json::json!({"key": to, "explanation": "they disagree", "detected_at": "1.0", "verified": true}),
        );
    }
}

/// Two machines resolve one pair without seeing each other: the pair stays
/// settled, and every machine holds exactly one question showing both, each
/// named by its machine. A person's answer on a third settles it
/// everywhere, taking back what the side not chosen did. A resolution made
/// after seeing the last then applies with no question.
#[test]
fn resolutions_made_apart_become_one_question_everywhere_and_the_answer_converges() {
    let (_cloud, engines, relays) = three();
    let (x, y) = ("mem:episodic:01PORTA", "mem:episodic:01PORTB");
    engines[0]
        .store()
        .set_fields(x, &fields(&[("content", "the api listens on 8080")]))
        .unwrap();
    engines[0]
        .store()
        .set_fields(y, &fields(&[("content", "the api listens on 9090")]))
        .unwrap();
    link_pair(engines[0].store(), x, y);
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(engine.open_contradictions().unwrap().len(), 1);
    }
    let _person = enter(Actor::Panel, "");
    let resolve = |engine: &Engine, outcome: &str, winner: Option<&str>| {
        let request = omnimem_engine::ResolveRequest::new(
            x,
            y,
            outcome,
            winner,
            None,
            omnimem_engine::Retire::No,
        )
        .unwrap();
        engine.resolve_contradiction(&request, "panel").unwrap();
    };
    resolve(&engines[0], "supersedes", Some(x));
    resolve(&engines[1], "both_valid", None);
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert!(
            engine.open_contradictions().unwrap().is_empty(),
            "still settled"
        );
        let pending = engine.pending_resolutions().unwrap();
        assert_eq!(pending.len(), 1, "exactly one question");
        assert_eq!(pending[0]["conflict"], true);
        let outcomes: std::collections::BTreeSet<&str> = pending[0]["sides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["outcome"].as_str().unwrap())
            .collect();
        assert_eq!(outcomes, ["both_valid", "supersedes"].into());
    }
    let stores: Vec<&Store> = engines.iter().map(|e| e.store().as_ref()).collect();
    assert!(synced(stores[0]) == synced(stores[1]) && synced(stores[1]) == synced(stores[2]));

    let question = &engines[2].pending_resolutions().unwrap()[0];
    let side = side_saying(question, "outcome", "both_valid");
    let first = question["key_a"].as_str().unwrap();
    let second = question["key_b"].as_str().unwrap();
    engines[2]
        .settle_conflict("resolution", first, Some(second), side, None, "panel")
        .unwrap();
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert!(engine.pending_resolutions().unwrap().is_empty());
        assert!(engine.telepathy_conflicts().unwrap().is_empty());
        let row = engine.store().get(y).unwrap().unwrap();
        assert!(
            row.get("valid_to").is_none_or(String::is_empty),
            "B's end taken back"
        );
        assert_eq!(trust_of(&row), "accepted");
    }
    let expected = synced(stores[0]);
    for store in &stores[1..] {
        let got = synced(store);
        assert!(got == expected, "{}", differences(&expected, &got));
    }

    // Seen, then changed: it applies, with no question.
    resolve(&engines[1], "false_positive", None);
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert!(engine.pending_resolutions().unwrap().is_empty());
        let links = engine.store().get(x).unwrap().unwrap()["contradictions"].clone();
        assert!(links.contains("false_positive"), "{links}");
    }
}

fn skill_fields(body: &str) -> Fields {
    fields(&[
        ("name", "rust-ric"),
        ("description", "how we write rust"),
        ("domain", "rust"),
        ("user", "ric"),
        ("generated", "true"),
        ("body", body),
    ])
}

fn body_here(engine: &Engine, key: &str) -> Option<String> {
    engine
        .store()
        .get(key)
        .unwrap()
        .and_then(|row| row.get("body").cloned())
}

/// The accepted body travels. Two accepted apart ask a person, showing both;
/// one nobody accepted (an agent's write under `HUMAN_APPROVAL=agent`)
/// writes nothing elsewhere until a person there accepts it, and a compile
/// there writes nothing either.
#[test]
fn an_accepted_skill_travels_and_nothing_is_written_without_a_person() {
    let (_cloud, engines, relays) = three();
    let key = "mem:skill:gen:rust-ric";
    {
        let _person = enter(Actor::Panel, "");
        engines[0]
            .store()
            .set_fields(key, &skill_fields("body one"))
            .unwrap();
    }
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(body_here(engine, key).as_deref(), Some("body one"));
        assert!(engine.telepathy_conflicts().unwrap().is_empty());
    }

    {
        let _person = enter(Actor::Panel, "");
        engines[0]
            .store()
            .set_fields(key, &skill_fields("body two"))
            .unwrap();
        engines[1]
            .store()
            .set_fields(key, &skill_fields("body three"))
            .unwrap();
    }
    settle_engines(&engines, &relays);
    let held = body_here(&engines[0], key);
    for engine in &engines {
        assert_eq!(body_here(engine, key), held, "one body stands meanwhile");
        let conflicts = conflicts_of(engine, "skill");
        assert_eq!(conflicts.len(), 1);
        let bodies: std::collections::BTreeSet<&str> = conflicts[0]["sides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["body"].as_str().unwrap())
            .collect();
        assert_eq!(bodies, ["body three", "body two"].into());
    }
    let conflict = &conflicts_of(&engines[1], "skill")[0];
    let side = side_saying(conflict, "body", "body two");
    {
        let _person = enter(Actor::Panel, "");
        engines[1]
            .settle_conflict("skill", key, None, side, None, "panel")
            .unwrap();
    }
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(body_here(engine, key).as_deref(), Some("body two"));
        assert!(engine.telepathy_conflicts().unwrap().is_empty());
    }

    // An agent writes one with nobody asked: it stays on A until a person
    // elsewhere accepts it.
    {
        let _agent = enter(Actor::Mcp, "agent");
        engines[0]
            .store()
            .set_fields(key, &skill_fields("body four"))
            .unwrap();
    }
    settle_engines(&engines, &relays);
    assert_eq!(body_here(&engines[0], key).as_deref(), Some("body four"));
    assert_eq!(body_here(&engines[1], key).as_deref(), Some("body two"));
    let waiting = conflicts_of(&engines[1], "skill");
    assert_eq!(waiting.len(), 1, "it waits for B's person");
    let compiled = engines[1]
        .compile_skill("rust", "write", 2, true, None, None)
        .unwrap();
    assert_ne!(compiled["status"], "written", "{compiled}");
    assert_eq!(body_here(&engines[1], key).as_deref(), Some("body two"));
    let side = side_saying(&waiting[0], "body", "body four");
    {
        let _person = enter(Actor::Panel, "");
        engines[1]
            .settle_conflict("skill", key, None, side, None, "panel")
            .unwrap();
    }
    settle_engines(&engines, &relays);
    for engine in &engines {
        assert_eq!(body_here(engine, key).as_deref(), Some("body four"));
        assert!(engine.telepathy_conflicts().unwrap().is_empty());
    }
}

/// Two machines log a dead end against one memory at once: both are kept,
/// on both, in one order.
#[test]
fn dead_ends_logged_on_two_machines_at_once_are_both_kept() {
    let (_cloud, engines, relays) = three();
    let key = "mem:episodic:01DEADENDS";
    engines[0]
        .store()
        .set_fields(key, &fields(&[("content", "picking a queue")]))
        .unwrap();
    settle_engines(&engines, &relays);
    engines[0]
        .log_abandoned(key, "rabbitmq", "library", "too heavy for one box")
        .unwrap();
    engines[1]
        .log_abandoned(key, "kafka", "library", "needs a cluster")
        .unwrap();
    settle_engines(&engines, &relays);
    let names = |engine: &Engine| -> std::collections::BTreeSet<String> {
        let row = engine.store().get(key).unwrap().unwrap();
        serde_json::from_str::<Vec<serde_json::Value>>(&row["abandoned_approaches"])
            .unwrap()
            .iter()
            .map(|x| x["name"].as_str().unwrap().to_owned())
            .collect()
    };
    for engine in &engines {
        assert_eq!(
            names(engine),
            ["kafka".to_owned(), "rabbitmq".to_owned()].into()
        );
    }
    let texts: std::collections::BTreeSet<String> = engines
        .iter()
        .map(|e| e.store().get(key).unwrap().unwrap()["abandoned_approaches"].clone())
        .collect();
    assert_eq!(texts.len(), 1, "one order everywhere");
}

/// A phase 1 or 2 machine's batch (version 1, no registers) still applies.
#[test]
fn a_batch_from_a_phase_2_machine_still_applies() {
    let cloud = Cloud::default();
    let b = machine("inst_b");
    let plaintext = serde_json::json!({"v": 1, "model": MODEL, "records": [{
        "kind": "memory", "key": "mem:episodic:01OLD",
        "stamps": {"content": "1796000000000-0000-inst_a"},
        "fields": {"content": "from an older machine"},
    }]});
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
    me(&b, &cloud.relay("inst_b"))
        .pull(GROUP, 0, &BTreeMap::new())
        .unwrap();
    assert_eq!(
        b.get("mem:episodic:01OLD").unwrap().unwrap()["content"],
        "from an older machine"
    );
}

// -- phase 4: project state, the reading list, who fetches it ---------------

/// `update_project_state` on two machines, neither having heard of the
/// other's: both are kept, and every machine's briefing and
/// `get_project_context` show them together, newest first, each labelled
/// with its machine. `current_state` itself is still the latest of the two.
#[test]
fn project_state_from_two_machines_is_kept_and_shown_together() {
    let (_cloud, engines, relays) = three();
    engines[0]
        .set_project_context("demo", "A demo", "rust", "ship it", "starting", None, None)
        .unwrap();
    settle_engines(&engines, &relays);
    engines[0]
        .update_project_state("demo", "the laptop got halfway", None)
        .unwrap();
    std::thread::sleep(Duration::from_millis(5));
    engines[1]
        .update_project_state("demo", "the desktop fixed the build", Some("a note"))
        .unwrap();
    settle_engines(&engines, &relays);

    for (i, engine) in engines.iter().enumerate() {
        let context = engine.get_project_context("demo").unwrap();
        assert_eq!(
            context["current_state"], "the desktop fixed the build",
            "{i}"
        );
        let states = context["machine_states"].as_array().unwrap();
        assert_eq!(states.len(), 2, "{i}: {context}");
        assert_eq!(states[0]["machine"], "inst_b-laptop");
        assert_eq!(states[0]["current_state"], "the desktop fixed the build");
        assert_eq!(states[0]["notes"], "a note");
        assert_eq!(states[1]["machine"], "inst_a-laptop");
        assert_eq!(states[1]["current_state"], "the laptop got halfway");
        assert!(states[1].get("notes").is_none());
        // Each machine knows which of them is its own.
        let own = states
            .iter()
            .position(|s| s["this_machine"] == true)
            .map(|n| states[n]["machine"].clone());
        let expected = match i {
            0 => Some(serde_json::json!("inst_a-laptop")),
            1 => Some(serde_json::json!("inst_b-laptop")),
            _ => None,
        };
        assert_eq!(own, expected, "{i}");

        let briefing = engine.briefing(Some("demo"), false).unwrap();
        assert_eq!(
            briefing["project_context"]["machine_states"], context["machine_states"],
            "{i}"
        );
    }

    // The same machine again replaces its own, and nobody else's.
    engines[0]
        .update_project_state("demo", "the laptop finished", None)
        .unwrap();
    settle_engines(&engines, &relays);
    let states = engines[2].get_project_context("demo").unwrap()["machine_states"].clone();
    assert_eq!(states.as_array().unwrap().len(), 2);
    assert_eq!(states[0]["current_state"], "the laptop finished");
    assert_eq!(states[1]["current_state"], "the desktop fixed the build");
}

/// One machine's state alone is the 6.x result: nothing is added until a
/// second machine has given one.
#[test]
fn one_machines_project_state_adds_nothing_to_the_result() {
    let (_cloud, engines, relays) = three();
    engines[0]
        .set_project_context("demo", "A demo", "rust", "ship it", "starting", None, None)
        .unwrap();
    engines[0]
        .update_project_state("demo", "halfway", None)
        .unwrap();
    settle_engines(&engines, &relays);
    for engine in &engines {
        let context = engine.get_project_context("demo").unwrap();
        assert!(context.get("machine_states").is_none(), "{context}");
        let briefing = engine.briefing(Some("demo"), false).unwrap();
        assert!(briefing["project_context"].get("machine_states").is_none());
    }
}

/// A store that hasn't joined keeps 6.x's results byte for byte: what
/// `update_project_state`, `get_project_context` and the briefing return,
/// and what the project's row holds.
#[test]
fn an_unjoined_store_keeps_6x_project_results_byte_for_byte() {
    let engine = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        omnimem_engine::EngineConfig::default(),
    );
    engine
        .set_project_context("demo", "A demo", "rust", "ship it", "starting", None, None)
        .unwrap();
    let updated = engine
        .update_project_state("demo", "halfway", Some("a note"))
        .unwrap();
    assert_eq!(updated.to_string(), r#"{"project_name":"demo"}"#);

    let context = engine.get_project_context("demo").unwrap();
    let at = context["updated_at"].as_str().unwrap().to_owned();
    assert_eq!(
        context.to_string(),
        format!(
            r#"{{"status":"found","project_name":"demo","description":"A demo","stack":"rust","goals":"ship it","current_state":"halfway","notes":"a note","state":"active","updated_at":"{at}"}}"#
        )
    );
    let briefing = engine.briefing(Some("demo"), false).unwrap();
    assert_eq!(
        briefing["project_context"].to_string(),
        format!(r#"{{"name":"demo","current_state":"A demo","updated_at":"{at}"}}"#)
    );
    let row = engine
        .store()
        .get(&omnimem_core::project_context_key("demo"))
        .unwrap()
        .unwrap();
    assert!(!row.contains_key("machine_states"));
}

/// A scratch folder for a machine's `feeds.yml`.
fn feeds_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omnimem-telepathy-feeds-{label}-{}",
        ulid::Ulid::generate()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_list(path: &Path, feeds: &[serde_json::Value]) {
    let feeds: Vec<omnimem_engine::feeds_file::Feed> = feeds
        .iter()
        .map(|f| f.as_object().unwrap().clone())
        .collect();
    omnimem_engine::feeds_file::save(path, &feeds).unwrap();
}

/// The reading list in a `feeds.yml`: URL to name.
fn list_in(path: &Path) -> BTreeMap<String, String> {
    omnimem_engine::feeds_file::load(path)
        .unwrap()
        .into_iter()
        .map(|f| {
            (
                f["url"].as_str().unwrap().to_owned(),
                f.get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect()
}

/// A machine with a `feeds.yml`, and whether it fetches.
fn with_feeds<'a>(
    store: &'a Store,
    relay: &'a FakeRelay,
    path: &Path,
    fetches: bool,
) -> Telepath<'a> {
    Telepath {
        feeds: Some(path.to_path_buf()),
        fetches_feeds: fetches,
        ..me(store, relay)
    }
}

/// Three machines' reading lists become one: a feed added on any of them
/// reaches the others' `feeds.yml`, a feed renamed on one is renamed
/// everywhere, and a feed taken off on one goes everywhere, and doesn't
/// come back from a machine that hadn't heard. A fourth, joining later, is
/// given the same list. The relay never holds a URL or a name.
#[test]
fn the_reading_list_converges_across_machines_a_removal_included() {
    let cloud = Cloud::default();
    let ids = ["inst_a", "inst_b", "inst_c"];
    let stores: Vec<Store> = ids.iter().map(|id| machine(id)).collect();
    let relays: Vec<FakeRelay> = ids.iter().map(|id| cloud.relay(id)).collect();
    let dirs: Vec<PathBuf> = ids.iter().map(|id| feeds_dir(id)).collect();
    let paths: Vec<PathBuf> = dirs.iter().map(|d| d.join("feeds.yml")).collect();
    let settle = || {
        for _ in 0..3 {
            for i in 0..3 {
                with_feeds(&stores[i], &relays[i], &paths[i], i == 0)
                    .turn(0)
                    .unwrap();
            }
        }
    };
    let feed = |host: &str, name: &str| serde_json::json!({"url": format!("https://{host}.example/rss"), "name": name});
    write_list(&paths[0], &[feed("alpha", "Alpha"), feed("beta", "Beta")]);
    write_list(&paths[1], &[feed("gamma", "Gamma")]);
    settle();
    let all = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(h, n)| (format!("https://{h}.example/rss"), (*n).to_owned()))
            .collect()
    };
    for path in &paths {
        assert_eq!(
            list_in(path),
            all(&[("alpha", "Alpha"), ("beta", "Beta"), ("gamma", "Gamma")])
        );
    }

    // B renames alpha while C takes beta off, neither having heard.
    write_list(
        &paths[1],
        &[
            feed("alpha", "Alpha, renamed"),
            feed("beta", "Beta"),
            feed("gamma", "Gamma"),
        ],
    );
    write_list(&paths[2], &[feed("alpha", "Alpha"), feed("gamma", "Gamma")]);
    // A was away for both, and pushes nothing of beta's when it comes back.
    settle();
    let expected = all(&[("alpha", "Alpha, renamed"), ("gamma", "Gamma")]);
    for (i, path) in paths.iter().enumerate() {
        assert_eq!(list_in(path), expected, "machine {i}");
    }
    let held = synced(&stores[0]);
    for store in &stores[1..] {
        assert_eq!(synced(store).2, held.2);
    }

    // A feed another version couldn't send stays in its own file, as it is.
    let mut with_local = omnimem_engine::feeds_file::load(&paths[0]).unwrap();
    with_local.push(
        serde_json::json!({"url": "ftp://local.example/rss", "name": "Only here"})
            .as_object()
            .unwrap()
            .clone(),
    );
    omnimem_engine::feeds_file::save(&paths[0], &with_local).unwrap();
    settle();
    assert!(list_in(&paths[0]).contains_key("ftp://local.example/rss"));
    assert!(!list_in(&paths[1]).contains_key("ftp://local.example/rss"));

    // A fourth machine, with a list of its own, takes the group's and adds
    // its own to it.
    let d = machine("inst_d");
    let rd = cloud.relay("inst_d");
    let dir_d = feeds_dir("inst_d");
    let path_d = dir_d.join("feeds.yml");
    write_list(&path_d, &[feed("delta", "Delta")]);
    with_feeds(&d, &rd, &path_d, false).turn(0).unwrap();
    with_feeds(&d, &rd, &path_d, false).turn(0).unwrap();
    settle();
    let with_delta = all(&[
        ("alpha", "Alpha, renamed"),
        ("delta", "Delta"),
        ("gamma", "Gamma"),
    ]);
    assert_eq!(list_in(&path_d), with_delta);
    assert_eq!(list_in(&paths[1]), with_delta);

    let stored = cloud.stored();
    for word in ["alpha.example", "Gamma", "Delta", "renamed"] {
        assert!(
            !stored.windows(word.len()).any(|w| w == word.as_bytes()),
            "the relay holds {word:?}"
        );
    }
    for dir in dirs.iter().chain([&dir_d]) {
        std::fs::remove_dir_all(dir).ok();
    }
}

/// Whether the RSS scheduler fetches: a machine that hasn't joined always
/// does, as before, whatever `TELEPATHY_FEEDS` says; a joined one only with
/// `TELEPATHY_FEEDS=true`, unless the relay said its group is off or that
/// it is in none.
#[test]
fn only_the_fetching_machine_fetches_while_joined() {
    let on = Status {
        on: true,
        group_id: Some(GROUP.to_owned()),
        ..Status::default()
    };
    let off = Status {
        on: false,
        ..on.clone()
    };
    let no_group = Status {
        group_id: None,
        ..on.clone()
    };
    for (fetches, joined, status, may) in [
        (false, false, None, true),
        (true, false, None, true),
        (false, false, Some(&on), true),
        (false, true, Some(&on), false),
        (true, true, Some(&on), true),
        (false, true, None, false),
        (false, true, Some(&off), true),
        (false, true, Some(&no_group), true),
    ] {
        assert_eq!(
            feeds::may_fetch_with(fetches, joined, status),
            may,
            "fetches {fetches}, joined {joined}, {status:?}"
        );
    }
    // A data folder with nothing in it: never joined, so it fetches.
    let dir = feeds_dir("unjoined");
    let store = Store::open_in_memory().unwrap();
    assert!(feeds::may_fetch(&dir, &store));
    std::fs::remove_dir_all(&dir).ok();
}

/// A group with a reading list and nobody fetching it says so, on every
/// machine, until one machine is set to fetch, which they all then name.
#[test]
fn a_group_where_no_machine_fetches_says_so() {
    let cloud = Cloud::default();
    let (a, b) = (machine("inst_a"), machine("inst_b"));
    let (ra, rb) = (cloud.relay("inst_a"), cloud.relay("inst_b"));
    let (dir_a, dir_b) = (feeds_dir("a"), feeds_dir("b"));
    let (path_a, path_b) = (dir_a.join("feeds.yml"), dir_b.join("feeds.yml"));
    write_list(
        &path_a,
        &[serde_json::json!({"url": "https://news.example/rss", "name": "News"})],
    );
    let round = |b_fetches: bool| {
        for _ in 0..2 {
            with_feeds(&a, &ra, &path_a, false).turn(0).unwrap();
            with_feeds(&b, &rb, &path_b, b_fetches).turn(0).unwrap();
        }
    };
    round(false);
    for store in [&a, &b] {
        let fetching = feeds::fetching(store);
        assert!(fetching.nobody(), "{fetching:?}");
        assert_eq!(fetching.words(), feeds::NOBODY);
    }

    round(true);
    let seen_from_a = feeds::fetching(&a);
    assert!(!seen_from_a.nobody());
    assert_eq!(seen_from_a.others, ["inst_b-laptop"]);
    assert_eq!(
        seen_from_a.words(),
        "inst_b-laptop fetches the group's feeds."
    );

    // An empty reading list needs nobody to fetch it.
    let empty = feeds::Fetching::default();
    assert!(!empty.nobody());
    std::fs::remove_dir_all(&dir_a).ok();
    std::fs::remove_dir_all(&dir_b).ok();
}

// -- phase 4: the panel's Telepathy page, as the app answers it -------------

/// A data folder enrolled with a control plane nobody answers at, so
/// joining goes ahead without checking the group's model, as a machine that
/// can't reach OmniMem Cloud does.
fn enrolled_folder(label: &str) -> PathBuf {
    let dir = feeds_dir(label);
    std::fs::create_dir_all(dir.join("cloud")).unwrap();
    std::fs::write(
        crate::cloud::enrolment_path(&dir),
        r#"{"url": "http://127.0.0.1:9", "instance_id": "inst_panel", "enrolled_at": 0, "key": "none"}"#,
    )
    .unwrap();
    dir
}

fn unjoined_engine() -> Arc<Engine> {
    Arc::new(Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Flat),
        omnimem_engine::EngineConfig::default(),
    ))
}

fn panel_rows(engine: &Engine, action: &str) -> Vec<omnimem_store::AuditRow> {
    engine
        .store()
        .audit_entries(&AuditQuery {
            action: Some(action.into()),
            ..AuditQuery::default()
        })
        .unwrap()
}

/// The panel joins (the first machine, which makes the key and shows its
/// code once), refuses to join twice, and leaves; each is audited as the
/// panel's, with no code in the log, and leaving keeps every memory.
#[test]
fn the_panel_joins_and_leaves_as_a_person_and_leaving_keeps_every_memory() {
    use omnimem_settings::Telepathy as _;
    let dir = enrolled_folder("panel");
    let engine = unjoined_engine();
    engine
        .store()
        .set_fields("mem:episodic:01MINE", &fields(&[("content", "my own")]))
        .unwrap();
    let panel = ForPanel::new(engine.clone(), dir.clone());
    let _person = omnimem_store::enter(omnimem_store::Actor::Panel, "");

    let before = panel.status().unwrap();
    assert!(before.enrolled && !before.hosted && !before.has_key);
    assert!(before.joined.is_none());

    let joined = panel.join(None, false).unwrap();
    let code = joined
        .recovery_code
        .clone()
        .expect("the first machine's key");
    assert_eq!(joined.queued, 1);
    assert!(joined.said.contains("Joined telepathy"), "{}", joined.said);
    assert!(joined.said.contains("Couldn't check"), "{}", joined.said);
    let now = panel.status().unwrap();
    let mine = now.joined.unwrap();
    assert_eq!(mine.instance_id, "inst_panel");
    assert!(!mine.sync_key_only);
    assert!(panel.join(None, false).unwrap_err().contains("already"));

    let rows = panel_rows(&engine, "telepathy_join");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor, "panel");
    assert_eq!(rows[0].to["sync_key_only"], false);

    assert!(panel.leave().unwrap());
    assert!(
        !panel.leave().unwrap(),
        "leaving twice says it hadn't joined"
    );
    assert_eq!(
        engine.store().get("mem:episodic:01MINE").unwrap().unwrap()["content"],
        "my own"
    );
    assert!(engine.store().telepathy_state().unwrap().is_none());
    let rows = panel_rows(&engine, "telepathy_leave");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor, "panel");
    for row in engine
        .store()
        .audit_entries(&AuditQuery::default())
        .unwrap()
    {
        let said = format!("{} {}", row.from, row.to);
        for part in code.split('-') {
            assert!(!said.contains(part), "the log holds the code: {said}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A recovery code or a pairing code that isn't one is answered in fixed
/// words that repeat none of it, before anything is asked of the cloud.
#[test]
fn a_wrong_code_is_answered_without_repeating_it() {
    use omnimem_settings::Telepathy as _;
    let dir = enrolled_folder("wrong");
    let panel = ForPanel::new(unjoined_engine(), dir.clone());
    let real = crate::cloud_backup::BackupKey::from_secret([3; 32]).code();
    // One letter changed: the right shape, and the checksum catches it.
    let mut typo = real.clone();
    let last = typo.pop().unwrap();
    typo.push(if last == 'A' { 'B' } else { 'A' });
    for (wrong, sync) in [
        ("QZQZ-WXWX", false),
        ("QQQQ-RRRR-SSSS", true),
        (typo.as_str(), false),
    ] {
        let said = panel.join(Some(wrong), sync).unwrap_err();
        assert!(said.contains("isn't a recovery code"), "{said}");
        for part in wrong.split(['-', ' ']).filter(|p| p.len() > 2) {
            assert!(!said.contains(part), "{said}");
        }
    }
    let said = panel.join_by_pairing("12-QQQQ", false).unwrap_err();
    assert!(said.contains("isn't a pairing code"), "{said}");
    assert!(!said.contains("QQQQ"), "{said}");
    assert!(panel.status().unwrap().joined.is_none());
    assert!(crate::cloud_backup::key(&dir).unwrap().is_none());
    std::fs::remove_dir_all(&dir).ok();
}

/// Joined with the recovery code and only the sync key, a machine keeps the
/// key telepathy uses and no backup key, so it opens no backup, and can only
/// pass that key on.
#[test]
fn joining_with_only_the_sync_key_keeps_no_backup_key() {
    use omnimem_settings::Telepathy as _;
    let dir = enrolled_folder("synconly");
    let panel = ForPanel::new(unjoined_engine(), dir.clone());
    let backup = crate::cloud_backup::BackupKey::from_secret([5; 32]);
    let joined = panel.join(Some(&backup.code()), true).unwrap();
    assert!(joined.recovery_code.is_none());
    assert!(crate::cloud_backup::key(&dir).unwrap().is_none());
    assert_eq!(sync_key(&dir).unwrap(), Some(SyncKey::from_backup(&backup)));
    assert!(panel.status().unwrap().joined.unwrap().sync_key_only);
    assert!(matches!(gift(&dir, false).unwrap(), Gift::SyncKey(_)));
    // Without the code there's no way to keep only the sync key.
    let other = enrolled_folder("synconly2");
    let panel = ForPanel::new(unjoined_engine(), other.clone());
    assert!(
        panel
            .join(None, true)
            .unwrap_err()
            .contains("give the recovery code")
    );
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&other).ok();
}

// -- a sync a person asks for -----------------------------------------------

/// Sync now says how many changes went each way, and a group that is off is
/// a problem to the person who asked, where the loop only waits.
#[test]
fn a_sync_now_counts_what_it_sent_and_read() {
    let cloud = Cloud::default();
    let a = machine("inst_a");
    let b = machine("inst_b");
    a.set_fields("mem:episodic:01A", &fields(&[("content", "one")]))
        .unwrap();
    a.set_fields("mem:episodic:01B", &fields(&[("content", "two")]))
        .unwrap();
    let moved = me(&a, &cloud.relay("inst_a")).sync_now().unwrap();
    assert_eq!((moved.sent, moved.read, moved.more), (2, 0, false));

    b.set_fields("mem:episodic:01C", &fields(&[("content", "three")]))
        .unwrap();
    let moved = me(&b, &cloud.relay("inst_b")).sync_now().unwrap();
    assert_eq!((moved.sent, moved.read), (1, 2));
    assert_eq!(
        b.get("mem:episodic:01A").unwrap().unwrap()["content"],
        "one"
    );
    // Nothing new: nothing moved, and that is an answer too.
    let moved = me(&b, &cloud.relay("inst_b")).sync_now().unwrap();
    assert_eq!((moved.sent, moved.read), (0, 0));

    cloud.0.lock().unwrap().off = true;
    let problem = me(&a, &cloud.relay("inst_a")).sync_now().unwrap_err();
    assert!(
        why(&problem).contains("telepathy is off for this machine's group"),
        "{problem:#}"
    );
    assert!(a.get("mem:episodic:01C").unwrap().is_none());
}

/// A stand-in for the loop: takes requests to sync as `run` does, against
/// the in-process relay, until `stop`.
fn serve_syncs(store: &Store, dir: &Path, relay: &FakeRelay, stop: &AtomicBool) {
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        serve_sync(store, dir, || me(store, relay).sync_now());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The panel's Sync now (and the command, which calls the same function)
/// asks the loop, which does it and says what moved; the page shows it
/// after.
#[test]
fn a_sync_asked_for_is_done_by_the_loop_and_says_what_moved() {
    use omnimem_settings::Telepathy as _;
    let dir = enrolled_folder("syncnow");
    let engine = unjoined_engine();
    let panel = ForPanel::new(engine.clone(), dir.clone());
    panel.join(None, false).unwrap();
    assert!(panel.status().unwrap().last_sync.is_none());
    let store = engine.store();
    store
        .set_fields("mem:episodic:01MINE", &fields(&[("content", "my own")]))
        .unwrap();
    // Another machine's change is waiting at the relay.
    let cloud = Cloud::default();
    let other = machine("inst_b");
    other
        .set_fields("mem:episodic:01THEIRS", &fields(&[("content", "theirs")]))
        .unwrap();
    sync(&other, &cloud.relay("inst_b"));

    let relay = cloud.relay("inst_panel");
    let stop = AtomicBool::new(false);
    let done = std::thread::scope(|scope| {
        scope.spawn(|| serve_syncs(store, &dir, &relay, &stop));
        let done = panel.sync_now();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        done
    })
    .unwrap();
    assert_eq!((done.sent, done.read, &done.problem), (1, 1, &None));
    assert_eq!(
        done.said,
        "Synced. Sent 1 change and read 1 from your other machines."
    );
    assert_eq!(
        store.get("mem:episodic:01THEIRS").unwrap().unwrap()["content"],
        "theirs"
    );
    assert!(!sync_request_path(&dir).exists());
    assert_eq!(panel.status().unwrap().last_sync, Some(done));

    // Leaving forgets how the last one went.
    panel.leave().unwrap();
    assert!(synced_now(store).is_none());
    std::fs::remove_dir_all(&dir).ok();
}

/// A sync that was tried and couldn't is told to whoever asked in words,
/// and is the answer, not an error of the asking.
#[test]
fn a_sync_that_couldnt_says_why() {
    use omnimem_settings::Telepathy as _;
    let dir = enrolled_folder("syncoff");
    let engine = unjoined_engine();
    let panel = ForPanel::new(engine.clone(), dir.clone());
    panel.join(None, false).unwrap();
    let store = engine.store();
    let stop = AtomicBool::new(false);
    let done = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                serve_sync(store, &dir, || Err(refused(402)));
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let done = panel.sync_now();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        done
    })
    .unwrap();
    assert_eq!(
        done.problem.as_deref(),
        Some("telepathy is off for this group in OmniMem Cloud")
    );
    assert_eq!(
        done.said,
        "Telepathy couldn't sync: telepathy is off for this group in OmniMem Cloud."
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Asking never syncs by itself: with no OmniMem running it says so and
/// takes its request back, an older sync's result isn't taken for this
/// one's, and a machine that isn't enrolled or hasn't joined is told before
/// anything is asked.
#[test]
fn asking_for_a_sync_with_nothing_running_says_so() {
    use omnimem_settings::Telepathy as _;
    let short = Duration::from_millis(300);
    let dir = enrolled_folder("syncnobody");
    let engine = unjoined_engine();
    let store = engine.store();
    let problem = request_sync_within(&dir, store, short, short).unwrap_err();
    assert_eq!(problem.to_string(), NOT_JOINED);
    assert!(!sync_request_path(&dir).exists());

    ForPanel::new(engine.clone(), dir.clone())
        .join(None, false)
        .unwrap();
    // A sync from before, which this asking must not take for its own.
    std::fs::write(sync_request_path(&dir), b"sync").unwrap();
    assert_eq!(serve_sync(store, &dir, || Ok(Moved::default())), Some(true));
    assert!(synced_now(store).is_some());
    std::thread::sleep(Duration::from_millis(5));

    let problem = request_sync_within(&dir, store, short, short).unwrap_err();
    assert!(
        problem.to_string().contains("OmniMem has to be running"),
        "{problem:#}"
    );
    assert!(!sync_request_path(&dir).exists());
    // Nothing asked, nothing taken.
    assert_eq!(serve_sync(store, &dir, || unreachable!()), None);

    let nowhere = feeds_dir("syncnowhere");
    let problem = request_sync_within(&nowhere, store, short, short).unwrap_err();
    assert_eq!(problem.to_string(), NOT_ENROLLED);
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&nowhere).ok();
}
