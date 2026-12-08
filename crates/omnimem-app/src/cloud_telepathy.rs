//! Telepathy: one person's OmniMems kept in step through OmniMem Cloud's
//! relay, which carries what they send each other sealed and can read none
//! of it. Every machine keeps its own store, so hooks stay local; all the
//! merging happens here, on the machines (`docs/telepathy-spec.md`).
//!
//! It runs only when all three hold:
//!
//! 1. the machine is enrolled (`cloud/instance.json`);
//! 2. it has joined (`cloud/telepathy.json`, written by `omnimem telepathy
//!    join` and deleted by `leave`);
//! 3. the relay's answer to each ask says its group has telepathy `on`.
//!
//! Before it joins, the store records nothing for it and the thread here
//! does no more than look for the file once a minute.
//!
//! What keeps the relay blind:
//!
//! - **The sync key is derived here** from the backup key, which never
//!   leaves the machine: `HKDF-SHA256(salt "omnimem-telepathy-v1", ikm = the
//!   backup key, info "sync")`. The relay is told `key_id`, a hash, and
//!   nothing else about it.
//! - **A batch is sealed** with ChaCha20-Poly1305 under that key, a fresh
//!   nonce each time, over the group, the sending machine and the batch's
//!   own id, so a batch moved to another group, put under another machine's
//!   name or replayed as another batch doesn't open, or is applied once.
//!
//! The wire format, which `omnimem-cloud-workers` implements too:
//!
//! ```text
//! POST /v1/instances/<id>/telepathy/ask           {"key_id": "<16 hex>" | null}
//! POST /v1/instances/<id>/telepathy/batches       X-OmniMem-Key-Id, the sealed batch
//! GET  /v1/instances/<id>/telepathy/batches/<after>?wait=10
//!
//! sealed batch = version (1 byte, 1) || batch_id (26 bytes, a ULID in ASCII)
//!                || nonce (12 bytes) || ChaCha20-Poly1305(sync key, nonce, aad, plaintext)
//! aad          = "omnimem-telepathy-v1\n" || group_id || "\n" || origin || "\n" || batch_id
//! plaintext    = {"v": 1, "model": "<EMBEDDING_MODEL>", "records": [...]}
//! key_id       = hex(SHA-256("omnimem-telepathy-key-id\n" || sync key))[..16]
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::{aead, hkdf};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use omnimem_core::TextEmbedder;
use omnimem_engine::Engine;
use omnimem_store::{Pending, Store, SyncRecord};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::cloud::{Enrolment, Via, answer, enrolment, keep_private, now};
use crate::cloud_backup::BackupKey;

/// The format version, the first byte of every sealed batch.
pub const VERSION: u8 = 1;
const AAD_PREFIX: &str = "omnimem-telepathy-v1\n";
const SALT: &[u8] = b"omnimem-telepathy-v1";
const INFO: &[u8] = b"sync";
const ID_LEN: usize = 26;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const HEADER: usize = 1 + ID_LEN + NONCE_LEN;

/// A batch holds at most this many records, or this much plaintext,
/// whichever comes first.
pub const BATCH_RECORDS: usize = 64;
pub const BATCH_BYTES: usize = 256 * 1024;
/// The most the relay takes in one push.
pub const MAX_SEALED: usize = 1 << 20;
/// How long this machine asks the relay to hold a pull. The relay allows 25,
/// but a held pull also holds this machine's own changes back (one signed
/// request at a time), so 10 keeps a change's way to the others under about
/// ten seconds at worst, and a couple at best.
pub const HOLD_SECONDS: u64 = 10;
/// The most of a pull's answer that is read: 4 MiB of batches, in base64.
const PULL_LIMIT: u64 = 6 << 20;

/// Where the pull position and the relay's last word are kept, in kv
/// (`meta:telepathy:`, which backups leave out).
const POSITION_KEY: &str = "meta:telepathy:position";
const STATUS_KEY: &str = "meta:telepathy:status";

// -- the key ----------------------------------------------------------------

/// The key batches are sealed with. Never printed, logged or sent: `Debug`
/// gives its id.
#[derive(Clone, PartialEq, Eq)]
pub struct SyncKey([u8; 32]);

