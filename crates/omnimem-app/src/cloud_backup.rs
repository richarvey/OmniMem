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

use crate::cloud::{
    Enrolment, Via, answer, enrolment, keep_private, now, refusal, send_signed, send_signed_via,
};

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

/// Settings that describe the machine, not the service: where its files
/// and folders are, the addresses it listens on and is reached at, and
/// where other programs keep theirs. A backup leaves them out, and a
/// restore never sets them, since they would be wrong anywhere else.
const OF_THE_MACHINE: &[&str] = &[
    "OMNIMEM_DB",
    "OMNIMEM_ENV_FILE",
    "MCP_HOST",
    "MCP_PORT",
    "MCP_TLS_CERT",
    "MCP_TLS_KEY",
    "MCP_ACME_DOMAIN",
    "MCP_ACME_ROOT",
    "ADMIN_TRUSTED_PROXIES",
    "WIREGUARD_CONFIG_FILE",
    "WIREGUARD_PORT",
    "SCRUB_RULES_FILE",
    "BACKUP_DIR",
    "SKILL_EXPORT_DIR",
    "FEEDS_CONFIG_PATH",
    "HF_HOME",
    "HF_HUB_CACHE",
    "DAYDREAM_CORRECTION_LEXICON",
    // Where each client keeps its sessions and settings on this machine.
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "VIBE_HOME",
    "VIBE_SESSION_LOGGING__SAVE_DIR",
    "HERMES_HOME",
    "OPENCODE_DB",
    "VSCODE_APPDATA",
    "VSCODE_PORTABLE",
    "OD_DATA_DIR",
];

/// Whether a setting travels in a backup.
pub fn travels(name: &str) -> bool {
    omnimem_core::env::is_setting_name(name) && !OF_THE_MACHINE.contains(&name)
}

/// Whether a setting's value travels: `EMBEDDING_MODEL` can name a model on
/// Hugging Face, which does, or a folder on this machine, which doesn't.
fn value_travels(name: &str, value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    if name == "EMBEDDING_MODEL" {
        let local = value.starts_with(['/', '.', '~', '\\'])
            || value.as_bytes().get(1) == Some(&b':')
            || Path::new(value).exists();
        return !local;
    }
    true
}

/// Where a backup's settings are read from, at the time it is made: the
/// settings file and the keychain as they are now, edits since the start
/// included. The services give one when they have a settings file.
pub type SettingsNow = Arc<dyn Fn() -> Option<BTreeMap<String, String>> + Send + Sync>;

