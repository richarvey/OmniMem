//! Telepathy against an in-process relay that keeps the contract's
//! semantics: one ordered log per group, `seq` from 1, a machine's own
//! batches left out of its pulls while `head` moves past them, the group's
//! key fixed by the first push, and 402, 409 and 413 where the relay sends
//! them. Phase 2's too: a snapshot due, leased to one machine at a time,
//! compacting the log and answering 410 below its floor, and pairing's
//! mailbox.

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
/// forget, or a topic suppressed or let go. Every word it writes goes in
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
    match dice.below(10) {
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
        _ => return false,
    }
    true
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
        assert_eq!(synced(store), expected, "seed {seed}, machine {i}");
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