impl std::fmt::Debug for SyncKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SyncKey({})", self.id())
    }
}

impl SyncKey {
    /// Derived from the backup key, so one recovery code joins machines and
    /// recovers backups, and neither key opens what the other sealed.
    pub fn from_backup(key: &BackupKey) -> Self {
        Self::derive(key.secret())
    }

    fn derive(ikm: &[u8; 32]) -> Self {
        let mut out = [0u8; 32];
        hkdf::Salt::new(hkdf::HKDF_SHA256, SALT)
            .extract(ikm)
            .expand(&[INFO], hkdf::HKDF_SHA256)
            .and_then(|okm| okm.fill(&mut out))
            .expect("HKDF-SHA256 fills 32 bytes");
        Self(out)
    }

    /// Which key this is, for the relay: 16 hex digits of a hash.
    pub fn id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"omnimem-telepathy-key-id\n");
        hasher.update(self.0);
        hasher.finalize()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn aead(&self) -> aead::LessSafeKey {
        aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &self.0).expect("a 32-byte key"),
        )
    }
}

fn aad(group_id: &str, origin: &str, batch_id: &str) -> Vec<u8> {
    format!("{AAD_PREFIX}{group_id}\n{origin}\n{batch_id}").into_bytes()
}

fn is_batch_id(text: &str) -> bool {
    text.len() == ID_LEN && ulid::Ulid::from_string(text).is_ok_and(|u| u.to_string() == text)
}

/// Seal a batch's plaintext as `origin`, in `group_id`, under a new id.
pub fn seal(
    key: &SyncKey,
    group_id: &str,
    origin: &str,
    plaintext: &[u8],
) -> Result<(String, Vec<u8>)> {
    let batch_id = ulid::Ulid::generate().to_string();
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow!("could not make a nonce"))?;
    let sealed = seal_with(key, group_id, origin, &batch_id, nonce, plaintext)?;
    Ok((batch_id, sealed))
}

fn seal_with(
    key: &SyncKey,
    group_id: &str,
    origin: &str,
    batch_id: &str,
    nonce: [u8; NONCE_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    if !is_batch_id(batch_id) {
        bail!("{batch_id:?} isn't a batch id");
    }
    let mut out = Vec::with_capacity(HEADER + plaintext.len() + TAG_LEN);
    out.push(VERSION);
    out.extend_from_slice(batch_id.as_bytes());
    out.extend_from_slice(&nonce);
    let mut body = plaintext.to_vec();
    key.aead()
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad(group_id, origin, batch_id)),
            &mut body,
        )
        .map_err(|_| anyhow!("could not seal the batch"))?;
    out.extend_from_slice(&body);
    Ok(out)
}

/// Why a batch wasn't opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unopened {
    /// A format this version doesn't know: the pull stops here.
    NewerFormat(u8),
    /// Too short to be a batch, or its id isn't one.
    Malformed,
    /// It doesn't open: another key, another group, another sender, or a
    /// changed byte.
    Refused,
}

/// Open a batch the relay says `from` sent in `group_id`. Gives its id and
/// plaintext.
pub fn open(
    key: &SyncKey,
    group_id: &str,
    from: &str,
    sealed: &[u8],
) -> Result<(String, Vec<u8>), Unopened> {
    let Some(&version) = sealed.first() else {
        return Err(Unopened::Malformed);
    };
    if version != VERSION {
        return Err(Unopened::NewerFormat(version));
    }
    if sealed.len() < HEADER + TAG_LEN {
        return Err(Unopened::Malformed);
    }
    let batch_id = std::str::from_utf8(&sealed[1..=ID_LEN])
        .ok()
        .filter(|id| is_batch_id(id))
        .ok_or(Unopened::Malformed)?
        .to_owned();
    let nonce: [u8; NONCE_LEN] = sealed[1 + ID_LEN..HEADER].try_into().expect("12 bytes");
    let mut body = sealed[HEADER..].to_vec();
    let plain = key
        .aead()
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad(group_id, from, &batch_id)),
            &mut body,
        )
        .map_err(|_| Unopened::Refused)?;
    Ok((batch_id, plain.to_vec()))
}

