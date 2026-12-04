//! Backups kept by OmniMem Cloud, encrypted here before they leave.
//!
//! An enrolled instance whose owner has paid for backups sends one a day, at
//! the time set in the dashboard, and the control plane keeps two months of
//! them. What it keeps it cannot read: a backup is sealed on this machine
//! with a key that is made here and never sent. The owner is shown that key
//! once, as a recovery code, and it is theirs to keep: without it a backup
//! is noise, to them as much as to anyone.
//!
//! What keeps that true:
//!
//! - **The key is made here and stays here** (`<data folder>/cloud/backup.key`,
//!   readable by OmniMem alone). The control plane is told only `key_id`, a
//!   hash that says which key a backup was made with and nothing about it.
//! - **A backup is sealed, not just encrypted.** ChaCha20-Poly1305 in chunks,
//!   each numbered and the last one marked, under a key derived for that one
//!   file. A backup that was changed, cut short or put together from two
//!   others doesn't open.
//! - **What a restore writes is only ever what this key sealed.** The
//!   dashboard can ask this instance to restore one of its own account's
//!   backups (`CLOUD_RESTORE=false` stops that); it cannot make one up.
//! - **A restore takes a backup of what is here first**, into the ordinary
//!   backups folder, so it can be undone.
//!
//! A backup carries the store (every memory, and the reading list) and the
//! settings in force, secrets among them, so a new machine can be set up as
//! the old one was. Settings that describe the machine itself (where the
//! database is, which address and port it listens on, where its certificate
//! files are) are left out, since they would be wrong anywhere else.
//!
//! The work on the store is done by the running OmniMem, which has the real
//! embedder: `omnimem cloud backup now` and `restore` leave a request in the
//! data folder and wait for it.
//!
//! The format:
//!
//! ```text
//! "OMNIBAK1" || salt (32 random bytes)                      the header
//! file key = HKDF-SHA256(salt = salt, ikm = key, info "omnimem-cloud-backup-v1")
//! then chunks of ChaCha20-Poly1305(file key, nonce, aad = header):
//!   64 KiB of gzip(contents) each, the last one shorter (or empty)
//!   nonce = chunk number (8 bytes, big-endian) || 0 0 0 || 1 if last else 0
//!
//! contents = "OMNIMEM-BACKUP-1\n" || length (4 bytes, big-endian)
//!            || settings (JSON object of that length) || the backup JSON
//! ```
//!
//! The protocol is the control plane's `docs/protocol.md`, "Backups".

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::{aead, hkdf};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use omnimem_engine::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::cloud::{Enrolment, answer, enrolment, now, refusal, send_signed};

/// `CLOUD_BACKUP`: false stops an enrolled instance asking about backups.
pub const CLOUD_BACKUP: &str = "CLOUD_BACKUP";
/// `CLOUD_RESTORE`: false refuses a restore asked for from the dashboard.
pub const CLOUD_RESTORE: &str = "CLOUD_RESTORE";

const MAGIC: &[u8; 8] = b"OMNIBAK1";
const INFO: &[u8] = b"omnimem-cloud-backup-v1";
const SALT: usize = 32;
const HEADER: usize = MAGIC.len() + SALT;
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;

/// How often to ask when the control plane doesn't say, and its limits.
const ASK_EVERY: u64 = 60;
const SOONEST: u64 = 15;
const LATEST: u64 = 3600;
/// How often the running OmniMem looks for a request left by the command.
const LOOK_EVERY: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_secs(20);

fn flag(name: &str) -> bool {
    omnimem_core::env::var(name).is_none_or(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "false" | "0" | "no" | "off"
        )
    })
}

/// Whether an enrolled instance asks about backups: yes, unless told not to.
pub fn enabled() -> bool {
    flag(CLOUD_BACKUP)
}

/// Whether the dashboard may ask this instance to restore a backup.
pub fn restore_enabled() -> bool {
    flag(CLOUD_RESTORE)
}

fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("backup.key")
}

fn request_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("backup.request")
}

fn result_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("backup.result")
}

/// A file its owner alone can read, written beside and renamed into place.
fn keep_private(path: &Path, contents: &[u8]) -> Result<()> {
    let folder = path.parent().expect("the file has a folder");
    std::fs::create_dir_all(folder).with_context(|| format!("making {}", folder.display()))?;
    let beside = path.with_extension("new");
    let _ = std::fs::remove_file(&beside);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700));
    }
    let mut file = options
        .open(&beside)
        .with_context(|| format!("writing {}", beside.display()))?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&beside, path).with_context(|| format!("writing {}", path.display()))
}

/// The key backups are sealed with. Never printed, logged or sent: `Debug`
/// gives its id.
#[derive(Clone, PartialEq, Eq)]
pub struct BackupKey([u8; 32]);

impl std::fmt::Debug for BackupKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BackupKey({})", self.id())
    }
}

/// Crockford's base32: no I, L, O or U, so a code survives being read aloud
/// or copied by hand.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn checksum(key: &[u8; 32]) -> [u8; 3] {
    let mut hasher = Sha256::new();
    hasher.update(b"omnimem-cloud-backup-code-v1");
    hasher.update(key);
    let digest = hasher.finalize();
    [digest[0], digest[1], digest[2]]
}