/// The settings a backup carries: the settings file and (in the desktop
/// app) the keychain as they are now, or as they were at the start when
/// there is no reading them again, with what the environment sets on top
/// (Docker's `-e`, systemd's `Environment=`), for OmniMem's own settings
/// only. Less the machine's own.
fn settings_to_keep(now: Option<&SettingsNow>) -> BTreeMap<String, String> {
    use omnimem_core::env::{Source, source, var};
    let mut values = now
        .and_then(|now| now())
        .unwrap_or_else(omnimem_core::env::overlay_values);
    for name in omnimem_settings::setting_names() {
        if source(name) == Source::Environment
            && let Some(value) = var(name)
        {
            values.insert(name.to_owned(), value);
        }
    }
    values
        .into_iter()
        .filter(|(name, value)| travels(name) && value_travels(name, value))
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
    let ok = (5..=64).contains(&text.len())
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
        // Whatever it says, a part is between 1 and 64 MiB; 8 unless it says.
        part_bytes: (said["part_bytes"].as_u64().unwrap_or(8 << 20)).clamp(1 << 20, 64 << 20)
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
    let name = unique_name("cloud_upload");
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
    settings: Option<&SettingsNow>,
) -> Result<Sent> {
    let _one_at_a_time = working();
    let (store, memories) = dump(engine)?;
    let plain = pack(&settings_to_keep(settings), &store)?;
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
        said(send_signed_via(
            Via::Transfer,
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

/// The most a backup fetched from OmniMem Cloud may be, and the most parts
/// it may come in, whatever its listing says: well beyond what it keeps.
const MAX_FETCH_BYTES: u64 = 512 << 20;
const MAX_FETCH_PARTS: u32 = 1024;

/// What OmniMem Cloud's listing says of one backup.
fn find(enrolment: &Enrolment, id: &str) -> Result<Stored> {
    let id = backup_id(id)?;
    list(enrolment)?
        .into_iter()
        .find(|one| one.id == id)
        .ok_or_else(|| anyhow!("OmniMem Cloud has no backup {id} for this account"))
}

/// A backup's parts, fetched and joined: sealed, and exactly as long as its
/// listing says, which is checked against limits before anything is kept.
fn fetch_parts(enrolment: &Enrolment, stored: &Stored) -> Result<Vec<u8>> {
    let id = backup_id(&stored.id)?;
    if stored.parts == 0 || stored.parts > MAX_FETCH_PARTS {
        bail!(
            "OmniMem Cloud lists backup {id} in {} parts, which can't be right",
            stored.parts
        );
    }
    if stored.size > MAX_FETCH_BYTES {
        bail!(
            "OmniMem Cloud lists backup {id} as {} MB, more than a backup can be",
            stored.size >> 20
        );
    }
    let mut sealed = Vec::new();
    sealed
        .try_reserve_exact(stored.size as usize)
        .map_err(|_| {
            anyhow!(
                "there isn't the memory to fetch a {} MB backup",
                stored.size >> 20
            )
        })?;
    for number in 0..stored.parts {
        let path = format!(
            "/v1/instances/{}/backups/{id}/parts/{number}",
            enrolment.instance_id
        );
        let response = send_signed_via(
            Via::Transfer,
            enrolment,
            reqwest::Method::GET,
            &path,
            Vec::new(),
        )?;
        if !response.status().is_success() {
            return Err(refusal(response));
        }
        // Never more than is left of what the listing promised, and one byte
        // over to tell a part that is too long.
        let room = stored.size - sealed.len() as u64;
        response
            .take(room + 1)
            .read_to_end(&mut sealed)
            .context("fetching the backup")?;
        if sealed.len() as u64 > stored.size {
            bail!(
                "part {} of backup {id} is longer than the backup",
                number + 1
            );
        }
    }
    if sealed.len() as u64 != stored.size {
        bail!(
            "backup {id} came back {} bytes short",
            stored.size - sealed.len() as u64
        );
    }
    Ok(sealed)
}

/// Fetch a backup as it is held: sealed. For keeping a copy of one's own,
/// which needs no key.
pub fn fetch(enrolment: &Enrolment, id: &str) -> Result<(Stored, Vec<u8>)> {
    let stored = find(enrolment, id)?;
    let sealed = fetch_parts(enrolment, &stored)?;
    Ok((stored, sealed))
}

/// Fetch a backup this key opens, refusing one sealed with another before
/// any of it is fetched.
pub fn fetch_for_key(
    enrolment: &Enrolment,
    id: &str,
    key: &BackupKey,
) -> Result<(Stored, Vec<u8>)> {
    let stored = find(enrolment, id)?;
    if stored.key_id != key.id() {
        bail!(
            "backup {id} was made with another recovery code (key {}), and this instance has key {}: `omnimem cloud backup setup --code` takes the right one",
            stored.key_id,
            key.id()
        );
    }
    let sealed = fetch_parts(enrolment, &stored)?;
    Ok((stored, sealed))
}

/// Fetch a backup, open it and restore it, after backing up what is here.
/// Says how many records the restore wrote.
pub fn restore(engine: &Engine, enrolment: &Enrolment, key: &BackupKey, id: &str) -> Result<u64> {
    let (_, sealed) = fetch_for_key(enrolment, id, key)?;
    let records = restore_sealed(engine, key, &sealed)?;
    info!(backup = %id, "restored a backup from OmniMem Cloud");
    Ok(records)
}

/// One backup or restore at a time in this process: the scheduled ones,
/// the panel's and the command's, which the service does for it.
fn working() -> std::sync::MutexGuard<'static, ()> {
    static WORK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    WORK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A file name in the backups folder that nothing else is using.
fn unique_name(what: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{what}_{}_{}_{}.json",
        now(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A file that is new and its owner's alone, taken away again when this is
/// dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn write(path: PathBuf, contents: &[u8]) -> Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let scratch = Self(path);
        options
            .open(&scratch.0)
            .and_then(|mut file| file.write_all(contents))
            .with_context(|| format!("writing {}", scratch.0.display()))?;
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Open a sealed backup and restore its store, after backing up what is
/// here. Its settings are not touched: those are applied by the command, on
/// the machine, when asked.
pub fn restore_sealed(engine: &Engine, key: &BackupKey, sealed: &[u8]) -> Result<u64> {
    restore_plain(engine, &contents(key, sealed)?.backup)
}

/// Restore an opened backup's store, after backing up what is here.
pub fn restore_plain(engine: &Engine, plain: &[u8]) -> Result<u64> {
    let _one_at_a_time = working();
    // What is here now, first, where every other backup of this store goes.
    let before = unique_name("before_cloud_restore");
    let kept = engine
        .dump_to_file_with_feeds(Some(&before), true)
        .map_err(|e| anyhow!("backing up before the restore: {e}"))?;
    if kept["status"] == "error" {
        bail!("couldn't back up what is here first, so nothing was restored");
    }

    let name = unique_name("cloud_restore");
    let scratch = Scratch::write(engine.config().backup_dir.join(&name), plain)?;
    let restored = engine.restore_from_file(&name, false);
    drop(scratch);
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
    /// The file is a copy the command put in the data folder for this
    /// request (`restore-….ombak`), which the service deletes once read.
    /// Never set for any other file.
    #[serde(default)]
    pub staged: bool,
}

/// Where the command puts a backup for the service to restore: the data
/// folder, which the service can read whatever its sandbox (a systemd
/// service has its own `/tmp` and no home folders).
fn staged_path(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("cloud").join(format!("restore-{id}.ombak"))
}

/// Whether a request's file is one the command staged, by its name and its
/// folder: nothing a request names elsewhere is ever deleted.
fn is_staged(data_dir: &Path, file: &Path) -> bool {
    file.parent() == Some(data_dir.join("cloud").as_path())
        && file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.strip_prefix("restore-")
                    .and_then(|rest| rest.strip_suffix(".ombak"))
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
            })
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
    said: impl FnMut(&str),
) -> Result<Outcome> {
    let request = Request {
        id: request_id()?,
        action: action.to_owned(),
        backup_id: backup.map(backup_id).transpose()?.map(str::to_owned),
        file: None,
        staged: false,
    };
    send_request(data_dir, &request, said)
}

/// Ask the running OmniMem to restore this sealed backup, and wait for it.
/// The bytes are put in the data folder for it first, its owner's alone,
/// and the copy goes once it has been read, or when nothing reads it.
pub fn request_restore(data_dir: &Path, sealed: &[u8], said: impl FnMut(&str)) -> Result<Outcome> {
    let id = request_id()?;
    let staged = staged_path(data_dir, &id);
    keep_private(&staged, sealed)?;
    let request = Request {
        id,
        action: "restore".to_owned(),
        backup_id: None,
        file: Some(staged.clone()),
        staged: true,
    };
    let outcome = send_request(data_dir, &request, said);
    // Read and deleted by the service; this is for when it never was.
    let _ = std::fs::remove_file(&staged);
    outcome
}

fn request_id() -> Result<String> {
    let mut random = [0u8; 8];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| anyhow!("could not make a request"))?;
    Ok(random.iter().map(|b| format!("{b:02x}")).collect())
}

fn send_request(data_dir: &Path, request: &Request, mut said: impl FnMut(&str)) -> Result<Outcome> {
    let _ = std::fs::remove_file(result_path(data_dir));
    keep_private(&request_path(data_dir), &serde_json::to_vec(request)?)?;

    // Picked up within a few looks, or nobody is looking.
    let mut waited = Duration::ZERO;
    while request_path(data_dir).exists() {
        if waited > LOOK_EVERY * 8 {
            let _ = std::fs::remove_file(request_path(data_dir));
            bail!(
                "nothing picked that up: OmniMem has to be running, and from 7.2 on (with CLOUD_BACKUP not switched off). \
                 A backup or restore it is already doing holds the next one until it is done, so if one is under way, try again after it"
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

/// Take a request the command left, if there is one. One that can't be
/// read (a file the command made as root, say) is said in the log, which is
/// all the command's wait can be told.
fn take_request(data_dir: &Path) -> Option<Request> {
    let path = request_path(data_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            warn!(
                "OmniMem Cloud backups: can't read the request in {}: {e}. Run the command as the user OmniMem runs as",
                path.display()
            );
            return None;
        }
    };
    let _ = std::fs::remove_file(&path);
    match serde_json::from_str(&text) {
        Ok(request) => Some(request),
        Err(e) => {
            warn!("OmniMem Cloud backups: a request that isn't one was left: {e}");
            None
        }
    }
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
    settings: Option<&SettingsNow>,
) -> Result<String> {
    // A copy the command staged goes once read, whatever happens next.
    let staged = request
        .file
        .as_deref()
        .filter(|file| request.staged && is_staged(data_dir, file));
    let read = request.file.as_deref().map(std::fs::read);
    if let Some(staged) = staged {
        let _ = std::fs::remove_file(staged);
    }
    let key = need_key(data_dir)?;
    let after = "What was here before is in the backups folder, as before_cloud_restore_….json.";
    // A file needs no control plane: this is how a machine that was never
    // enrolled takes a backup its owner downloaded.
    if request.action == "restore"
        && let (Some(file), Some(read)) = (&request.file, read)
    {
        let sealed = read.with_context(|| format!("reading {}", file.display()))?;
        let records = restore_sealed(engine, &key, &sealed)?;
        return Ok(if staged.is_some() {
            format!("Restored {records} records. {after}")
        } else {
            format!(
                "Restored {records} records from {}. {after}",
                file.display()
            )
        });
    }
    let enrolment =
        enrolment.ok_or_else(|| anyhow!("this instance isn't enrolled with OmniMem Cloud"))?;
    match request.action.as_str() {
        "backup" => {
            let plan = ask(enrolment, Some(&key))?;
            if !plan.paid {
                bail!("backups aren't paid for on this instance: switch them on in the dashboard");
            }
            let sent = back_up(engine, enrolment, &key, &plan, settings)?;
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
fn turn(
    engine: &Engine,
    data_dir: &Path,
    enrolment: &Enrolment,
    settings: Option<&SettingsNow>,
) -> Result<(String, Duration)> {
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
        let sent = back_up(engine, enrolment, &key, &plan, settings)?;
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
    settings: Option<SettingsNow>,
}

impl ForPanel {
    pub fn new(engine: Arc<Engine>, data_dir: PathBuf, settings: Option<SettingsNow>) -> Self {
        Self {
            engine,
            data_dir,
            settings,
        }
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
        let sent = words(back_up(
            &self.engine,
            &enrolment,
            &key,
            &plan,
            self.settings.as_ref(),
        ))?;
        Ok(format!(
            "Backed up {} records to OmniMem Cloud, {} sealed.",
            sent.memories,
            megabytes(sent.bytes)
        ))
    }

    fn restore(&self, id: &str) -> Result<omnimem_settings::CloudRestored, String> {
        let enrolment = self.enrolled()?;
        let key = self.key()?;
        // Checked before anything is fetched.
        let stored = words(find(&enrolment, id))?;
        if stored.key_id != key.id() {
            return Err("That backup was sealed with another recovery code.".to_owned());
        }
        let sealed = words(fetch_parts(&enrolment, &stored))?;
        // Opened once, for its settings and its store, so nothing is
        // restored from a backup that doesn't open.
        let opened = words(contents(&key, &sealed))?;
        drop(sealed);
        let records = words(restore_plain(&self.engine, &opened.backup))?;
        Ok(omnimem_settings::CloudRestored {
            records,
            settings: opened.settings,
        })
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
pub fn run(engine: &Arc<Engine>, db: &Path, stop: &AtomicBool, settings: Option<SettingsNow>) {
    let data_dir = crate::data_dir(db);
    if !crate::update::wait(stop, SETTLE) {
        return;
    }
    let mut last_problem = String::new();
    let mut ask_in = Duration::ZERO;
    loop {
        let enrolled = enrolment(&data_dir).ok().flatten();
        if let Some(request) = take_request(&data_dir) {
            let done = serve_request(
                engine,
                &data_dir,
                enrolled.as_ref(),
                &request,
                settings.as_ref(),
            );
            if let Err(problem) = &done {
                warn!("OmniMem Cloud backups: {problem:#}");
            }
            answer_request(&data_dir, &request.id, done);
        }
        if ask_in.is_zero() {
            ask_in = match &enrolled {
                None => Duration::from_secs(60),
                Some(enrolment) => match turn(engine, &data_dir, enrolment, settings.as_ref()) {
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
            "bkp_",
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
            staged: false,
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

    struct NoModel;

    impl omnimem_core::TextEmbedder for NoModel {
        fn dimension(&self) -> usize {
            omnimem_core::VECTOR_DIM
        }
        fn embed_texts(
            &self,
            texts: &[&str],
        ) -> Result<Vec<Vec<f32>>, omnimem_core::EmbeddingError> {
            Ok(texts
                .iter()
                .map(|_| vec![0.0; omnimem_core::VECTOR_DIM])
                .collect())
        }
    }

    fn engine(backups: &Path) -> Engine {
        Engine::new(
            Arc::new(omnimem_store::Store::open_in_memory().unwrap()),
            Arc::new(NoModel),
            omnimem_engine::EngineConfig::from_env(backups.to_path_buf()),
        )
    }

    #[test]
    fn the_machines_own_paths_and_names_stay_on_the_machine() {
        for name in [
            "HF_HOME",
            "HF_HUB_CACHE",
            "FEEDS_CONFIG_PATH",
            "MCP_ACME_DOMAIN",
            "MCP_ACME_ROOT",
            "ADMIN_TRUSTED_PROXIES",
            "WIREGUARD_PORT",
            "DAYDREAM_CORRECTION_LEXICON",
            "SKILL_EXPORT_DIR",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "VIBE_HOME",
            "HERMES_HOME",
            "OPENCODE_DB",
            "VSCODE_APPDATA",
            "VSCODE_PORTABLE",
            "OD_DATA_DIR",
            "VIBE_SESSION_LOGGING__SAVE_DIR",
        ] {
            assert!(!travels(name), "{name}");
        }
        // A model named on Hugging Face goes; one in a folder here doesn't.
        assert!(value_travels(
            "EMBEDDING_MODEL",
            "sentence-transformers/all-MiniLM-L6-v2"
        ));
        for here in [
            "/opt/models/minilm",
            "./models/minilm",
            "~/models",
            "C:\\models",
        ] {
            assert!(!value_travels("EMBEDDING_MODEL", here), "{here}");
        }
        assert!(!value_travels("ANTHROPIC_MODEL", "  "));
    }

    #[test]
    fn a_backup_takes_the_settings_as_they_are_when_it_is_made() {
        let _env = crate::TestEnv::set(&[
            ("MCP_AUTH_TOKEN", Some("from-the-environment".as_ref())),
            ("NOT_AN_OMNIMEM_SETTING", Some("left-out".as_ref())),
            ("HF_HOME", Some("/var/lib/omnimem/huggingface".as_ref())),
        ]);
        let now: SettingsNow = Arc::new(|| {
            Some(
                [
                    ("MCP_AUTH_TOKEN", "from-the-file"),
                    ("ANTHROPIC_API_KEY", "saved-since-the-start"),
                    ("HF_HOME", "/var/lib/omnimem/huggingface"),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
            )
        });
        let kept = settings_to_keep(Some(&now));
        // What was saved since the start is in, the environment wins where
        // it sets OmniMem's own settings, and nothing else of it comes along.
        assert_eq!(
            kept.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("saved-since-the-start")
        );
        assert_eq!(
            kept.get("MCP_AUTH_TOKEN").map(String::as_str),
            Some("from-the-environment")
        );
        assert!(!kept.contains_key("NOT_AN_OMNIMEM_SETTING"));
        assert!(!kept.contains_key("HF_HOME"));
    }

    #[test]
    fn a_staged_copy_goes_once_read_and_nothing_else_a_request_names_does() {
        let dir = scratch("staged");
        let engine = engine(&dir.join("backups"));
        let staged = staged_path(&dir, "0a1b2c3d");
        keep_private(&staged, b"sealed bytes").unwrap();
        assert!(is_staged(&dir, &staged));
        let theirs = dir.join("mine.ombak");
        std::fs::write(&theirs, b"sealed bytes").unwrap();
        // Neither a file elsewhere nor one named like a staged copy outside
        // the folder counts.
        assert!(!is_staged(&dir, &theirs));
        assert!(!is_staged(&dir, &dir.join("restore-0a1b.ombak")));
        assert!(!is_staged(
            &dir,
            &dir.join("cloud").join("restore-../x.ombak")
        ));

        let ask = |file: &Path, staged: bool| Request {
            id: "abc".into(),
            action: "restore".into(),
            backup_id: None,
            file: Some(file.to_path_buf()),
            staged,
        };
        // No key here, so both fail; the staged copy goes all the same.
        assert!(serve_request(&engine, &dir, None, &ask(&staged, true), None).is_err());
        assert!(!staged.exists());
        // A file the request says is staged but isn't one is left alone.
        assert!(serve_request(&engine, &dir, None, &ask(&theirs, true), None).is_err());
        assert!(theirs.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restores_happen_one_at_a_time_and_never_share_a_file() {
        let dir = scratch("together");
        let engine = Arc::new(engine(&dir.join("backups")));
        let store = br#"{"data":{},"feeds":[]}"#;
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let engine = engine.clone();
                std::thread::spawn(move || restore_plain(&engine, store))
            })
            .collect();
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        // Four restores in the same second: four backups of what was here,
        // and no restore file left behind.
        let names: Vec<String> = std::fs::read_dir(dir.join("backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names
                .iter()
                .filter(|n| n.starts_with("before_cloud_restore_"))
                .count(),
            4,
            "{names:?}"
        );
        assert!(
            !names.iter().any(|n| n.starts_with("cloud_restore_")),
            "{names:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A control plane that lists one backup as `listed` says and answers
    /// every part with `part`, noting the path of each request it is sent.
    fn plane(
        listed: serde_json::Value,
        part: Vec<u8>,
    ) -> (Enrolment, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let noted = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let Some(Ok(request)) = lines.next() else {
                    continue;
                };
                for line in lines.by_ref() {
                    if line.map_or(true, |l| l.is_empty()) {
                        break;
                    }
                }
                let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
                noted.lock().unwrap().push(path.clone());
                let body = if path.contains("/parts/") {
                    part.clone()
                } else {
                    serde_json::to_vec(&serde_json::json!({ "backups": [listed.clone()] })).unwrap()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        let signer = aws_lc_rs::signature::Ed25519KeyPair::generate().unwrap();
        let enrolment: Enrolment = serde_json::from_value(serde_json::json!({
            "url": url,
            "instance_id": "inst_test",
            "enrolled_at": 1,
            "key": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signer.to_pkcs8().unwrap().as_ref()),
        }))
        .unwrap();
        (enrolment, seen)
    }

    fn listed(size: u64, parts: u32, key_id: &str) -> serde_json::Value {
        serde_json::json!({
            "id": "bkp_0a1b2c3d4e5f6g7h8j9k0m1n",
            "instance_id": "inst_test",
            "created_at": 1,
            "expires_at": 2,
            "size": size,
            "parts": parts,
            "key_id": key_id,
        })
    }

    const ID: &str = "bkp_0a1b2c3d4e5f6g7h8j9k0m1n";

    #[test]
    fn a_backup_sealed_with_another_key_is_refused_before_a_byte_of_it_is_fetched() {
        let key = key_of(9);
        let (enrolment, seen) = plane(listed(10, 1, "someone-elses"), vec![0; 10]);
        let problem = fetch_for_key(&enrolment, ID, &key).unwrap_err().to_string();
        assert!(problem.contains("another recovery code"), "{problem}");
        assert!(!seen.lock().unwrap().iter().any(|p| p.contains("/parts/")));
        // The key that sealed it fetches it.
        let (enrolment, _) = plane(listed(10, 1, &key.id()), vec![1; 10]);
        assert_eq!(fetch_for_key(&enrolment, ID, &key).unwrap().1, vec![1; 10]);
    }

    #[test]
    fn a_listing_or_a_part_that_cant_be_right_is_refused() {
        let refused = |size: u64, parts: u32, part: Vec<u8>, why: &str| {
            let (enrolment, seen) = plane(listed(size, parts, "k"), part);
            let problem = fetch(&enrolment, ID).unwrap_err().to_string();
            assert!(problem.contains(why), "{why:?} not in {problem:?}");
            seen.lock()
                .unwrap()
                .iter()
                .filter(|p| p.contains("/parts/"))
                .count()
        };
        // Said before anything is fetched or kept.
        assert_eq!(refused(10, 0, vec![], "parts"), 0);
        assert_eq!(refused(10, 5000, vec![], "parts"), 0);
        assert_eq!(refused(u64::MAX, 1, vec![], "more than a backup can be"), 0);
        // A part longer than the whole, or a whole that comes up short.
        refused(10, 1, vec![0; 64], "longer than the backup");
        refused(10, 1, vec![0; 4], "6 bytes short");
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