// -- the relay ----------------------------------------------------------------

/// A machine in the group, as the relay lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub instance_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub pushed_at: Option<u64>,
    #[serde(default)]
    pub pulled_at: Option<u64>,
}

/// The relay's answer to an ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub on: bool,
    pub group_id: Option<String>,
    /// The group's key: the first one any machine pushed with.
    pub key_id: Option<String>,
    pub head: u64,
    pub floor: u64,
    pub machines: Vec<Machine>,
    pub again: Duration,
}

/// One batch a pull brought.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub seq: u64,
    pub from: String,
    pub at: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pulled {
    pub batches: Vec<Incoming>,
    /// How far this answer reaches: the next pull's `after`.
    pub head: u64,
    pub more: bool,
}

/// The relay refused a request with this status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub said: Option<String>,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.said {
            Some(said) => write!(f, "OmniMem Cloud said: {said} ({})", self.status),
            None => write!(f, "OmniMem Cloud answered {}", self.status),
        }
    }
}

impl std::error::Error for Refused {}

fn refused_status(problem: &anyhow::Error) -> Option<u16> {
    problem.downcast_ref::<Refused>().map(|r| r.status)
}

/// The relay, as this machine sees it. Behind a trait so the tests can run
/// several machines against one in-process relay.
pub trait Relay: Send + Sync {
    fn ask(&self, key_id: Option<&str>) -> Result<Asked>;
    /// The sealed batch's `seq`.
    fn push(&self, key_id: &str, sealed: &[u8]) -> Result<u64>;
    fn pull(&self, after: u64, wait: u64) -> Result<Pulled>;
}

/// The relay at OmniMem Cloud, reached with this instance's signed requests.
pub struct CloudRelay {
    pub enrolment: Enrolment,
}

/// What a request that couldn't be sent this turn (another one is being
/// answered) says. The loop tries again shortly.
#[derive(Debug)]
struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another request to OmniMem Cloud is under way")
    }
}

impl std::error::Error for Busy {}

impl CloudRelay {
    fn send(
        &self,
        via: Via,
        method: reqwest::Method,
        path: &str,
        query: &str,
        headers: &[(&str, String)],
        body: Vec<u8>,
    ) -> Result<reqwest::blocking::Response> {
        let response = crate::cloud::try_send_signed_with(
            via,
            &self.enrolment,
            method,
            path,
            query,
            headers,
            body,
        )?
        .ok_or(Busy)?;
        let status = response.status();
        if !status.is_success() {
            let said = answer(response).and_then(|body| body["error"].as_str().map(str::to_owned));
            return Err(Refused {
                status: status.as_u16(),
                said,
            }
            .into());
        }
        Ok(response)
    }

    fn base(&self) -> String {
        format!("/v1/instances/{}/telepathy", self.enrolment.instance_id)
    }
}

/// An id the relay gave: letters, digits and `_`, as instance and group ids
/// are, and nothing that could be more.
fn plain_id(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| omnimem_store::is_node(id))
        .map(str::to_owned)
}

/// The relay's answer to an ask, read whatever it holds.
pub fn read_ask(said: &serde_json::Value) -> Asked {
    let again = said["ask_again_seconds"]
        .as_u64()
        .unwrap_or(300)
        .clamp(15, 3600);
    Asked {
        on: said["on"].as_bool().unwrap_or(false),
        group_id: plain_id(&said["group_id"]),
        key_id: said["key_id"]
            .as_str()
            .filter(|k| k.len() == 16 && k.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned),
        head: said["head"].as_u64().unwrap_or(0),
        floor: said["floor"].as_u64().unwrap_or(0),
        machines: serde_json::from_value::<Vec<Machine>>(said["machines"].clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|m| omnimem_store::is_node(&m.instance_id))
            .collect(),
        again: Duration::from_secs(again),
    }
}