impl BackupKey {
    fn generate() -> Result<Self> {
        let mut key = [0u8; 32];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| anyhow!("could not make a backup key"))?;
        Ok(Self(key))
    }

    /// Which key this is, for the control plane and for error messages: 16
    /// hex digits of a hash, which say nothing about the key itself.
    pub fn id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"omnimem-cloud-backup-key-id-v1");
        hasher.update(self.0);
        hasher.finalize()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// The key as its owner keeps it: 14 groups of four, the last three
    /// bytes a check that it was copied right.
    pub fn code(&self) -> String {
        let mut bytes = self.0.to_vec();
        bytes.extend_from_slice(&checksum(&self.0));
        // 35 bytes are 280 bits: exactly 56 characters of five bits each.
        let mut text = String::new();
        let (mut held, mut bits) = (0u32, 0u32);
        for byte in bytes {
            held = (held << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                if !text.is_empty() && (text.len() + 1).is_multiple_of(5) {
                    text.push('-');
                }
                text.push(ALPHABET[((held >> bits) & 31) as usize] as char);
            }
        }
        text
    }

    /// A key from the code its owner kept, however they typed it: any case,
    /// with or without the hyphens, O for 0 and I or L for 1.
    pub fn from_code(code: &str) -> Result<Self> {
        let mut bytes = Vec::with_capacity(35);
        let (mut held, mut bits, mut count) = (0u32, 0u32, 0usize);
        for c in code.chars() {
            if c == '-' || c.is_whitespace() {
                continue;
            }
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            let value = ALPHABET
                .iter()
                .position(|&a| a as char == c)
                .ok_or_else(|| anyhow!("a recovery code has no {c:?} in it"))?;
            count += 1;
            held = (held << 5) | value as u32;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                bytes.push(((held >> bits) & 0xff) as u8);
            }
        }
        if count != 56 || bytes.len() != 35 {
            bail!("a recovery code is 56 letters and digits, in 14 groups of four");
        }
        let key: [u8; 32] = bytes[..32].try_into().expect("32 of 35 bytes");
        if bytes[32..] != checksum(&key) {
            bail!("that recovery code has a mistake in it: check it against the one you kept");
        }
        Ok(Self(key))
    }
}

/// This instance's backup key, if it has one.
pub fn key(data_dir: &Path) -> Result<Option<BackupKey>> {
    let path = key_path(data_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let bytes = STANDARD
                .decode(text.trim())
                .ok()
                .and_then(|b| <[u8; 32]>::try_from(b).ok())
                .ok_or_else(|| anyhow!("{} is damaged", path.display()))?;
            Ok(Some(BackupKey(bytes)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Make this instance's backup key, or take one from a recovery code (to
/// carry on with the backups of an instance that was lost). An instance
/// that has a key keeps it: a second key would strand the backups made
/// with the first.
pub fn setup(data_dir: &Path, code: Option<&str>) -> Result<BackupKey> {
    let wanted = code.map(BackupKey::from_code).transpose()?;
    if let Some(have) = key(data_dir)? {
        return match wanted {
            Some(wanted) if wanted != have => bail!(
                "this instance already has a backup key, and it isn't that one: `omnimem cloud backup forget-key` first if you mean to replace it"
            ),
            _ => Ok(have),
        };
    }
    let made = match wanted {
        Some(key) => key,
        None => BackupKey::generate()?,
    };
    keep_private(&key_path(data_dir), STANDARD.encode(made.0).as_bytes())?;
    Ok(made)
}

/// Delete this instance's backup key. The backups made with it can then
/// only be opened with the recovery code.
pub fn forget_key(data_dir: &Path) -> Result<bool> {
    match std::fs::remove_file(key_path(data_dir)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn file_key(key: &BackupKey, salt: &[u8]) -> Result<aead::LessSafeKey> {
    let mut derived = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, salt)
        .extract(&key.0)
        .expand(&[INFO], hkdf::HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut derived))
        .map_err(|_| anyhow!("could not derive the backup's key"))?;
    let unbound = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &derived)
        .map_err(|_| anyhow!("could not derive the backup's key"))?;
    Ok(aead::LessSafeKey::new(unbound))
}

fn nonce(chunk: u64, last: bool) -> aead::Nonce {
    let mut bytes = [0u8; 12];
    bytes[..8].copy_from_slice(&chunk.to_be_bytes());
    bytes[11] = u8::from(last);
    aead::Nonce::assume_unique_for_key(bytes)
}

/// Compress and seal a backup.
pub fn seal(key: &BackupKey, backup: &[u8]) -> Result<Vec<u8>> {
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    packed.write_all(backup)?;
    let packed = packed.finish()?;

    let mut out = Vec::with_capacity(HEADER + packed.len() + (packed.len() / CHUNK + 1) * TAG);
    out.extend_from_slice(MAGIC);
    let mut salt = [0u8; SALT];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| anyhow!("could not seal the backup"))?;
    out.extend_from_slice(&salt);
    let header = out.clone();
    let sealing = file_key(key, &salt)?;

    // Always a last chunk, even an empty one: it is what says nothing was cut off.
    let chunks: Vec<&[u8]> = if packed.is_empty() {
        vec![&[]]
    } else {
        packed.chunks(CHUNK).collect()
    };
    let last = chunks.len() - 1;
    for (number, chunk) in chunks.into_iter().enumerate() {
        let mut sealed = chunk.to_vec();
        sealing
            .seal_in_place_append_tag(
                nonce(number as u64, number == last),
                aead::Aad::from(&header),
                &mut sealed,
            )
            .map_err(|_| anyhow!("could not seal the backup"))?;
        out.extend_from_slice(&sealed);
    }
    Ok(out)
}

/// Open a sealed backup. Every failure that isn't about its shape says the
/// same thing, since the reasons can't be told apart: the wrong key, or a
/// backup that isn't as it was sealed.
pub fn open(key: &BackupKey, sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < HEADER + TAG || &sealed[..MAGIC.len()] != MAGIC {
        bail!("that isn't an OmniMem Cloud backup");
    }
    let (header, body) = sealed.split_at(HEADER);
    let opening = file_key(key, &header[MAGIC.len()..])?;
    let chunks: Vec<&[u8]> = body.chunks(CHUNK + TAG).collect();
    let last = chunks.len() - 1;
    let mut packed = Vec::with_capacity(body.len());
    for (number, chunk) in chunks.into_iter().enumerate() {
        let mut buffer = chunk.to_vec();
        let plain = opening
            .open_in_place(
                nonce(number as u64, number == last),
                aead::Aad::from(header),
                &mut buffer,
            )
            .map_err(|_| {
                anyhow!("the backup doesn't open: the recovery code isn't the one it was made with, or the backup is damaged")
            })?;
        packed.extend_from_slice(plain);
    }
    let mut backup = Vec::new();
    flate2::read::GzDecoder::new(packed.as_slice())
        .read_to_end(&mut backup)
        .map_err(|_| anyhow!("the backup opened, but what is inside isn't a backup"))?;
    Ok(backup)
}

const CONTENTS: &[u8] = b"OMNIMEM-BACKUP-1\n";

/// Settings that describe the machine, not the service: a backup leaves
/// them out, and a restore would never set them.
const OF_THE_MACHINE: &[&str] = &[
    "OMNIMEM_DB",
    "OMNIMEM_ENV_FILE",
    "MCP_HOST",
    "MCP_PORT",
    "MCP_TLS_CERT",
    "MCP_TLS_KEY",
    "WIREGUARD_CONFIG_FILE",
    "WIREGUARD_PORT",
    "SCRUB_RULES_FILE",
    "BACKUP_DIR",
];

/// Whether a setting travels in a backup.
pub fn travels(name: &str) -> bool {
    omnimem_core::env::is_setting_name(name) && !OF_THE_MACHINE.contains(&name)
}

/// The settings a backup carries: what the settings file (and, in the
/// desktop app, the keychain) holds, less the machine's own.
fn settings_to_keep() -> BTreeMap<String, String> {
    omnimem_core::env::overlay_values()
        .into_iter()
        .filter(|(name, value)| travels(name) && !value.trim().is_empty())
        .collect()
}

/// A backup's contents: the settings, then the store's backup file as it is.
fn pack(settings: &BTreeMap<String, String>, backup: &[u8]) -> Result<Vec<u8>> {
    let settings = serde_json::to_vec(settings)?;
    let length =
        u32::try_from(settings.len()).map_err(|_| anyhow!("the settings are too large"))?;
    let mut out = Vec::with_capacity(CONTENTS.len() + 4 + settings.len() + backup.len());
    out.extend_from_slice(CONTENTS);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&settings);
    out.extend_from_slice(backup);
    Ok(out)
}

/// What an opened backup holds.
pub struct Contents {
    pub settings: BTreeMap<String, String>,
    /// The store's backup file, as `omnimem import` and a restore read it.
    pub backup: Vec<u8>,
}

fn unpack(contents: &[u8]) -> Result<Contents> {
    let odd = || anyhow!("the backup opened, but what is inside isn't a backup");
    let rest = contents.strip_prefix(CONTENTS).ok_or_else(odd)?;
    let (length, rest) = rest.split_at_checked(4).ok_or_else(odd)?;
    let length = u32::from_be_bytes(length.try_into().expect("four bytes")) as usize;
    let (settings, backup) = rest.split_at_checked(length).ok_or_else(odd)?;
    let settings: BTreeMap<String, String> = serde_json::from_slice(settings).map_err(|_| odd())?;
    Ok(Contents {
        // Whatever the file says, only names that could be settings, and
        // never the machine's own.
        settings: settings
            .into_iter()
            .filter(|(name, _)| travels(name))
            .collect(),
        backup: backup.to_vec(),
    })
}

/// Open a sealed backup file all the way: its settings and its store.
pub fn contents(key: &BackupKey, sealed: &[u8]) -> Result<Contents> {
    unpack(&open(key, sealed)?)
}

/// What the control plane says about this instance's backups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub paid: bool,
    pub due: bool,
    /// A backup the dashboard has asked this instance to restore.
    pub restore: Option<String>,
    part_bytes: usize,
    max_bytes: u64,
    again: Duration,
}

