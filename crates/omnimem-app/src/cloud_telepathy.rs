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
//! POST /v1/instances/<id>/telepathy/snapshots        and its parts, as a backup's
//! …/telepathy/pairings, …/pairing-slots/<slot>      pairing's mailbox (pairing.rs)
//!
//! sealed batch = version (1 byte, 1) || batch_id (26 bytes, a ULID in ASCII)
//!                || nonce (12 bytes) || ChaCha20-Poly1305(sync key, nonce, aad, plaintext)
//! aad          = "omnimem-telepathy-v1\n" || group_id || "\n" || origin || "\n" || batch_id
//! plaintext    = {"v": 3, "model": "<EMBEDDING_MODEL>", "records": [...]}, padded
//!                with spaces to a power of two, 1 KiB at least
//! key_id       = hex(SHA-256("omnimem-telepathy-key-id\n" || sync key))[..16]
//! ```
//!
//! A snapshot (snapshot.rs) is the group's synced state up to a `seq`, which
//! lets the relay drop the log before it; a machine below that `seq` starts
//! again from it. One machine at a time takes it, holding the lease an ask
//! gives.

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
use omnimem_store::{
    CatchUp, Pending, RECORD_VERSION, Store, SyncRecord, TOMBSTONE_MS, reads_version,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::cloud::{Enrolment, Via, answer, enrolment, keep_private, now};
use crate::cloud_backup::BackupKey;

pub mod feeds;
pub mod pairing;
mod panel;
pub mod snapshot;

pub use pairing::{Code, Gift, Held, Holder, Joined as Paired, Joiner, Mailbox};
pub use panel::ForPanel;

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
/// The memories that never left this machine (the relay refused them as too
/// large): a snapshot leaves them out, and catching up from one keeps them.
const LOCAL_KEY: &str = "meta:telepathy:local";
/// How the last sync a person asked for went ([`SyncedNow`]).
const SYNCED_KEY: &str = "meta:telepathy:synced";

/// The smallest padded plaintext, and padding's step: a power of two.
const PAD_LEAST: usize = 1024;

/// `len` padded up to the next power of two, 1 KiB at least, and no further
/// than `most` (never below `len` itself).
pub(crate) fn padded(len: usize, most: usize) -> usize {
    len.max(PAD_LEAST)
        .checked_next_power_of_two()
        .unwrap_or(usize::MAX)
        .min(most)
        .max(len)
}

/// The most a batch's plaintext may be padded to: what fits in the relay's
/// 1 MiB once sealed.
const MOST_PLAIN: usize = MAX_SEALED - HEADER - TAG_LEN;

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

    /// The key as a pairing hands it over, when only the sync key goes.
    pub fn bytes(&self) -> [u8; 32] {
        self.0
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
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
    /// The group's latest complete snapshot.
    pub snapshot: Option<SnapshotInfo>,
    /// The lease to take a snapshot, when one is due and this machine has it.
    pub lease: Option<Lease>,
    pub again: Duration,
}

/// The group's latest snapshot, as the relay lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub id: String,
    pub seq: u64,
    pub from: String,
    pub size: u64,
    pub parts: u32,
}

/// The lease to take a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub id: String,
    pub until: u64,
    /// How the relay wants the snapshot cut up: 16 MiB unless it says.
    pub part_bytes: usize,
}