/// A pull's answer.
pub fn read_pull(said: &serde_json::Value) -> Result<Pulled> {
    let mut batches = Vec::new();
    for batch in said["batches"].as_array().map_or(&[][..], Vec::as_slice) {
        let data = batch["data"]
            .as_str()
            .map(|d| d.trim_end_matches('='))
            .and_then(|d| URL_SAFE_NO_PAD.decode(d).ok())
            .ok_or_else(|| anyhow!("a batch from the relay isn't base64url"))?;
        batches.push(Incoming {
            seq: batch["seq"]
                .as_u64()
                .ok_or_else(|| anyhow!("a batch from the relay has no seq"))?,
            from: plain_id(&batch["from"])
                .ok_or_else(|| anyhow!("a batch from the relay says no sender"))?,
            at: batch["at"].as_u64().unwrap_or(0),
            data,
        });
    }
    batches.sort_by_key(|b| b.seq);
    Ok(Pulled {
        head: said["head"]
            .as_u64()
            .ok_or_else(|| anyhow!("the relay's answer has no head"))?,
        more: said["more"].as_bool().unwrap_or(false),
        batches,
    })
}

impl Relay for CloudRelay {
    fn ask(&self, key_id: Option<&str>) -> Result<Asked> {
        let body = serde_json::to_vec(&serde_json::json!({ "key_id": key_id }))?;
        let response = self.send(
            Via::Control,
            reqwest::Method::POST,
            &format!("{}/ask", self.base()),
            "",
            &[("content-type", "application/json".to_owned())],
            body,
        )?;
        let said = answer(response).ok_or_else(|| anyhow!("OmniMem Cloud's answer wasn't JSON"))?;
        Ok(read_ask(&said))
    }

    fn push(&self, key_id: &str, sealed: &[u8]) -> Result<u64> {
        let response = self.send(
            Via::Control,
            reqwest::Method::POST,
            &format!("{}/batches", self.base()),
            "",
            &[
                ("x-omnimem-key-id", key_id.to_owned()),
                ("content-type", "application/octet-stream".to_owned()),
            ],
            sealed.to_vec(),
        )?;
        let said = answer(response).ok_or_else(|| anyhow!("OmniMem Cloud's answer wasn't JSON"))?;
        said["seq"]
            .as_u64()
            .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no seq"))
    }

    fn pull(&self, after: u64, wait: u64) -> Result<Pulled> {
        let wait = wait.min(HOLD_SECONDS);
        let query = if wait > 0 {
            format!("?wait={wait}")
        } else {
            String::new()
        };
        let response = self.send(
            if wait > 0 { Via::Held } else { Via::Control },
            reqwest::Method::GET,
            &format!("{}/batches/{after}", self.base()),
            &query,
            &[],
            Vec::new(),
        )?;
        let bytes = crate::cloud::body_bytes(response, PULL_LIMIT)
            .ok_or_else(|| anyhow!("the relay's answer was larger than one can be"))?;
        let said: serde_json::Value =
            serde_json::from_slice(&bytes).context("the relay's answer wasn't JSON")?;
        read_pull(&said)
    }
}

// -- joining -----------------------------------------------------------------

/// `<data folder>/cloud/telepathy.json`: this machine has joined.
pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("telepathy.json")
}

/// What joining leaves in the data folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Joined {
    pub instance_id: String,
    pub joined_at: u64,
    /// Which sync key it joined with, so a key changed since is noticed.
    pub key_id: String,
}