fn ask_again(said: Option<u64>) -> Duration {
    Duration::from_secs(said.unwrap_or(ASK_EVERY).clamp(SOONEST, LATEST))
}

/// A backup's id as the control plane makes them, and nothing that could be
/// more than a path segment.
fn backup_id(text: &str) -> Result<&str> {
    let ok = text.len() <= 64
        && text.starts_with("bkp_")
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        Ok(text)
    } else {
        bail!("{text:?} isn't a backup's id: they look like bkp_ and 24 letters and digits")
    }
}

fn said(response: reqwest::blocking::Response) -> Result<serde_json::Value> {
    if !response.status().is_success() {
        return Err(refusal(response));
    }
    answer(response).ok_or_else(|| anyhow!("OmniMem Cloud's answer wasn't JSON"))
}

/// Ask the control plane where this instance's backups stand.
pub fn ask(enrolment: &Enrolment, key: Option<&BackupKey>) -> Result<Plan> {
    let path = format!("/v1/instances/{}/backups/ask", enrolment.instance_id);
    let body = serde_json::to_vec(&serde_json::json!({ "key_id": key.map(BackupKey::id) }))?;
    let said = said(send_signed(enrolment, reqwest::Method::POST, &path, body)?)?;
    let restore = said["restore"]["backup_id"]
        .as_str()
        .map(backup_id)
        .transpose()?
        .map(str::to_owned);
    Ok(Plan {
        paid: said["paid"].as_bool().unwrap_or(false),
        due: said["due"].as_bool().unwrap_or(false),
        restore,
        // Whatever it says, a part is between 1 and 64 MiB.
        part_bytes: (said["part_bytes"].as_u64().unwrap_or(16 << 20)).clamp(1 << 20, 64 << 20)
            as usize,
        max_bytes: said["max_bytes"].as_u64().unwrap_or(100 << 20),
        again: ask_again(said["ask_again_seconds"].as_u64()),
    })
}