/// An id the relay made: a prefix, then 24 lowercase letters and digits.
fn relay_id(value: &serde_json::Value, prefix: &str) -> Option<String> {
    value
        .as_str()
        .filter(|id| {
            id.len() == prefix.len() + 24
                && id.starts_with(prefix)
                && id[prefix.len()..]
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
        .map(str::to_owned)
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
    /// `willing`: this machine could take a snapshot, if one is due.
    fn ask(&self, key_id: Option<&str>, willing: bool) -> Result<Asked>;
    /// The sealed batch's `seq`.
    fn push(&self, key_id: &str, sealed: &[u8]) -> Result<u64>;
    fn pull(&self, after: u64, wait: u64) -> Result<Pulled>;
    /// Send a sealed snapshot up to `seq` under `lease`. Gives the new floor.
    fn put_snapshot(&self, lease: &Lease, seq: u64, key_id: &str, sealed: &[u8]) -> Result<u64>;
    /// The group's latest snapshot, sealed, exactly as long as its listing says.
    fn get_snapshot(&self, snapshot: &SnapshotInfo) -> Result<Vec<u8>>;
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
        snapshot: read_snapshot(&said["snapshot"]),
        lease: relay_id(&said["snapshot_due"]["lease"], "lse_").map(|id| Lease {
            id,
            until: said["snapshot_due"]["until"].as_u64().unwrap_or(0),
            part_bytes: said["snapshot_due"]["part_bytes"]
                .as_u64()
                .map_or(SNAPSHOT_PART, |n| n.clamp(1 << 10, 64 << 20) as usize),
        }),
        again: Duration::from_secs(again),
    }
}

fn read_snapshot(said: &serde_json::Value) -> Option<SnapshotInfo> {
    Some(SnapshotInfo {
        id: relay_id(&said["snapshot_id"], "snp_")?,
        seq: said["seq"].as_u64()?,
        from: plain_id(&said["from"])?,
        size: said["size"].as_u64()?,
        parts: u32::try_from(said["parts"].as_u64()?).ok()?,
    })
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
    fn ask(&self, key_id: Option<&str>, willing: bool) -> Result<Asked> {
        let body =
            serde_json::to_vec(&serde_json::json!({ "key_id": key_id, "snapshot": willing }))?;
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

    fn put_snapshot(&self, lease: &Lease, seq: u64, key_id: &str, sealed: &[u8]) -> Result<u64> {
        let base = format!("{}/snapshots", self.base());
        let part_bytes = lease.part_bytes;
        let parts: Vec<&[u8]> = sealed.chunks(part_bytes).collect();
        let begin = serde_json::to_vec(&serde_json::json!({
            "lease": lease.id, "seq": seq, "key_id": key_id, "size": sealed.len(), "parts": parts.len(),
        }))?;
        let began = self.blocking(Via::Control, reqwest::Method::POST, &base, begin)?;
        let id = relay_id(&began["snapshot_id"], "snp_")
            .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no snapshot id"))?;
        if began["part_bytes"].as_u64() != Some(part_bytes as u64) {
            bail!("OmniMem Cloud cuts snapshots into other parts than this OmniMem does");
        }
        for (number, part) in parts.iter().enumerate() {
            self.blocking(
                Via::Transfer,
                reqwest::Method::PUT,
                &format!("{base}/{id}/parts/{number}"),
                part.to_vec(),
            )
            .with_context(|| {
                format!(
                    "sending part {} of {} of the snapshot",
                    number + 1,
                    parts.len()
                )
            })?;
        }
        let done = self.blocking(
            Via::Control,
            reqwest::Method::POST,
            &format!("{base}/{id}/complete"),
            b"{}".to_vec(),
        )?;
        done["floor"]
            .as_u64()
            .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no floor"))
    }

    fn get_snapshot(&self, snapshot: &SnapshotInfo) -> Result<Vec<u8>> {
        use std::io::Read;
        if snapshot.parts == 0
            || snapshot.parts > 1024
            || snapshot.size > snapshot::MAX_SEALED as u64
        {
            bail!("OmniMem Cloud lists the group's snapshot as something it can't be");
        }
        let mut sealed = Vec::new();
        sealed
            .try_reserve_exact(snapshot.size as usize)
            .map_err(|_| anyhow!("there isn't the memory to fetch the group's snapshot"))?;
        for number in 0..snapshot.parts {
            let path = format!("{}/snapshots/{}/parts/{number}", self.base(), snapshot.id);
            let response = crate::cloud::send_signed_via(
                Via::Transfer,
                &self.enrolment,
                reqwest::Method::GET,
                &path,
                Vec::new(),
            )?;
            if !response.status().is_success() {
                return Err(Refused {
                    status: response.status().as_u16(),
                    said: answer(response).and_then(|b| b["error"].as_str().map(str::to_owned)),
                }
                .into());
            }
            let room = snapshot.size - sealed.len() as u64;
            response
                .take(room + 1)
                .read_to_end(&mut sealed)
                .context("fetching the group's snapshot")?;
            if sealed.len() as u64 > snapshot.size {
                bail!("the group's snapshot came back longer than its listing says");
            }
        }
        if sealed.len() as u64 != snapshot.size {
            bail!("the group's snapshot came back short");
        }
        Ok(sealed)
    }
}

/// How a snapshot is cut up to be sent: the relay's part size.
const SNAPSHOT_PART: usize = 16 << 20;

impl CloudRelay {
    /// A signed request that waits its turn behind any other (a snapshot's
    /// parts, or pairing from the command line), and its JSON answer.
    fn blocking(
        &self,
        via: Via,
        method: reqwest::Method,
        path: &str,
        body: Vec<u8>,
    ) -> Result<serde_json::Value> {
        let response = crate::cloud::send_signed_via(via, &self.enrolment, method, path, body)?;
        let status = response.status();
        let said = answer(response);
        if !status.is_success() {
            return Err(Refused {
                status: status.as_u16(),
                said: said.and_then(|b| b["error"].as_str().map(str::to_owned)),
            }
            .into());
        }
        said.ok_or_else(|| anyhow!("OmniMem Cloud's answer wasn't JSON"))
    }

    fn pairing(
        &self,
        method: reqwest::Method,
        rest: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let body = if method == reqwest::Method::GET {
            Vec::new()
        } else {
            serde_json::to_vec(&body)?
        };
        self.blocking(
            Via::Control,
            method,
            &format!("{}/{rest}", self.base()),
            body,
        )
    }
}

fn text_of(said: &serde_json::Value, name: &str) -> Result<String> {
    said[name]
        .as_str()
        .filter(|t| {
            t.len() <= 2048
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no {name}"))
}

impl Mailbox for CloudRelay {
    fn pair_open(&self, msg: &str) -> Result<pairing::Opened> {
        let said = self.pairing(
            reqwest::Method::POST,
            "pairings",
            serde_json::json!({ "msg": msg }),
        )?;
        Ok(pairing::Opened {
            pairing_id: relay_id(&said["pairing_id"], "pai_")
                .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no pairing id"))?,
            slot: said["slot"]
                .as_u64()
                .and_then(|s| u16::try_from(s).ok())
                .filter(|s| (100..=999).contains(s))
                .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no slot"))?,
            expires_at: said["expires_at"].as_u64().unwrap_or(0),
        })
    }

    fn pair_look(&self, pairing_id: &str) -> Result<pairing::HolderSees> {
        let said = match self.pairing(
            reqwest::Method::GET,
            &format!("pairings/{pairing_id}"),
            serde_json::Value::Null,
        ) {
            Err(problem) if refused_status(&problem) == Some(410) => {
                return Ok(pairing::HolderSees::Closed);
            }
            other => other?,
        };
        Ok(match said["state"].as_str() {
            Some("answered") => pairing::HolderSees::Answered {
                joiner: plain_id(&said["joiner"])
                    .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no joiner"))?,
                msg: text_of(&said, "msg")?,
                confirm: text_of(&said, "confirm")?,
            },
            _ => pairing::HolderSees::Waiting,
        })
    }

    fn pair_send(&self, pairing_id: &str, sealed: &str) -> Result<()> {
        self.pairing(
            reqwest::Method::PUT,
            &format!("pairings/{pairing_id}"),
            serde_json::json!({ "sealed": sealed }),
        )
        .map(|_| ())
    }

    fn pair_wrong(&self, pairing_id: &str, msg: &str) -> Result<bool> {
        match self.pairing(
            reqwest::Method::PUT,
            &format!("pairings/{pairing_id}"),
            serde_json::json!({ "wrong": true, "msg": msg }),
        ) {
            Ok(_) => Ok(true),
            Err(problem) if refused_status(&problem) == Some(410) => Ok(false),
            Err(problem) => Err(problem),
        }
    }

    fn pair_find(&self, slot: u16) -> Result<pairing::Found> {
        let said = match self.pairing(
            reqwest::Method::GET,
            &format!("pairing-slots/{slot}"),
            serde_json::Value::Null,
        ) {
            Err(problem) if refused_status(&problem) == Some(404) => bail!(
                "no pairing {slot} is open in this machine's group: check the code, and that both machines are in the same group"
            ),
            other => other?,
        };
        Ok(pairing::Found {
            pairing_id: relay_id(&said["pairing_id"], "pai_")
                .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no pairing id"))?,
            holder: plain_id(&said["holder"])
                .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no holder"))?,
            msg: text_of(&said, "msg")?,
        })
    }

    fn pair_answer(&self, pairing_id: &str, msg: &str, confirm: &str) -> Result<()> {
        self.pairing(
            reqwest::Method::POST,
            &format!("pairings/{pairing_id}/answer"),
            serde_json::json!({ "msg": msg, "confirm": confirm }),
        )
        .map(|_| ())
    }

    fn pair_wait(&self, pairing_id: &str) -> Result<pairing::JoinerSees> {
        let said = match self.pairing(
            reqwest::Method::GET,
            &format!("pairings/{pairing_id}"),
            serde_json::Value::Null,
        ) {
            Err(problem) if refused_status(&problem) == Some(410) => {
                return Ok(pairing::JoinerSees::Closed);
            }
            other => other?,
        };
        Ok(match said["state"].as_str() {
            Some("done") => pairing::JoinerSees::Done {
                sealed: text_of(&said, "sealed")?,
            },
            Some("refused") => pairing::JoinerSees::Refused {
                tries_left: said["tries_left"].as_u64().unwrap_or(0),
            },
            _ => pairing::JoinerSees::Answered,
        })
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

/// `<data folder>/cloud/telepathy.key`: a sync key a pairing gave without
/// the backup key. Telepathy uses it in preference to deriving one.
fn sync_key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("telepathy.key")
}

/// This machine's sync key: the one a pairing gave, or else the one derived
/// from its backup key, or `None` when it has neither.
pub fn sync_key(data_dir: &Path) -> Result<Option<SyncKey>> {
    let path = sync_key_path(data_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let bytes = URL_SAFE_NO_PAD
                .decode(text.trim())
                .ok()
                .and_then(|b| <[u8; 32]>::try_from(b).ok())
                .ok_or_else(|| anyhow!("{} is damaged", path.display()))?;
            return Ok(Some(SyncKey(bytes)));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    }
    Ok(crate::cloud_backup::key(data_dir)?.map(|key| SyncKey::from_backup(&key)))
}

/// Keep what a pairing gave: a backup key as this machine's backup key (as
/// `cloud backup setup --code` would, refusing to replace a different one),
/// or a sync key on its own.
pub fn keep_gift(data_dir: &Path, gift: &Gift) -> Result<SyncKey> {
    match gift {
        Gift::BackupKey(bytes) => {
            let given = BackupKey::from_secret(*bytes);
            let kept = crate::cloud_backup::setup(data_dir, Some(&given.code()))?;
            Ok(SyncKey::from_backup(&kept))
        }
        Gift::SyncKey(bytes) => {
            let given = SyncKey(*bytes);
            if let Some(have) = sync_key(data_dir)?
                && have != given
            {
                bail!(
                    "this machine already has a key for telepathy, and it isn't the one the other machine sent: `omnimem telepathy leave` and `omnimem cloud backup forget-key` first if you mean to replace it"
                );
            }
            keep_private(
                &sync_key_path(data_dir),
                URL_SAFE_NO_PAD.encode(bytes).as_bytes(),
            )?;
            Ok(given)
        }
    }
}

/// What this machine would give in a pairing: its backup key, or with
/// `sync_only` (or when a pairing only gave it a sync key) the sync key.
pub fn gift(data_dir: &Path, sync_only: bool) -> Result<Gift> {
    let paired_sync_only = sync_key_path(data_dir).exists();
    match (
        crate::cloud_backup::key(data_dir)?,
        sync_only || paired_sync_only,
    ) {
        (Some(key), false) => Ok(Gift::BackupKey(*key.secret())),
        _ => sync_key(data_dir)?
            .map(|key| Gift::SyncKey(key.0))
            .ok_or_else(|| {
                anyhow!("this machine has no key to give: join it first (`omnimem telepathy join`)")
            }),
    }
}

/// The model the group's latest snapshot was taken with, if it has one, as
/// a machine with `key` would find it: `join` refuses a machine that embeds
/// with another. Refuses outright when the group's key isn't `key`.
pub fn group_model(relay: &dyn Relay, key: &SyncKey) -> Result<Option<String>> {
    let asked = relay.ask(Some(&key.id()), false)?;
    let (Some(group), true) = (asked.group_id.as_deref(), asked.on) else {
        return Ok(None);
    };
    if asked
        .key_id
        .as_deref()
        .is_some_and(|theirs| theirs != key.id())
    {
        bail!(ANOTHER_KEY);
    }
    let Some(snapshot) = asked.snapshot.as_ref() else {
        return Ok(None);
    };
    let sealed = relay.get_snapshot(snapshot)?;
    let opened = snapshot::open(key, group, &snapshot.from, snapshot.seq, &sealed)?;
    Ok(Some(snapshot::read(&opened, &snapshot.from)?.model))
}

/// Join: needs the enrolment and a sync key: the one a pairing gave, or one
/// derived from the backup key (made from `code` when this machine has
/// none). `check` sees the key before anything is written (the command
/// checks the group's model with it). Writes `cloud/telepathy.json` and puts
/// every memory and suppressed topic that travels in the outbox. Returns the
/// state and how many it put there.
pub fn join(
    data_dir: &Path,
    store: &Store,
    code: Option<&str>,
    check: impl FnOnce(&SyncKey) -> Result<()>,
) -> Result<(Joined, usize)> {
    let enrolled = enrolment(data_dir)?.ok_or_else(|| {
        anyhow!("this instance isn't enrolled with OmniMem Cloud: `omnimem cloud enrol` first")
    })?;
    let key = match (sync_key(data_dir)?, code) {
        (Some(have), None) => have,
        (have, code) => {
            let made = SyncKey::from_backup(&crate::cloud_backup::setup(data_dir, code)?);
            if have.is_some_and(|have| have != made) {
                bail!(
                    "this machine was paired with a sync key of its own, and the recovery code makes another: `omnimem telepathy leave` first"
                );
            }
            made
        }
    };
    check(&key)?;
    let state = Joined {
        instance_id: enrolled.instance_id.clone(),
        joined_at: now(),
        key_id: key.id(),
    };
    let seeded = store.telepathy_join(&state.instance_id)?;
    if let Err(problem) = keep_private(&state_path(data_dir), &serde_json::to_vec_pretty(&state)?) {
        let _ = store.telepathy_leave();
        return Err(problem);
    }
    // A person's act, as whoever the caller says is acting (the panel or
    // the command line): switches and counts, never a key.
    let _ = store.telepathy_audit(
        "telepathy_join",
        serde_json::Map::from_iter([
            ("queued".to_owned(), serde_json::json!(seeded)),
            (
                "sync_key_only".to_owned(),
                serde_json::json!(sync_key_path(data_dir).exists()),
            ),
        ]),
    );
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
    let _ = std::fs::remove_file(sync_key_path(data_dir));
    let _ = store.kv_delete(POSITION_KEY);
    let _ = store.kv_delete(STATUS_KEY);
    let _ = store.kv_delete(SYNCED_KEY);
    let _ = store.kv_delete(LOCAL_KEY);
    let _ = store.kv_delete(feeds::SEEN_KEY);
    if had_file || had_store {
        let _ = store.telepathy_audit("telepathy_leave", serde_json::Map::new());
    }
    Ok(had_file || had_store)
}

/// What `join` checks before it writes anything: that the group's latest
/// snapshot was taken with this machine's embedding model. Refuses another
/// model, and a group started with another recovery code. A machine that
/// can't reach OmniMem Cloud joins anyway, and the running OmniMem checks
/// again before it sends anything: that is said in the `Some`.
pub fn check_group_model(data_dir: &Path, key: &SyncKey) -> Result<Option<String>> {
    let Some(enrolment) = enrolment(data_dir)? else {
        return Ok(None);
    };
    let relay = CloudRelay { enrolment };
    let ours = model_name();
    match group_model(&relay, key) {
        Ok(Some(theirs)) if theirs != ours => bail!(
            "this group embeds with {theirs:?} and this machine with {ours:?}: set EMBEDDING_MODEL={theirs} here first, since vectors never travel and every machine has to agree"
        ),
        Ok(_) => Ok(None),
        Err(problem) if problem.to_string() == ANOTHER_KEY => Err(problem),
        Err(problem) => Ok(Some(format!(
            "Couldn't check the group's embedding model ({problem:#}); the running OmniMem checks before it sends anything."
        ))),
    }
}

/// The group this machine is in, as OmniMem Cloud says, for pairing.
pub fn group_of(relay: &CloudRelay) -> Result<String> {
    relay.ask(None, false)?.group_id.ok_or_else(|| {
        anyhow!(
            "this machine is in no group: put it in one in the OmniMem Cloud dashboard, beside the machine you are pairing with"
        )
    })
}

// -- one machine's side --------------------------------------------------------

/// Where this machine's pull has got to, and in which group.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub group_id: String,
    pub after: u64,
    /// This machine's clock when it was last fully in step: a pull reached
    /// the head with nothing waiting to go. What catching up from a snapshot
    /// goes by (`omnimem_store::CatchUp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced: Option<String>,
    /// The group's embedding model, from the last snapshot this machine took
    /// or applied: a machine on another one sends nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

pub fn position(store: &Store) -> Position {
    store
        .string_get(POSITION_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The memories that never left this machine.
fn local_only(store: &Store) -> std::collections::BTreeSet<String> {
    store
        .string_get(LOCAL_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn keep_local(store: &Store, key: &str) -> Result<()> {
    let mut keys = local_only(store);
    keys.insert(key.to_owned());
    store.string_set(LOCAL_KEY, &serde_json::to_string(&keys)?, None)?;
    Ok(())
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
    /// Where the log starts: the `seq` the group's latest snapshot covers.
    #[serde(default)]
    pub floor: u64,
    /// When the group's latest snapshot was taken up to, if there is one.
    #[serde(default)]
    pub snapshot: Option<u64>,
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

/// Say on the status why this machine stopped, after the turn's ask.
fn note_stopped(store: &Store, problem: &anyhow::Error) {
    let mut status = self::status(store).unwrap_or_default();
    status.stopped = Some(why(problem));
    status.at = now();
    keep_status(store, &status);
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

/// The relay has compacted its log past this machine's position: it starts
/// again from the group's snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Behind;

impl std::fmt::Display for Behind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the group's log was compacted past where this machine had read to: it starts again from the group's snapshot")
    }
}

impl std::error::Error for Behind {}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn labels_of(asked: &Asked) -> BTreeMap<String, String> {
    asked
        .machines
        .iter()
        .map(|m| {
            (
                m.instance_id.clone(),
                m.label.clone().unwrap_or_else(|| m.instance_id.clone()),
            )
        })
        .collect()
}

/// What catching up from a snapshot did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaughtUp {
    pub seq: u64,
    pub applied: omnimem_store::Applied,
}

/// One machine taking part: its store, the relay, who it is and its key.
pub struct Telepath<'a> {
    pub store: &'a Store,
    pub relay: &'a dyn Relay,
    pub instance_id: String,
    pub key: SyncKey,
    /// This machine's `EMBEDDING_MODEL`, as `sentence-transformers/…`.
    pub model: String,
    pub embedder: Option<&'a dyn TextEmbedder>,
    /// `feeds.yml`, whose feeds travel (`feeds.rs`); `None` leaves the
    /// reading list out.
    pub feeds: Option<PathBuf>,
    /// Whether this machine fetches the reading list for the group
    /// (`TELEPATHY_FEEDS`), which it tells the others.
    pub fetches_feeds: bool,
}

/// What a turn moved: changes of this machine's sent, and changes read
/// from the others (memories, forgets and suppressed topics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Moved {
    pub sent: usize,
    pub read: usize,
    /// The relay has more to read than this turn took.
    pub more: bool,
}

/// What a pull did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullReport {
    pub applied: usize,
    /// Memories, forgets and suppressed topics those batches changed here.
    pub changes: usize,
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
        self.note_feeds();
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
                        keep_local(self.store, &records[0].key)?;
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
                ..Position::default()
            };
            keep_position(self.store, &at)?;
        }
        let pulled = match self.relay.pull(at.after, wait) {
            Err(problem) if refused_status(&problem) == Some(410) => return Err(Behind.into()),
            other => other?,
        };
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
                    Some(changes) => {
                        report.applied += 1;
                        report.changes += changes;
                    }
                    None => report.refused += 1,
                }
            }
            at.after = batch.seq;
            keep_position(self.store, &at)?;
        }
        if pulled.head > at.after {
            at.after = pulled.head;
            keep_position(self.store, &at)?;
        }
        if report.applied > 0 {
            self.write_feeds();
        }
        if !pulled.more {
            // At the head: if nothing is waiting to go either, this machine
            // is fully in step, and that is the point a catch-up goes by.
            if let Some(point) = self.store.telepathy_sync_point()? {
                at.synced = Some(point);
                keep_position(self.store, &at)?;
            }
        }
        Ok(report)
    }

    /// Open and apply one batch, and say how much it changed here.
    /// `Ok(None)` for one that doesn't open (it is refused and passed over);
    /// [`Stopped`] for one this version can't read.
    fn apply(&self, group_id: &str, batch: &Incoming, label: &str) -> Result<Option<usize>> {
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
                return Ok(None);
            }
        };
        if self.store.telepathy_batch_seen(&batch_id)? {
            return Ok(Some(0));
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
        Ok(Some(applied.memories + applied.forgets + applied.topics))
    }

    /// Record what changed in the reading list and whether this machine
    /// fetches it, for the others. A reading list that can't be read is
    /// said in the log and stops nothing else.
    fn note_feeds(&self) {
        let Some(path) = &self.feeds else {
            return;
        };
        if let Err(problem) = self.store.telepathy_note_fetcher(self.fetches_feeds) {
            warn!("telepathy: couldn't record whether this machine fetches feeds: {problem}");
        }
        if let Err(problem) = feeds::note(self.store, path) {
            warn!("telepathy: the reading list wasn't read: {problem:#}");
        }
    }

    /// Bring `feeds.yml` up to date with the group's reading list.
    fn write_feeds(&self) {
        if let Some(path) = &self.feeds {
            match feeds::write(self.store, path) {
                Ok(true) => info!("telepathy: the reading list changed on another machine"),
                Ok(false) => {}
                Err(problem) => warn!("telepathy: the reading list wasn't written: {problem:#}"),
            }
        }
    }

    /// One turn, as the loop takes it: ask, then push and pull while the
    /// group is on. Returns the answer to the ask, and how long to wait
    /// before asking again.
    pub fn turn(&self, wait: u64) -> Result<Asked> {
        self.turn_counted(wait).map(|(asked, _)| asked)
    }

    /// [`Telepath::turn`], and what it moved.
    fn turn_counted(&self, wait: u64) -> Result<(Asked, Moved)> {
        let asked = self.relay.ask(Some(&self.key.id()), true)?;
        let mut status = Status {
            on: asked.on,
            group_id: asked.group_id.clone(),
            head: asked.head,
            floor: asked.floor,
            snapshot: asked.snapshot.as_ref().map(|s| s.seq),
            machines: asked.machines.clone(),
            stopped: None,
            at: now(),
        };
        // The machines' labels, for the panel to say which machine said
        // what in a conflict.
        if !asked.machines.is_empty() {
            let _ = self.store.telepathy_keep_labels(&labels_of(&asked));
        }
        // Trust an earlier 7.3 build held back is taken now, once.
        match self.store.telepathy_take_held_trust() {
            Ok(0) => {}
            Ok(n) => info!("telepathy: took the trust other machines set on {n} memories"),
            Err(problem) => {
                warn!("telepathy: couldn't take the trust other machines set: {problem}")
            }
        }
        let result = self.turn_with(&asked, wait);
        if let Err(problem) = &result {
            status.stopped = Some(why(problem));
        }
        keep_status(self.store, &status);
        result.map(|moved| (asked, moved))
    }

    /// Sync now, for a person who asked: one turn without holding the pull,
    /// then pulls until this machine is at the head. A group that is off, or
    /// no group at all, is a problem here, where the loop just waits.
    pub fn sync_now(&self) -> Result<Moved> {
        let (asked, mut moved) = self.turn_counted(0)?;
        let Some(group_id) = asked.group_id.as_deref() else {
            bail!(
                "this machine is in no group: put it in one in the OmniMem Cloud dashboard, beside your other machines"
            );
        };
        if !asked.on {
            bail!(
                "telepathy is off for this machine's group: switch it on in the OmniMem Cloud dashboard"
            );
        }
        let labels = labels_of(&asked);
        // Bounded, as a push is: what is left comes on the loop's next pull.
        for _ in 0..64 {
            if !moved.more {
                break;
            }
            let pulled = self.pull(group_id, 0, &labels).inspect_err(|problem| {
                note_stopped(self.store, problem);
            })?;
            moved.read += pulled.changes;
            moved.more = pulled.more;
        }
        Ok(moved)
    }

    fn turn_with(&self, asked: &Asked, wait: u64) -> Result<Moved> {
        let Some(group_id) = asked.group_id.as_deref().filter(|_| asked.on) else {
            return Ok(Moved::default());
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
        let labels = labels_of(asked);
        // Below the floor (away while the log was compacted, or new to the
        // group): start from the snapshot, before sending anything, so a
        // machine on another model never feeds the group.
        let mut moved = Moved::default();
        let count = |caught: Option<CaughtUp>| {
            caught.map_or(0, |c| {
                c.applied.memories + c.applied.forgets + c.applied.dropped + c.applied.topics
            })
        };
        moved.read += count(self.catch_up_if_behind(group_id, asked, &labels)?);
        self.check_model(group_id)?;
        moved.sent = self.push(group_id)?;
        // Hold the pull only when there is nothing of this machine's waiting.
        let outbox = self
            .store
            .telepathy_state()?
            .map_or(0, |state| state.outbox);
        let pulled = match self.pull(group_id, if outbox == 0 { wait } else { 0 }, &labels) {
            Err(problem) if problem.is::<Behind>() => {
                // Compacted since the ask: ask again for the snapshot.
                let again = self.relay.ask(Some(&self.key.id()), false)?;
                moved.read += count(self.catch_up_if_behind(group_id, &again, &labels)?);
                self.pull(group_id, 0, &labels)?
            }
            other => other?,
        };
        if let Some(lease) = &asked.lease
            && !pulled.more
        {
            // A snapshot that fails is the next lease's to take; it stops
            // nothing.
            if let Err(problem) = self.take_snapshot(group_id, lease, asked.floor) {
                warn!("telepathy: the snapshot wasn't taken: {problem:#}");
            }
        }
        moved.read += pulled.changes;
        moved.more = pulled.more;
        Ok(moved)
    }

    /// Catch up from the group's snapshot if this machine's position is
    /// below the floor. Says whether it did.
    fn catch_up_if_behind(
        &self,
        group_id: &str,
        asked: &Asked,
        labels: &BTreeMap<String, String>,
    ) -> Result<Option<CaughtUp>> {
        let at = position(self.store);
        let after = if at.group_id == group_id { at.after } else { 0 };
        if after >= asked.floor {
            return Ok(None);
        }
        let snapshot = asked.snapshot.as_ref().ok_or_else(|| {
            anyhow!(
                "the group's log starts after {}, and OmniMem Cloud names no snapshot to start from",
                asked.floor
            )
        })?;
        self.catch_up(group_id, snapshot, labels).map(Some)
    }

    /// Fetch the group's snapshot, open it, and apply it with the ordinary
    /// merge, forgetting here what it no longer has when this machine had
    /// been in step before (`omnimem_store::CatchUp`). Then pull on from its
    /// `seq`. Its outbox is left as it is, to be sent.
    pub fn catch_up(
        &self,
        group_id: &str,
        snapshot: &SnapshotInfo,
        labels: &BTreeMap<String, String>,
    ) -> Result<CaughtUp> {
        let label = labels.get(&snapshot.from).unwrap_or(&snapshot.from);
        let sealed = self.relay.get_snapshot(snapshot)?;
        let opened = snapshot::open(&self.key, group_id, &snapshot.from, snapshot.seq, &sealed)?;
        let contents = snapshot::read(&opened, label)?;
        if contents.model != self.model {
            return Err(Stopped(format!(
                "the group's snapshot was taken with {:?} and this machine embeds with {:?}: set the same EMBEDDING_MODEL here to keep in sync",
                contents.model, self.model
            ))
            .into());
        }
        if contents.group_id != group_id || contents.seq != snapshot.seq {
            bail!("the group's snapshot doesn't say what OmniMem Cloud says of it");
        }
        let records = contents
            .records
            .iter()
            .map(|record| {
                read_record(record).map_err(|why| {
                    anyhow::Error::from(Stopped(format!(
                        "the group's snapshot has a change this version can't apply ({why}): update OmniMem to keep in sync"
                    )))
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut at = position(self.store);
        if at.group_id != group_id {
            at = Position {
                group_id: group_id.to_owned(),
                ..Position::default()
            };
        }
        let keep = local_only(self.store);
        let catch_up = at.synced.as_deref().map(|synced| CatchUp {
            synced,
            keep: &keep,
        });
        let applied = self.store.telepathy_apply_snapshot(
            &snapshot.id,
            label,
            &records,
            catch_up,
            self.embedder,
        )?;
        info!(
            seq = snapshot.seq,
            memories = applied.memories,
            forgets = applied.forgets + applied.dropped,
            "telepathy: caught up from the group's snapshot"
        );
        if applied.entries > 0 {
            self.write_feeds();
        }
        at.after = at.after.max(snapshot.seq);
        at.model = Some(contents.model);
        keep_position(self.store, &at)?;
        Ok(CaughtUp {
            seq: snapshot.seq,
            applied,
        })
    }

    /// A machine whose last snapshot said another model sends nothing.
    fn check_model(&self, group_id: &str) -> Result<()> {
        let at = position(self.store);
        match at.model {
            Some(theirs) if at.group_id == group_id && theirs != self.model => Err(Stopped(format!(
                "the group embeds with {theirs:?} and this machine with {:?}: set the same EMBEDDING_MODEL here to keep in sync",
                self.model
            ))
            .into()),
            _ => Ok(()),
        }
    }

    /// Take the group's snapshot under `lease`: only when this machine has
    /// just pulled to the head and has nothing waiting to go, so its store
    /// covers every batch up to its position, which is the snapshot's `seq`.
    /// Says the new floor, or `None` when it wasn't the moment.
    pub fn take_snapshot(&self, group_id: &str, lease: &Lease, floor: u64) -> Result<Option<u64>> {
        self.take_snapshot_since(
            group_id,
            lease,
            floor,
            now_ms().saturating_sub(TOMBSTONE_MS),
        )
    }

    /// [`Self::take_snapshot`], carrying the tombstones stamped at or after
    /// `since` (milliseconds): 30 days ago, except in tests.
    fn take_snapshot_since(
        &self,
        group_id: &str,
        lease: &Lease,
        floor: u64,
        since: u64,
    ) -> Result<Option<u64>> {
        let mut at = position(self.store);
        if at.group_id != group_id || at.after <= floor {
            return Ok(None);
        }
        let Some(mut records) = self.store.telepathy_snapshot(since)? else {
            return Ok(None);
        };
        let keep = local_only(self.store);
        records.retain(|r| !matches!(r, SyncRecord::Memory { key, .. } if keep.contains(key)));
        let plain = snapshot::plaintext(&records, &self.model, group_id, at.after)?;
        let sealed = snapshot::seal(&self.key, group_id, &self.instance_id, at.after, &plain)?;
        let floor = self
            .relay
            .put_snapshot(lease, at.after, &self.key.id(), &sealed)?;
        info!(
            seq = at.after,
            records = records.len(),
            bytes = sealed.len(),
            "telepathy: took the group's snapshot"
        );
        at.model = Some(self.model.clone());
        keep_position(self.store, &at)?;
        Ok(Some(floor))
    }
}

/// A problem as `status` says it.
pub fn why(problem: &anyhow::Error) -> String {
    match refused_status(problem) {
        Some(409) => ANOTHER_KEY.to_owned(),
        Some(402) => "telepathy is off for this group in OmniMem Cloud".to_owned(),
        Some(507) => "the group's log at OmniMem Cloud is full".to_owned(),
        _ if problem.is::<Behind>() => Behind.to_string(),
        _ => format!("{problem:#}"),
    }
}

/// Group pending records into batches of at most [`BATCH_RECORDS`] and
/// [`BATCH_BYTES`] of plaintext. Entries with nothing to say come back with
/// an empty plaintext, to be cleared.
fn into_batches(pending: &[Pending], model: &str) -> Vec<(Vec<Pending>, Vec<u8>)> {
    // Padded with spaces, which JSON reads past, so the relay learns a
    // batch's size to within a power of two.
    let wrap = |records: &[serde_json::Value]| {
        let mut plain = serde_json::to_vec(
            &serde_json::json!({"v": RECORD_VERSION, "model": model, "records": records}),
        )
        .expect("JSON values serialise");
        plain.resize(padded(plain.len(), MOST_PLAIN), b' ');
        plain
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
    if !value["v"].as_u64().is_some_and(reads_version) {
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
            read_record(record).map_err(|why| {
                Stopped(format!(
                    "a batch from {label} has a change this version can't apply ({why}): update OmniMem to keep in sync"
                ))
                .into()
            })
        })
        .collect()
}

/// One record from another machine, and a feed in it checked as an
/// uploaded one is.
fn read_record(value: &serde_json::Value) -> std::result::Result<SyncRecord, String> {
    let record = SyncRecord::from_value(value)?;
    if let SyncRecord::Feed {
        feed: Some(feed), ..
    } = &record
    {
        feeds::check(feed)?;
    }
    Ok(record)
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

// -- a sync a person asks for ------------------------------------------------
//
// `omnimem telepathy sync` and the panel's Sync now. Neither syncs itself:
// one thread in one process does all of this machine's syncing (the loop
// below), because two at once would race over the position and the outbox,
// and the control plane takes an instance's requests only in order. The
// command also has no embedder, so what it pulled would not be searchable.
// So both leave a file the loop looks for each second, `cloud/telepathy.sync`,
// and read how it went from the store (`meta:telepathy:synced`), which the
// command's own connection sees. The file says nothing, so two people asking
// at once ask for the same thing; each takes the first sync that started
// after it asked.

/// How long the asker waits for the loop to take the request: a pull held
/// at the relay ([`HOLD_SECONDS`]) and the loop's start both fit in it.
const TAKEN_WITHIN: Duration = Duration::from_secs(30);
/// How long it waits for the sync once taken: a first catch-up from a large
/// snapshot is the slow case.
const DONE_WITHIN: Duration = Duration::from_mins(10);

pub const NOT_ENROLLED: &str = "this machine isn't enrolled with OmniMem Cloud: `omnimem cloud enrol <code>` first, then `omnimem telepathy join`";
pub const NOT_JOINED: &str = "this machine hasn't joined telepathy: `omnimem telepathy join` first";
const NOBODY_SYNCS: &str = "nothing took that up: OmniMem has to be running (the desktop app, or `omnimem serve`), from 7.3 on. It does the syncing, so start it and try again";

fn sync_request_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("telepathy.sync")
}

/// How the last sync a person asked for went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedNow {
    /// When the loop took the request, in milliseconds: an asker takes the
    /// first one at or after its own asking.
    pub started_ms: u64,
    /// When it finished, in seconds.
    pub at: u64,
    /// Changes of this machine's sent.
    pub sent: usize,
    /// Changes read from the other machines.
    pub read: usize,
    /// Why it couldn't, in words.
    pub problem: Option<String>,
}

impl SyncedNow {
    /// How it went, as the command and the page say it.
    pub fn words(&self) -> String {
        let changes = |n: usize| if n == 1 { "change" } else { "changes" };
        match &self.problem {
            Some(problem) => format!("Telepathy couldn't sync: {problem}."),
            None => format!(
                "Synced. Sent {} {} and read {} from your other machines.",
                self.sent,
                changes(self.sent),
                self.read
            ),
        }
    }
}

/// The last sync a person asked for, if there has been one.
pub fn synced_now(store: &Store) -> Option<SyncedNow> {
    store
        .string_get(SYNCED_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
}

/// Ask the running OmniMem to sync now, and wait for how it went. An `Err`
/// is a sync that was never tried (not enrolled, not joined, nothing
/// running); one that was tried and failed is in [`SyncedNow::problem`].
pub fn request_sync(data_dir: &Path, store: &Store) -> Result<SyncedNow> {
    request_sync_within(data_dir, store, TAKEN_WITHIN, DONE_WITHIN)
}

fn request_sync_within(
    data_dir: &Path,
    store: &Store,
    taken_within: Duration,
    done_within: Duration,
) -> Result<SyncedNow> {
    if enrolment(data_dir)?.is_none() {
        bail!(NOT_ENROLLED);
    }
    if joined(data_dir)?.is_none() {
        bail!(NOT_JOINED);
    }
    let asked_ms = now_ms();
    let path = sync_request_path(data_dir);
    keep_private(&path, b"sync")?;
    let started = std::time::Instant::now();
    loop {
        if let Some(done) = synced_now(store).filter(|done| done.started_ms >= asked_ms) {
            return Ok(done);
        }
        let waited = started.elapsed();
        if waited >= taken_within && path.exists() {
            let _ = std::fs::remove_file(&path);
            bail!(NOBODY_SYNCS);
        }
        if waited >= taken_within + done_within {
            bail!(
                "OmniMem took that up and hasn't said how it went: `omnimem telepathy status` says where it stands, and its log why"
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Whether somebody has asked for a sync the loop hasn't taken yet.
fn sync_asked(data_dir: &Path) -> bool {
    sync_request_path(data_dir).exists()
}

/// Take a request for a sync, if one was left: do it, and leave how it went
/// for whoever asked. Says whether there was one and it worked.
fn serve_sync(
    store: &Store,
    data_dir: &Path,
    sync: impl FnOnce() -> Result<Moved>,
) -> Option<bool> {
    let path = sync_request_path(data_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            // Nobody is answered, and the log says why (the loop slows to
            // a look a minute while the file is there).
            warn!(
                "telepathy: can't take the request to sync in {}: {e}. Run the command as the user OmniMem runs as",
                path.display()
            );
            return None;
        }
    }
    let started_ms = now_ms();
    let done = sync();
    let worked = done.is_ok();
    let done = match done {
        Ok(moved) => SyncedNow {
            started_ms,
            at: now(),
            sent: moved.sent,
            read: moved.read,
            problem: None,
        },
        Err(problem) => SyncedNow {
            started_ms,
            at: now(),
            problem: Some(why(&problem)),
            ..SyncedNow::default()
        },
    };
    match &done.problem {
        None => info!(
            sent = done.sent,
            read = done.read,
            "telepathy: synced now, as asked"
        ),
        Some(problem) => warn!("telepathy: asked to sync now, and couldn't: {problem}"),
    }
    match serde_json::to_string(&done) {
        Ok(text) => {
            if let Err(problem) = store.string_set(SYNCED_KEY, &text, None) {
                warn!("telepathy: couldn't say how the sync went: {problem}");
            }
        }
        Err(problem) => warn!("telepathy: couldn't say how the sync went: {problem}"),
    }
    Some(worked)
}

/// Sleep for `total` as [`crate::update::wait`] does, waking early when a
/// sync is asked for. Returns false once `stop` is set.
fn wait_or_asked(stop: &AtomicBool, data_dir: &Path, total: Duration) -> bool {
    let mut left = total;
    while !left.is_zero() && !sync_asked(data_dir) {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let step = left.min(Duration::from_secs(1));
        std::thread::sleep(step);
        left -= step;
    }
    !stop.load(std::sync::atomic::Ordering::Relaxed)
}

/// What the loop knows of this machine, which a turn needs.
struct Here<'a> {
    store: &'a Store,
    data_dir: &'a Path,
    feeds_path: &'a Path,
    model: &'a str,
    embedder: &'a dyn TextEmbedder,
}

impl Here<'_> {
    /// Do `turn` as this machine: with its key, against the relay.
    fn as_machine<T>(
        &self,
        enrolled: Enrolment,
        state: &Joined,
        turn: impl FnOnce(&Telepath) -> Result<T>,
    ) -> Result<T> {
        if state.instance_id != enrolled.instance_id {
            bail!(
                "this machine joined telepathy as another instance: run `omnimem telepathy leave`, then `join` again"
            );
        }
        // A store restored or replaced since joining is joined again.
        if self
            .store
            .telepathy_state()?
            .is_none_or(|s| s.origin != state.instance_id)
        {
            self.store.telepathy_join(&state.instance_id)?;
        }
        let key = sync_key(self.data_dir)?.ok_or_else(|| {
            anyhow!("this machine has no backup key, which telepathy's key comes from: `omnimem telepathy join --code-stdin`")
        })?;
        let relay = CloudRelay {
            enrolment: enrolled,
        };
        turn(&Telepath {
            store: self.store,
            relay: &relay,
            instance_id: state.instance_id.clone(),
            key,
            model: self.model.to_owned(),
            embedder: Some(self.embedder),
            feeds: Some(self.feeds_path.to_path_buf()),
            fetches_feeds: feeds::fetches(),
        })
    }

    /// The sync a person asked for. Another request to OmniMem Cloud being
    /// under way (a report, a backup) is waited out, not reported.
    fn sync_now(&self, enrolled: Enrolment, state: &Joined) -> Result<Moved> {
        let mut tries = 0;
        loop {
            match self.as_machine(enrolled.clone(), state, |me| me.sync_now()) {
                Err(problem) if problem.is::<Busy>() && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(1));
                }
                done => return done,
            }
        }
    }
}

/// Keep this machine in step for as long as the services run. Until it is
/// enrolled and joined this looks for a file once a minute, and nothing
/// else: no request, no outbox. A sync somebody asks for (`serve_sync`) is
/// done here too, between turns.
pub fn run(engine: &Arc<Engine>, db: &Path, stop: &AtomicBool) {
    let data_dir = crate::data_dir(db);
    if !wait_or_asked(stop, &data_dir, SETTLE) {
        return;
    }
    let store = engine.store();
    let model = model_name();
    let feeds_path = crate::services::feeds_path(db);
    let here = Here {
        store,
        data_dir: &data_dir,
        feeds_path: &feeds_path,
        model: &model,
        embedder: engine.embedder().as_ref(),
    };
    let mut backoff = SOONEST;
    let mut last_said = String::new();
    loop {
        let found = (enrolment(&data_dir), joined(&data_dir));
        let asked = serve_sync(store, &data_dir, || match &found {
            (Ok(Some(enrolled)), Ok(Some(state))) => here.sync_now(enrolled.clone(), state),
            (Ok(None), _) => bail!(NOT_ENROLLED),
            (Ok(Some(_)), Ok(None)) => bail!(NOT_JOINED),
            (Err(problem), _) | (_, Err(problem)) => bail!("{problem:#}"),
        });
        if asked == Some(true) {
            backoff = SOONEST;
            last_said.clear();
        }
        // A request that can't be taken would otherwise be found again at
        // once, for ever.
        let stuck = asked.is_none() && sync_asked(&data_dir);
        let next = match found {
            (Ok(Some(enrolled)), Ok(Some(state))) => {
                match here.as_machine(enrolled, &state, |me| keep_in_step(me, &data_dir, stop)) {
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
        let carry_on = if stuck {
            crate::update::wait(stop, next.max(LOOK_EVERY))
        } else {
            wait_or_asked(stop, &data_dir, next)
        };
        if !carry_on {
            return;
        }
    }
}

/// Ask, push and pull until the relay asks to be asked again, or somebody
/// asks for a sync, which the loop does next.
fn keep_in_step(me: &Telepath, data_dir: &Path, stop: &AtomicBool) -> Result<Duration> {
    let store = me.store;
    let asked = me.turn(HOLD_SECONDS)?;
    if !asked.on {
        return Ok(asked.again);
    }
    // While on, keep pulling (each one held) until it is time to ask again.
    let started = std::time::Instant::now();
    while started.elapsed() < asked.again
        && !stop.load(std::sync::atomic::Ordering::Relaxed)
        && !sync_asked(data_dir)
    {
        let Some(group) = asked.group_id.as_deref() else {
            break;
        };
        me.push(group)?;
        let outbox = store.telepathy_state()?.map_or(0, |s| s.outbox);
        let labels = labels_of(&asked);
        let wait = if outbox == 0 { HOLD_SECONDS } else { 0 };
        match me.pull(group, wait, &labels) {
            // An unheld pull, or one that came back early, is followed by a
            // breath, so a machine never asks more than about once a second.
            Ok(_) => std::thread::sleep(Duration::from_secs(1)),
            // Compacted past this machine: ask again now, and the turn
            // catches up from the snapshot.
            Err(problem) if problem.is::<Behind>() => return Ok(Duration::ZERO),
            Err(problem) => {
                note_stopped(store, &problem);
                return Err(problem);
            }
        }
    }
    Ok(Duration::ZERO)
}

#[cfg(test)]
mod tests;