pub fn joined(data_dir: &Path) -> Result<Option<Joined>> {
    let path = state_path(data_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("{} isn't telepathy's", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Join: needs the enrolment and the backup key (made from `code` when this
/// machine has none). Writes `cloud/telepathy.json` and puts every memory
/// and suppressed topic that travels in the outbox. Returns the state and
/// how many it put there.
pub fn join(data_dir: &Path, store: &Store, code: Option<&str>) -> Result<(Joined, usize)> {
    let enrolled = enrolment(data_dir)?.ok_or_else(|| {
        anyhow!("this instance isn't enrolled with OmniMem Cloud: `omnimem cloud enrol` first")
    })?;
    let key = match (crate::cloud_backup::key(data_dir)?, code) {
        (Some(have), None) => have,
        (_, code) => crate::cloud_backup::setup(data_dir, code)?,
    };
    let state = Joined {
        instance_id: enrolled.instance_id.clone(),
        joined_at: now(),
        key_id: SyncKey::from_backup(&key).id(),
    };
    let seeded = store.telepathy_join(&state.instance_id)?;
    if let Err(problem) = keep_private(&state_path(data_dir), &serde_json::to_vec_pretty(&state)?) {
        let _ = store.telepathy_leave();
        return Err(problem);
    }
    Ok((state, seeded))
}

/// Leave: the state file goes, the store stops recording and its outbox is
/// emptied. Every memory stays. Says whether it had joined.
pub fn leave(data_dir: &Path, store: &Store) -> Result<bool> {
    let had_file = match std::fs::remove_file(state_path(data_dir)) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let had_store = store.telepathy_leave()?;
    let _ = store.kv_delete(POSITION_KEY);
    let _ = store.kv_delete(STATUS_KEY);
    Ok(had_file || had_store)
}

// -- one machine's side --------------------------------------------------------

/// Where this machine's pull has got to, and in which group.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub group_id: String,
    pub after: u64,
}

pub fn position(store: &Store) -> Position {
    store
        .string_get(POSITION_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn keep_position(store: &Store, position: &Position) -> Result<()> {
    store.string_set(POSITION_KEY, &serde_json::to_string(position)?, None)?;
    Ok(())
}

/// The last word from the relay, and why syncing stopped, if it did: what
/// `omnimem telepathy status` shows when the relay can't be asked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub on: bool,
    pub group_id: Option<String>,
    pub head: u64,
    pub machines: Vec<Machine>,
    /// Why this machine stopped pulling (or pushing), in words.
    pub stopped: Option<String>,
    pub at: u64,
}

pub fn status(store: &Store) -> Option<Status> {
    store
        .string_get(STATUS_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
}

fn keep_status(store: &Store, status: &Status) {
    if let Ok(text) = serde_json::to_string(status) {
        let _ = store.string_set(STATUS_KEY, &text, None);
    }
}

/// What a 409 at push means, said plainly.
pub const ANOTHER_KEY: &str = "this group was started with another recovery code: join every machine with the same one (`omnimem telepathy join --code-stdin`)";

/// A batch this machine can't apply, which stops the pull at that batch
/// until OmniMem is updated (or the model matches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped(pub String);

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Stopped {}

/// One machine taking part: its store, the relay, who it is and its key.
pub struct Telepath<'a> {
    pub store: &'a Store,
    pub relay: &'a dyn Relay,
    pub instance_id: String,
    pub key: SyncKey,
    /// This machine's `EMBEDDING_MODEL`, as `sentence-transformers/…`.
    pub model: String,
    pub embedder: Option<&'a dyn TextEmbedder>,
}

/// What a pull did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullReport {
    pub applied: usize,
    /// Batches that didn't open, or opened as nothing, and were passed over.
    pub refused: usize,
    pub head: u64,
    pub more: bool,
}

impl Telepath<'_> {
    /// Send everything in the outbox, in sealed batches, clearing each entry
    /// once the relay has it (and only if it didn't change again meanwhile).
    /// Returns how many records went.
    pub fn push(&self, group_id: &str) -> Result<usize> {
        let mut sent = 0;
        // Bounded, so a large outbox goes over several turns with pulls
        // between.
        for _ in 0..16 {
            let pending = self.store.telepathy_pending(BATCH_RECORDS * 4)?;
            if pending.is_empty() {
                break;
            }
            let batches = into_batches(&pending, &self.model);
            for (records, plaintext) in batches {
                if plaintext.is_empty() {
                    // Nothing left to say about these.
                    self.store.telepathy_sent(&records)?;
                    continue;
                }
                let (_, sealed) = seal(&self.key, group_id, &self.instance_id, &plaintext)?;
                match self.relay.push(&self.key.id(), &sealed) {
                    Ok(_) => {
                        self.store.telepathy_sent(&records)?;
                        sent += records.len();
                    }
                    Err(problem) if refused_status(&problem) == Some(413) && records.len() == 1 => {
                        warn!(
                            key = %records[0].key,
                            "telepathy: one memory is too large for the relay, so it stays on this machine"
                        );
                        self.store.telepathy_sent(&records)?;
                    }
                    Err(problem) => return Err(problem),
                }
            }
        }
        Ok(sent)
    }

    /// Pull once, waiting up to `wait` seconds when nothing is there, and
    /// apply what came. A batch this version can't apply stops the pull
    /// there with [`Stopped`]: the position stays before it.
    pub fn pull(
        &self,
        group_id: &str,
        wait: u64,
        labels: &BTreeMap<String, String>,
    ) -> Result<PullReport> {
        let mut at = position(self.store);
        if at.group_id != group_id {
            // Another group's log: start this one from its beginning.
            at = Position {
                group_id: group_id.to_owned(),
                after: 0,
            };
            keep_position(self.store, &at)?;
        }
        let pulled = self.relay.pull(at.after, wait)?;
        let mut report = PullReport {
            head: pulled.head,
            more: pulled.more,
            ..PullReport::default()
        };
        if pulled.head < at.after && pulled.batches.is_empty() {
            warn!(
                position = at.after,
                head = pulled.head,
                "telepathy: this machine's position is past the relay's log, so it starts again from the log's head"
            );
            at.after = pulled.head;
            keep_position(self.store, &at)?;
            return Ok(report);
        }
        for batch in &pulled.batches {
            if batch.seq <= at.after {
                continue;
            }
            if batch.from != self.instance_id {
                let label = labels.get(&batch.from).unwrap_or(&batch.from);
                match self.apply(group_id, batch, label)? {
                    true => report.applied += 1,
                    false => report.refused += 1,
                }
            }
            at.after = batch.seq;
            keep_position(self.store, &at)?;
        }
        if pulled.head > at.after {
            at.after = pulled.head;
            keep_position(self.store, &at)?;
        }
        Ok(report)
    }

    /// Open and apply one batch. `Ok(false)` for one that doesn't open (it
    /// is refused and passed over); [`Stopped`] for one this version can't
    /// read.
    fn apply(&self, group_id: &str, batch: &Incoming, label: &str) -> Result<bool> {
        let (batch_id, plaintext) = match open(&self.key, group_id, &batch.from, &batch.data) {
            Ok(opened) => opened,
            Err(Unopened::NewerFormat(v)) => {
                return Err(Stopped(format!(
                    "a batch from {label} is in format {v}, which this version doesn't read: update OmniMem to keep in sync"
                ))
                .into());
            }
            Err(why) => {
                warn!(seq = batch.seq, from = %batch.from, ?why, "telepathy: a batch that doesn't open was refused");
                return Ok(false);
            }
        };
        if self.store.telepathy_batch_seen(&batch_id)? {
            return Ok(true);
        }
        let records = read_plaintext(&plaintext, &self.model, label)?;
        let applied = self
            .store
            .telepathy_apply(&batch_id, label, &records, self.embedder)?;
        if applied.memories + applied.forgets + applied.topics > 0 {
            info!(
                from = %label,
                memories = applied.memories,
                forgets = applied.forgets,
                topics = applied.topics,
                "telepathy: applied changes from another machine"
            );
        }
        Ok(true)
    }

    /// One turn, as the loop takes it: ask, then push and pull while the
    /// group is on. Returns the answer to the ask, and how long to wait
    /// before asking again.
    pub fn turn(&self, wait: u64) -> Result<Asked> {
        let asked = self.relay.ask(Some(&self.key.id()))?;
        let mut status = Status {
            on: asked.on,
            group_id: asked.group_id.clone(),
            head: asked.head,
            machines: asked.machines.clone(),
            stopped: None,
            at: now(),
        };
        let result = self.turn_with(&asked, wait);
        if let Err(problem) = &result {
            status.stopped = Some(why(problem));
        }
        keep_status(self.store, &status);
        result.map(|()| asked)
    }

    fn turn_with(&self, asked: &Asked, wait: u64) -> Result<()> {
        let Some(group_id) = asked.group_id.as_deref().filter(|_| asked.on) else {
            return Ok(());
        };
        if asked
            .key_id
            .as_deref()
            .is_some_and(|theirs| theirs != self.key.id())
        {
            bail!(Refused {
                status: 409,
                said: None
            });
        }
        self.push(group_id)?;
        let labels: BTreeMap<String, String> = asked
            .machines
            .iter()
            .map(|m| {
                (
                    m.instance_id.clone(),
                    m.label.clone().unwrap_or_else(|| m.instance_id.clone()),
                )
            })
            .collect();
        // Hold the pull only when there is nothing of this machine's waiting.
        let outbox = self
            .store
            .telepathy_state()?
            .map_or(0, |state| state.outbox);
        self.pull(group_id, if outbox == 0 { wait } else { 0 }, &labels)?;
        Ok(())
    }
}

/// A problem as `status` says it.
pub fn why(problem: &anyhow::Error) -> String {
    match refused_status(problem) {
        Some(409) => ANOTHER_KEY.to_owned(),
        Some(402) => "telepathy is off for this group in OmniMem Cloud".to_owned(),
        Some(507) => "the group's log at OmniMem Cloud is full".to_owned(),
        _ => format!("{problem:#}"),
    }
}

/// Group pending records into batches of at most [`BATCH_RECORDS`] and
/// [`BATCH_BYTES`] of plaintext. Entries with nothing to say come back with
/// an empty plaintext, to be cleared.
fn into_batches(pending: &[Pending], model: &str) -> Vec<(Vec<Pending>, Vec<u8>)> {
    let wrap = |records: &[serde_json::Value]| {
        serde_json::to_vec(&serde_json::json!({"v": 1, "model": model, "records": records}))
            .expect("JSON values serialise")
    };
    let mut out = Vec::new();
    let mut silent = Vec::new();
    let (mut entries, mut values, mut bytes) = (Vec::new(), Vec::new(), 0usize);
    for one in pending {
        let Some(record) = &one.record else {
            silent.push(one.clone());
            continue;
        };
        let value = record.to_value();
        let size = value.to_string().len() + 1;
        if !values.is_empty() && (values.len() == BATCH_RECORDS || bytes + size > BATCH_BYTES) {
            out.push((std::mem::take(&mut entries), wrap(&values)));
            values.clear();
            bytes = 0;
        }
        entries.push(one.clone());
        values.push(value);
        bytes += size;
    }
    if !values.is_empty() {
        out.push((entries, wrap(&values)));
    }
    if !silent.is_empty() {
        out.push((silent, Vec::new()));
    }
    out
}

/// A batch's plaintext, checked all the way before any of it is applied.
fn read_plaintext(plaintext: &[u8], model: &str, label: &str) -> Result<Vec<SyncRecord>> {
    let value: serde_json::Value = serde_json::from_slice(plaintext)
        .map_err(|_| Stopped(format!("a batch from {label} isn't JSON inside")))?;
    if value["v"].as_u64() != Some(1) {
        return Err(Stopped(format!(
            "a batch from {label} is a version this OmniMem doesn't read: update OmniMem to keep in sync"
        ))
        .into());
    }
    let theirs = value["model"].as_str().unwrap_or_default();
    if theirs != model {
        return Err(Stopped(format!(
            "{label} embeds with {theirs:?} and this machine with {model:?}: set the same EMBEDDING_MODEL on both to keep in sync"
        ))
        .into());
    }
    let records = value["records"]
        .as_array()
        .ok_or_else(|| Stopped(format!("a batch from {label} has no records")))?;
    records
        .iter()
        .map(|record| {
            SyncRecord::from_value(record).map_err(|why| {
                Stopped(format!(
                    "a batch from {label} has a change this version can't apply ({why}): update OmniMem to keep in sync"
                ))
                .into()
            })
        })
        .collect()
}

/// This machine's `EMBEDDING_MODEL`, as batches name it.
pub fn model_name() -> String {
    omnimem_embed::EmbedConfig::from_env().repo()
}

// -- the loop ----------------------------------------------------------------

const SETTLE: Duration = Duration::from_secs(20);
const LOOK_EVERY: Duration = Duration::from_secs(60);
const SOONEST: Duration = Duration::from_secs(5);
const LATEST: Duration = Duration::from_mins(5);

/// Keep this machine in step for as long as the services run. Until it is
/// enrolled and joined this looks for a file once a minute, and nothing
/// else: no request, no outbox.
pub fn run(engine: &Arc<Engine>, db: &Path, stop: &AtomicBool) {
    let data_dir = crate::data_dir(db);
    if !crate::update::wait(stop, SETTLE) {
        return;
    }
    let store = engine.store();
    let model = model_name();
    let mut backoff = SOONEST;
    let mut last_said = String::new();
    loop {
        let next = match (enrolment(&data_dir), joined(&data_dir)) {
            (Ok(Some(enrolled)), Ok(Some(state))) => {
                match once(
                    store,
                    &data_dir,
                    enrolled,
                    &state,
                    &model,
                    engine.embedder().as_ref(),
                    stop,
                ) {
                    Ok(next) => {
                        backoff = SOONEST;
                        last_said.clear();
                        next
                    }
                    Err(problem) => {
                        let line = why(&problem);
                        if problem.downcast_ref::<Busy>().is_some() {
                            SOONEST
                        } else {
                            if line != last_said {
                                warn!("telepathy: {line}");
                            }
                            last_said = line;
                            backoff = (backoff * 2).min(LATEST);
                            backoff
                        }
                    }
                }
            }
            (_, Ok(None)) => {
                // Left (or never joined): the store records nothing.
                if store.telepathy_state().ok().flatten().is_some() {
                    let _ = store.telepathy_leave();
                }
                LOOK_EVERY
            }
            _ => LOOK_EVERY,
        };
        if !crate::update::wait(stop, next) {
            return;
        }
    }
}

/// Ask, push and pull until the relay asks to be asked again.
fn once(
    store: &Store,
    data_dir: &Path,
    enrolled: Enrolment,
    state: &Joined,
    model: &str,
    embedder: &dyn TextEmbedder,
    stop: &AtomicBool,
) -> Result<Duration> {
    if state.instance_id != enrolled.instance_id {
        bail!(
            "this machine joined telepathy as another instance: run `omnimem telepathy leave`, then `join` again"
        );
    }
    // A store restored or replaced since joining is joined again.
    if store
        .telepathy_state()?
        .is_none_or(|s| s.origin != state.instance_id)
    {
        store.telepathy_join(&state.instance_id)?;
    }
    let key = crate::cloud_backup::key(data_dir)?.ok_or_else(|| {
        anyhow!("this machine has no backup key, which telepathy's key comes from: `omnimem telepathy join --code-stdin`")
    })?;
    let relay = CloudRelay {
        enrolment: enrolled,
    };
    let me = Telepath {
        store,
        relay: &relay,
        instance_id: state.instance_id.clone(),
        key: SyncKey::from_backup(&key),
        model: model.to_owned(),
        embedder: Some(embedder),
    };
    let asked = me.turn(HOLD_SECONDS)?;
    if !asked.on {
        return Ok(asked.again);
    }
    // While on, keep pulling (each one held) until it is time to ask again.
    let started = std::time::Instant::now();
    while started.elapsed() < asked.again && !stop.load(std::sync::atomic::Ordering::Relaxed) {
        let Some(group) = asked.group_id.as_deref() else {
            break;
        };
        me.push(group)?;
        let outbox = store.telepathy_state()?.map_or(0, |s| s.outbox);
        let labels = asked
            .machines
            .iter()
            .map(|m| {
                (
                    m.instance_id.clone(),
                    m.label.clone().unwrap_or_else(|| m.instance_id.clone()),
                )
            })
            .collect();
        let wait = if outbox == 0 { HOLD_SECONDS } else { 0 };
        match me.pull(group, wait, &labels) {
            // An unheld pull, or one that came back early, is followed by a
            // breath, so a machine never asks more than about once a second.
            Ok(_) => std::thread::sleep(Duration::from_secs(1)),
            Err(problem) => {
                let mut status = self::status(store).unwrap_or_default();
                status.stopped = Some(why(&problem));
                status.at = now();
                keep_status(store, &status);
                return Err(problem);
            }
        }
    }
    Ok(Duration::ZERO)
}

#[cfg(test)]
mod tests;