/// A backup OmniMem Cloud holds for this account.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Stored {
    pub id: String,
    pub instance_id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
    pub size: u64,
    pub parts: u32,
    pub key_id: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub memories: Option<u64>,
}

/// The backups OmniMem Cloud holds for this instance's account, newest first.
pub fn list(enrolment: &Enrolment) -> Result<Vec<Stored>> {
    let path = format!("/v1/instances/{}/backups", enrolment.instance_id);
    let said = said(send_signed(
        enrolment,
        reqwest::Method::GET,
        &path,
        Vec::new(),
    )?)?;
    let stored: Vec<Stored> = serde_json::from_value(said["backups"].clone())
        .map_err(|_| anyhow!("OmniMem Cloud's answer has no list of backups in it"))?;
    for one in &stored {
        backup_id(&one.id)?;
    }
    Ok(stored)
}

/// Delete one backup from OmniMem Cloud, for good.
pub fn delete(enrolment: &Enrolment, id: &str) -> Result<()> {
    let path = format!(
        "/v1/instances/{}/backups/{}",
        enrolment.instance_id,
        backup_id(id)?
    );
    said(send_signed(
        enrolment,
        reqwest::Method::DELETE,
        &path,
        Vec::new(),
    )?)
    .map(|_| ())
}

/// What became of a backup that was sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    pub id: String,
    pub bytes: u64,
    pub memories: u64,
}

/// The store as a backup file's bytes, and how many records it holds. Made
/// by the engine's own backup, into its backups folder, and taken away again.
fn dump(engine: &Engine) -> Result<(Vec<u8>, u64)> {
    let name = format!("cloud_upload_{}_{}.json", std::process::id(), now());
    let path = engine.config().backup_dir.join(&name);
    let made = engine
        .dump_to_file_with_feeds(Some(&name), true)
        .map_err(|e| anyhow!("making the backup: {e}"))?;
    let read = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    if made["status"] == "error" {
        bail!(
            "making the backup: {}",
            made["message"].as_str().unwrap_or("it failed")
        );
    }
    let bytes = read.with_context(|| format!("reading {}", path.display()))?;
    Ok((bytes, made["total_keys"].as_u64().unwrap_or(0)))
}

/// Make a backup, seal it and send it.
pub fn back_up(
    engine: &Engine,
    enrolment: &Enrolment,
    key: &BackupKey,
    plan: &Plan,
) -> Result<Sent> {
    let (store, memories) = dump(engine)?;
    let plain = pack(&settings_to_keep(), &store)?;
    drop(store);
    let sealed = seal(key, &plain)?;
    drop(plain);
    let size = sealed.len() as u64;
    if size > plan.max_bytes {
        bail!(
            "the backup is {} MB sealed, and OmniMem Cloud takes up to {} MB",
            size >> 20,
            plan.max_bytes >> 20
        );
    }
    let parts: Vec<&[u8]> = sealed.chunks(plan.part_bytes).collect();
    let base = format!("/v1/instances/{}/backups", enrolment.instance_id);
    let begin = serde_json::to_vec(&serde_json::json!({
        "size": size,
        "parts": parts.len(),
        "key_id": key.id(),
        "version": env!("CARGO_PKG_VERSION"),
        "memories": memories,
    }))?;
    let began = said(send_signed(enrolment, reqwest::Method::POST, &base, begin)?)?;
    let id = backup_id(
        began["backup_id"]
            .as_str()
            .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no backup id"))?,
    )?
    .to_owned();
    for (number, part) in parts.iter().enumerate() {
        let path = format!("{base}/{id}/parts/{number}");
        said(send_signed(
            enrolment,
            reqwest::Method::PUT,
            &path,
            part.to_vec(),
        )?)
        .with_context(|| format!("sending part {} of {}", number + 1, parts.len()))?;
    }
    said(send_signed(
        enrolment,
        reqwest::Method::POST,
        &format!("{base}/{id}/complete"),
        b"{}".to_vec(),
    )?)?;
    Ok(Sent {
        id,
        bytes: size,
        memories,
    })
}

/// Fetch a backup as it is held: sealed. For restoring, and for keeping a
/// copy of one's own.
pub fn fetch(enrolment: &Enrolment, id: &str) -> Result<(Stored, Vec<u8>)> {
    let id = backup_id(id)?;
    let stored = list(enrolment)?
        .into_iter()
        .find(|one| one.id == id)
        .ok_or_else(|| anyhow!("OmniMem Cloud has no backup {id} for this account"))?;
    let mut sealed = Vec::with_capacity(stored.size as usize);
    for number in 0..stored.parts {
        let path = format!(
            "/v1/instances/{}/backups/{id}/parts/{number}",
            enrolment.instance_id
        );
        let response = send_signed(enrolment, reqwest::Method::GET, &path, Vec::new())?;
        if !response.status().is_success() {
            return Err(refusal(response));
        }
        sealed.extend_from_slice(&response.bytes().context("fetching the backup")?);
    }
    Ok((stored, sealed))
}

/// Fetch a backup, open it and restore it, after backing up what is here.
/// Says how many records the restore wrote.
pub fn restore(engine: &Engine, enrolment: &Enrolment, key: &BackupKey, id: &str) -> Result<u64> {
    let (stored, sealed) = fetch(enrolment, id)?;
    if stored.key_id != key.id() {
        bail!(
            "backup {id} was made with another recovery code (key {}), and this instance has key {}: `omnimem cloud backup setup --code` takes the right one",
            stored.key_id,
            key.id()
        );
    }
    let records = restore_sealed(engine, key, &sealed)?;
    info!(backup = %id, "restored a backup from OmniMem Cloud");
    Ok(records)
}

/// Open a sealed backup and restore its store, after backing up what is
/// here. Its settings are not touched: those are applied by the command, on
/// the machine, when asked.
pub fn restore_sealed(engine: &Engine, key: &BackupKey, sealed: &[u8]) -> Result<u64> {
    let plain = contents(key, sealed)?.backup;

    // What is here now, first, where every other backup of this store goes.
    let before = format!("before_cloud_restore_{}.json", now());
    let kept = engine
        .dump_to_file_with_feeds(Some(&before), true)
        .map_err(|e| anyhow!("backing up before the restore: {e}"))?;
    if kept["status"] == "error" {
        bail!("couldn't back up what is here first, so nothing was restored");
    }

    let name = format!("cloud_restore_{}_{}.json", std::process::id(), now());
    let path = engine.config().backup_dir.join(&name);
    std::fs::write(&path, &plain).with_context(|| format!("writing {}", path.display()))?;
    let restored = engine.restore_from_file(&name, false);
    let _ = std::fs::remove_file(&path);
    let restored = restored.map_err(|e| anyhow!("restoring: {e}"))?;
    if restored["status"] != "restored" {
        bail!(
            "restoring: {}",
            restored["message"].as_str().unwrap_or("it failed")
        );
    }
    info!(before = %before, "what was here before the restore is kept");
    Ok(restored["restored_keys"].as_u64().unwrap_or(0))
}

/// Tell the control plane what became of a restore it asked for. Counts
/// only: it has no field a memory could travel in.
fn restored(enrolment: &Enrolment, id: &str, ok: bool, memories: u64) -> Result<()> {
    let path = format!("/v1/instances/{}/backups/restored", enrolment.instance_id);
    let body = serde_json::to_vec(
        &serde_json::json!({ "backup_id": id, "ok": ok, "memories": memories }),
    )?;
    said(send_signed(enrolment, reqwest::Method::POST, &path, body)?).map(|_| ())
}

/// What `omnimem cloud backup now` and `restore` leave for the running
/// OmniMem, and what it leaves in answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    /// `backup` or `restore`.
    pub action: String,
    #[serde(default)]
    pub backup_id: Option<String>,
    /// A sealed backup file on this machine to restore, instead of one held
    /// by OmniMem Cloud.
    #[serde(default)]
    pub file: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub id: String,
    pub ok: bool,
    pub message: String,
}

/// Ask the running OmniMem to back up now, or to restore a backup, and wait
/// for it. `said` is told when it has been picked up.
pub fn request(
    data_dir: &Path,
    action: &str,
    backup: Option<&str>,
    file: Option<&Path>,
    mut said: impl FnMut(&str),
) -> Result<Outcome> {
    let mut random = [0u8; 8];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| anyhow!("could not make a request"))?;
    let request = Request {
        id: random.iter().map(|b| format!("{b:02x}")).collect(),
        action: action.to_owned(),
        backup_id: backup.map(backup_id).transpose()?.map(str::to_owned),
        file: file.map(Path::to_path_buf),
    };
    let _ = std::fs::remove_file(result_path(data_dir));
    keep_private(&request_path(data_dir), &serde_json::to_vec(&request)?)?;

    // Picked up within a few looks, or nobody is looking.
    let mut waited = Duration::ZERO;
    while request_path(data_dir).exists() {
        if waited > LOOK_EVERY * 8 {
            let _ = std::fs::remove_file(request_path(data_dir));
            bail!(
                "nothing picked that up: OmniMem has to be running, and from 7.2 on (with CLOUD_BACKUP not switched off)"
            );
        }
        std::thread::sleep(Duration::from_secs(1));
        waited += Duration::from_secs(1);
    }
    said("OmniMem has started on it.");
    // A large store takes a while to seal, send or restore.
    for _ in 0..3600 {
        if let Ok(text) = std::fs::read_to_string(result_path(data_dir))
            && let Ok(outcome) = serde_json::from_str::<Outcome>(&text)
            && outcome.id == request.id
        {
            let _ = std::fs::remove_file(result_path(data_dir));
            return Ok(outcome);
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    bail!("OmniMem took it up an hour ago and hasn't said how it went: see its log")
}

/// Take a request the command left, if there is one.
fn take_request(data_dir: &Path) -> Option<Request> {
    let path = request_path(data_dir);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_str(&text).ok()
}

fn answer_request(data_dir: &Path, id: &str, done: Result<String>) {
    let outcome = match done {
        Ok(message) => Outcome {
            id: id.to_owned(),
            ok: true,
            message,
        },
        Err(problem) => Outcome {
            id: id.to_owned(),
            ok: false,
            message: format!("{problem:#}"),
        },
    };
    if let Ok(bytes) = serde_json::to_vec(&outcome) {
        let _ = keep_private(&result_path(data_dir), &bytes);
    }
}

fn need_key(data_dir: &Path) -> Result<BackupKey> {
    key(data_dir)?.ok_or_else(|| {
        anyhow!("this instance has no backup key yet: `omnimem cloud backup setup` makes one")
    })
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// Do what the command asked, as the running OmniMem.
fn serve_request(
    engine: &Engine,
    data_dir: &Path,
    enrolment: Option<&Enrolment>,
    request: &Request,
) -> Result<String> {
    let key = need_key(data_dir)?;
    let after = "What was here before is in the backups folder, as before_cloud_restore_….json.";
    // A file needs no control plane: this is how a machine that was never
    // enrolled takes a backup its owner downloaded.
    if request.action == "restore"
        && let Some(file) = &request.file
    {
        let sealed = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
        let records = restore_sealed(engine, &key, &sealed)?;
        return Ok(format!(
            "Restored {records} records from {}. {after}",
            file.display()
        ));
    }
    let enrolment =
        enrolment.ok_or_else(|| anyhow!("this instance isn't enrolled with OmniMem Cloud"))?;
    match request.action.as_str() {
        "backup" => {
            let plan = ask(enrolment, Some(&key))?;
            if !plan.paid {
                bail!("backups aren't paid for on this instance: switch them on in the dashboard");
            }
            let sent = back_up(engine, enrolment, &key, &plan)?;
            Ok(format!(
                "Backed up {} records, {} sealed, as {}.",
                sent.memories,
                megabytes(sent.bytes),
                sent.id
            ))
        }
        "restore" => {
            let id = request
                .backup_id
                .as_deref()
                .ok_or_else(|| anyhow!("which backup?"))?;
            let records = restore(engine, enrolment, &key, id)?;
            Ok(format!("Restored {records} records from {id}. {after}"))
        }
        other => bail!("this OmniMem doesn't know how to {other}"),
    }
}

/// Ask the control plane once, and do what is due: a backup, or a restore
/// the dashboard asked for. Says how long to wait before asking again.
fn turn(engine: &Engine, data_dir: &Path, enrolment: &Enrolment) -> Result<(String, Duration)> {
    let key = key(data_dir)?;
    let plan = ask(enrolment, key.as_ref())?;
    let Some(key) = key else {
        let note = if plan.paid {
            "backups are paid for, but this instance has no backup key: run `omnimem cloud backup setup` and keep the code it prints"
        } else {
            ""
        };
        return Ok((note.into(), plan.again));
    };
    if let Some(id) = &plan.restore {
        if !restore_enabled() {
            restored(enrolment, id, false, 0)?;
            return Ok((
                format!(
                    "the dashboard asked for a restore of {id}, and CLOUD_RESTORE=false refuses it"
                ),
                plan.again,
            ));
        }
        return match restore(engine, enrolment, &key, id) {
            Ok(records) => {
                restored(enrolment, id, true, records)?;
                Ok((
                    format!("restored {records} records from {id}, as the dashboard asked"),
                    Duration::from_secs(SOONEST),
                ))
            }
            Err(problem) => {
                // Told once, so it isn't tried again every time it asks.
                restored(enrolment, id, false, 0)?;
                Err(problem.context(format!("restoring {id}")))
            }
        };
    }
    if plan.paid && plan.due {
        let sent = back_up(engine, enrolment, &key, &plan)?;
        return Ok((
            format!(
                "backed up {} records to OmniMem Cloud, {} sealed",
                sent.memories,
                megabytes(sent.bytes)
            ),
            plan.again,
        ));
    }
    Ok((String::new(), plan.again))
}

/// The settings panel's way to all of this: its Backups page, run inside
/// the same process as the services, with the same engine.
pub struct ForPanel {
    engine: Arc<Engine>,
    data_dir: PathBuf,
}

impl ForPanel {
    pub fn new(engine: Arc<Engine>, data_dir: PathBuf) -> Self {
        Self { engine, data_dir }
    }

    fn enrolled(&self) -> Result<Enrolment, String> {
        enrolment(&self.data_dir)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "This OmniMem isn't enrolled with OmniMem Cloud.".to_owned())
    }

    fn key(&self) -> Result<BackupKey, String> {
        need_key(&self.data_dir).map_err(|e| format!("{e:#}"))
    }
}

/// An error as the page shows it.
fn words<T>(done: Result<T>) -> Result<T, String> {
    done.map_err(|problem| format!("{problem:#}"))
}

impl omnimem_settings::CloudBackups for ForPanel {
    fn status(&self) -> Result<omnimem_settings::CloudBackupsStatus, String> {
        Ok(omnimem_settings::CloudBackupsStatus {
            enrolled: words(enrolment(&self.data_dir))?.is_some(),
            key_ready: words(key(&self.data_dir))?.is_some(),
        })
    }

    fn make_key(&self, code: Option<&str>) -> Result<String, String> {
        words(setup(&self.data_dir, code)).map(|key| key.code())
    }

    fn recovery_code(&self) -> Result<String, String> {
        self.key().map(|key| key.code())
    }

    fn list(&self) -> Result<Vec<omnimem_settings::CloudBackupRow>, String> {
        let enrolment = self.enrolled()?;
        let mine = self.key()?.id();
        Ok(words(list(&enrolment))?
            .into_iter()
            .map(|one| omnimem_settings::CloudBackupRow {
                created_at: one.created_at,
                expires_at: one.expires_at,
                bytes: one.size,
                records: one.memories,
                from: (one.instance_id != enrolment.instance_id)
                    .then(|| one.label.unwrap_or(one.instance_id)),
                opens: one.key_id == mine,
                id: one.id,
            })
            .collect())
    }

    fn back_up(&self) -> Result<String, String> {
        let enrolment = self.enrolled()?;
        let key = self.key()?;
        let plan = words(ask(&enrolment, Some(&key)))?;
        if !plan.paid {
            return Err(
                "Backups aren't paid for on this instance: switch them on in the OmniMem Cloud dashboard."
                    .to_owned(),
            );
        }
        let sent = words(back_up(&self.engine, &enrolment, &key, &plan))?;
        Ok(format!(
            "Backed up {} records to OmniMem Cloud, {} sealed.",
            sent.memories,
            megabytes(sent.bytes)
        ))
    }

    fn restore(&self, id: &str) -> Result<omnimem_settings::CloudRestored, String> {
        let enrolment = self.enrolled()?;
        let key = self.key()?;
        let (stored, sealed) = words(fetch(&enrolment, id))?;
        if stored.key_id != key.id() {
            return Err("That backup was sealed with another recovery code.".to_owned());
        }
        // Opened for its settings first, so nothing is restored from a
        // backup that doesn't open.
        let settings = words(contents(&key, &sealed))?.settings;
        let records = words(restore_sealed(&self.engine, &key, &sealed))?;
        Ok(omnimem_settings::CloudRestored { records, settings })
    }

    fn download(&self, id: &str) -> Result<Vec<u8>, String> {
        words(fetch(&self.enrolled()?, id)).map(|(_, sealed)| sealed)
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        words(delete(&self.enrolled()?, id))
    }
}

/// Keep backups going for as long as the services run. Costs a look for a
/// file every few seconds, and sends nothing until the instance is enrolled.
pub fn run(engine: &Arc<Engine>, db: &Path, stop: &AtomicBool) {
    let data_dir = crate::data_dir(db);
    if !crate::update::wait(stop, SETTLE) {
        return;
    }
    let mut last_problem = String::new();
    let mut ask_in = Duration::ZERO;
    loop {
        let enrolled = enrolment(&data_dir).ok().flatten();
        if let Some(request) = take_request(&data_dir) {
            let done = serve_request(engine, &data_dir, enrolled.as_ref(), &request);
            if let Err(problem) = &done {
                warn!("OmniMem Cloud backups: {problem:#}");
            }
            answer_request(&data_dir, &request.id, done);
        }
        if ask_in.is_zero() {
            ask_in = match &enrolled {
                None => Duration::from_secs(60),
                Some(enrolment) => match turn(engine, &data_dir, enrolment) {
                    Ok((note, again)) => {
                        if !note.is_empty() && note != last_problem {
                            info!("OmniMem Cloud backups: {note}");
                        }
                        last_problem = note;
                        again
                    }
                    Err(problem) => {
                        let line = format!("{problem:#}");
                        if line != last_problem {
                            warn!("OmniMem Cloud backups: {line}");
                        }
                        last_problem = line;
                        Duration::from_secs(ASK_EVERY)
                    }
                },
            };
        }
        let nap = ask_in.min(LOOK_EVERY);
        ask_in -= nap;
        if !crate::update::wait(stop, nap) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_of(byte: u8) -> BackupKey {
        BackupKey([byte; 32])
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omnimem-cloud-backup-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_recovery_code_is_the_key_and_survives_being_typed_badly() {
        let key = BackupKey::generate().unwrap();
        let code = key.code();
        assert_eq!(code.len(), 56 + 13, "{code}");
        assert_eq!(code.split('-').count(), 14);
        assert!(code.split('-').all(|group| group.len() == 4));
        assert!(BackupKey::from_code(&code).unwrap() == key);

        // Lower case, no hyphens, spaces, and the letters people write for digits.
        let typed = code
            .to_ascii_lowercase()
            .replace('-', " ")
            .replace('0', "o")
            .replace('1', "l");
        assert!(BackupKey::from_code(&typed).unwrap() == key);

        // One character wrong is caught, not taken for another key.
        let mut wrong: Vec<char> = code.chars().collect();
        wrong[0] = if wrong[0] == 'A' { 'B' } else { 'A' };
        let wrong: String = wrong.into_iter().collect();
        let problem = BackupKey::from_code(&wrong).unwrap_err().to_string();
        assert!(problem.contains("mistake"), "{problem}");
        assert!(BackupKey::from_code("ABCD-EFGH").is_err());
        assert!(BackupKey::from_code(&code.replace('-', "!")).is_err());
        // Its id says which key it is and is not the key.
        assert_eq!(key.id().len(), 16);
        assert!(!code.to_ascii_lowercase().contains(&key.id()));
        assert_eq!(format!("{key:?}"), format!("BackupKey({})", key.id()));
    }

    #[test]
    fn a_sealed_backup_opens_with_its_key_and_no_other() {
        let key = key_of(7);
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 17] {
            // Random, so it doesn't compress into a single chunk.
            let mut backup = vec![0u8; size];
            SystemRandom::new().fill(&mut backup).unwrap();
            let sealed = seal(&key, &backup).unwrap();
            assert!(sealed.starts_with(MAGIC));
            assert!(open(&key, &sealed).unwrap() == backup, "{size}");
            let problem = open(&key_of(8), &sealed).unwrap_err().to_string();
            assert!(problem.contains("doesn't open"), "{problem}");
        }
        // The same backup never seals to the same bytes, and nothing of it shows.
        let backup = br#"{"data":{"mem:episodic:1":"the launch codes"}}"#.repeat(50);
        let (one, two) = (seal(&key, &backup).unwrap(), seal(&key, &backup).unwrap());
        assert_ne!(one, two);
        assert!(!one.windows(6).any(|w| w == b"launch"));
        assert!(one.len() < backup.len(), "it is compressed first");
    }

    #[test]
    fn a_backup_that_was_changed_cut_short_or_spliced_does_not_open() {
        let key = key_of(3);
        let mut backup = vec![0u8; 3 * CHUNK + 100];
        SystemRandom::new().fill(&mut backup).unwrap();
        let sealed = seal(&key, &backup).unwrap();
        let step = CHUNK + TAG;
        assert!(sealed.len() > HEADER + 3 * step);

        let mut flipped = sealed.clone();
        *flipped.last_mut().unwrap() ^= 1;
        assert!(open(&key, &flipped).is_err());
        let mut header = sealed.clone();
        header[MAGIC.len()] ^= 1;
        assert!(open(&key, &header).is_err());

        // Cut at a chunk's edge: every chunk left is whole, and it still fails.
        assert!(open(&key, &sealed[..HEADER + 2 * step]).is_err());
        assert!(open(&key, &sealed[..sealed.len() - 5]).is_err());
        // Two chunks swapped, and one dropped from the middle.
        let mut swapped = sealed.clone();
        let (a, b) = (HEADER, HEADER + step);
        let first = swapped[a..a + step].to_vec();
        swapped.copy_within(b..b + step, a);
        swapped[b..b + step].copy_from_slice(&first);
        assert!(open(&key, &swapped).is_err());
        let mut dropped = sealed[..HEADER + step].to_vec();
        dropped.extend_from_slice(&sealed[HEADER + 2 * step..]);
        assert!(open(&key, &dropped).is_err());
        // A chunk from another backup made with the same key.
        let other = seal(&key, &backup).unwrap();
        let mut spliced = sealed.clone();
        spliced[a..a + step].copy_from_slice(&other[a..a + step]);
        assert!(open(&key, &spliced).is_err());

        assert!(open(&key, b"not a backup at all, just some bytes").is_err());
        assert!(open(&key, &sealed).unwrap() == backup);
    }

    #[test]
    fn a_backup_carries_its_settings_but_never_the_machines_own() {
        let key = key_of(5);
        let settings: BTreeMap<String, String> = [
            ("MCP_AUTH_TOKEN", "a-token"),
            ("ANTHROPIC_API_KEY", "a-key"),
            ("RSS_ENABLED", "true"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let store = br#"{"data":{"mem:episodic:1":{"content":"x"}},"feeds":[]}"#;
        let sealed = seal(&key, &pack(&settings, store).unwrap()).unwrap();
        let opened = contents(&key, &sealed).unwrap();
        assert_eq!(opened.settings, settings);
        assert_eq!(opened.backup, store);
        // Sealed, so neither a secret nor a setting's name shows.
        for hidden in [&b"a-token"[..], b"MCP_AUTH_TOKEN", b"episodic"] {
            assert!(!sealed.windows(hidden.len()).any(|w| w == hidden));
        }

        // A file that names the machine's own settings, or something that
        // isn't a setting at all, doesn't get them through.
        let mut sly = settings.clone();
        for name in [
            "OMNIMEM_DB",
            "MCP_HOST",
            "MCP_PORT",
            "MCP_TLS_KEY",
            "lower",
            "PATH=x",
            "",
        ] {
            sly.insert(name.to_owned(), "/somewhere/else".to_owned());
        }
        let opened = contents(&key, &seal(&key, &pack(&sly, store).unwrap()).unwrap()).unwrap();
        assert_eq!(opened.settings, settings);
        assert!(travels("MCP_AUTH_TOKEN") && travels("OAUTH_ADMIN_PASSWORD"));
        assert!(!travels("OMNIMEM_DB") && !travels("WIREGUARD_CONFIG_FILE"));

        // Sealed bytes that aren't this shape inside are refused, not guessed at.
        assert!(contents(&key, &seal(&key, store).unwrap()).is_err());
        let short = seal(&key, b"OMNIMEM-BACKUP-1\n\x00\x00\x10\x00{}").unwrap();
        assert!(contents(&key, &short).is_err());
    }

    #[test]
    fn an_instance_keeps_the_key_it_has() {
        let dir = scratch("key");
        assert!(key(&dir).unwrap().is_none());
        let made = setup(&dir, None).unwrap();
        assert!(
            setup(&dir, None).unwrap() == made,
            "asked again, the same key"
        );
        assert!(key(&dir).unwrap() == Some(made.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(key_path(&dir))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Its own code is taken; another's is refused, not swapped in.
        assert!(setup(&dir, Some(&made.code())).unwrap() == made);
        let other = BackupKey::generate().unwrap();
        let problem = setup(&dir, Some(&other.code())).unwrap_err().to_string();
        assert!(problem.contains("already has a backup key"), "{problem}");
        assert!(key(&dir).unwrap() == Some(made));

        // A new instance takes the code of the one it replaces.
        assert!(forget_key(&dir).unwrap());
        assert!(!forget_key(&dir).unwrap());
        assert!(setup(&dir, Some(&other.code())).unwrap() == other);
        std::fs::write(key_path(&dir), "not a key").unwrap();
        assert!(key(&dir).is_err(), "never silently replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_backups_id_goes_into_a_path() {
        assert!(backup_id("bkp_0a1b2c3d4e5f6g7h8j9k0m1n").is_ok());
        for bad in [
            "",
            "bkp_../../x",
            "inst_abc",
            "bkp_ABC",
            "bkp_a/b",
            "bkp_a?x=1",
        ] {
            assert!(backup_id(bad).is_err(), "{bad}");
        }
        assert_eq!(ask_again(None), Duration::from_secs(60));
        assert_eq!(ask_again(Some(1)), Duration::from_secs(15));
        assert_eq!(ask_again(Some(u64::MAX)), Duration::from_secs(3600));
    }

    #[test]
    fn a_request_is_taken_once_and_answered_by_its_id() {
        let dir = scratch("request");
        assert!(take_request(&dir).is_none());
        let request = Request {
            id: "abc".into(),
            action: "backup".into(),
            backup_id: None,
            file: None,
        };
        keep_private(&request_path(&dir), &serde_json::to_vec(&request).unwrap()).unwrap();
        assert_eq!(take_request(&dir), Some(request));
        assert!(take_request(&dir).is_none());
        answer_request(&dir, "abc", Err(anyhow!("no key")));
        let outcome: Outcome =
            serde_json::from_str(&std::fs::read_to_string(result_path(&dir)).unwrap()).unwrap();
        assert_eq!(
            outcome,
            Outcome {
                id: "abc".into(),
                ok: false,
                message: "no key".into()
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backups_and_dashboard_restores_are_on_unless_switched_off() {
        let _env = crate::TestEnv::set(&[(CLOUD_BACKUP, None), (CLOUD_RESTORE, None)]);
        assert!(enabled() && restore_enabled());
        drop(_env);
        let _env = crate::TestEnv::set(&[
            (CLOUD_BACKUP, Some("false".as_ref())),
            (CLOUD_RESTORE, Some("off".as_ref())),
        ]);
        assert!(!enabled() && !restore_enabled());
    }
}
