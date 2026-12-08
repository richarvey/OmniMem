//! A snapshot: the group's synced state up to some `seq`, sealed with the
//! sync key in chunks as a backup is, so the relay can keep it in R2 and
//! can't read it, cut it short or pass it off as another group's, another
//! machine's or another `seq`'s.
//!
//! ```text
//! header    "OMNISNP1" || salt (32 random bytes)
//! file key  HKDF-SHA256(salt = salt, ikm = sync key, info "omnimem-telepathy-snapshot-v1")
//! chunks    ChaCha20-Poly1305(file key, nonce, aad, 64 KiB of the padded plaintext each)
//! nonce     chunk number (8 bytes, big-endian) || 0 0 0 || 1 if last else 0
//! aad       header || group_id || "\n" || origin || "\n" || seq
//!
//! padded plaintext = "OMNIMEM-SNAPSHOT-1\n" || length (8 bytes, big-endian)
//!                    || gzip(JSON) || zeros to a power of two, 1 KiB at least
//! JSON             = {"v": 2, "model", "group_id", "seq", "records": [...]}
//!                    (version 1 before phase 3, still read)
//! ```

use std::io::{Read, Write};

use anyhow::{Result, anyhow, bail};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::{aead, hkdf};
use omnimem_store::SyncRecord;

use super::{Stopped, SyncKey, padded};

const MAGIC: &[u8; 8] = b"OMNISNP1";
const INFO: &[u8] = b"omnimem-telepathy-snapshot-v1";
const FRAME: &[u8] = b"OMNIMEM-SNAPSHOT-1\n";
const SALT: usize = 32;
const HEADER: usize = MAGIC.len() + SALT;
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;

/// The most a snapshot may weigh sealed: what the relay takes.
pub const MAX_SEALED: usize = 256 << 20;

/// What a snapshot holds, once opened.
#[derive(Debug, Clone, PartialEq)]
pub struct Contents {
    pub model: String,
    pub group_id: String,
    pub seq: u64,
    pub records: Vec<serde_json::Value>,
}

/// The padded plaintext of a snapshot of `records`, up to `seq` in
/// `group_id`, taken with `model`.
pub fn plaintext(records: &[SyncRecord], model: &str, group_id: &str, seq: u64) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(&serde_json::json!({
        "v": omnimem_store::RECORD_VERSION,
        "model": model,
        "group_id": group_id,
        "seq": seq,
        "records": records.iter().map(SyncRecord::to_value).collect::<Vec<_>>(),
    }))?;
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    packed.write_all(&json)?;
    let packed = packed.finish()?;
    let mut out = Vec::with_capacity(padded(FRAME.len() + 8 + packed.len(), usize::MAX));
    out.extend_from_slice(FRAME);
    out.extend_from_slice(&(packed.len() as u64).to_be_bytes());
    out.extend_from_slice(&packed);
    out.resize(padded(out.len(), usize::MAX), 0);
    Ok(out)
}

/// What a padded plaintext says: checked all the way before anything is used.
pub fn read(padded: &[u8], label: &str) -> Result<Contents> {
    let bad = || anyhow!("the snapshot opened, but what is inside isn't one");
    let rest = padded.strip_prefix(FRAME).ok_or_else(bad)?;
    if rest.len() < 8 {
        return Err(bad());
    }
    let length = u64::from_be_bytes(rest[..8].try_into().expect("8 bytes"));
    let packed = usize::try_from(length)
        .ok()
        .and_then(|n| rest.get(8..8 + n))
        .ok_or_else(bad)?;
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(packed)
        .take(1 << 30)
        .read_to_end(&mut json)
        .map_err(|_| bad())?;
    let value: serde_json::Value = serde_json::from_slice(&json).map_err(|_| bad())?;
    if !value["v"]
        .as_u64()
        .is_some_and(omnimem_store::reads_version)
    {
        return Err(Stopped(format!(
            "the snapshot {label} took is a version this OmniMem doesn't read: update OmniMem to keep in sync"
        ))
        .into());
    }
    Ok(Contents {
        model: value["model"].as_str().unwrap_or_default().to_owned(),
        group_id: value["group_id"].as_str().unwrap_or_default().to_owned(),
        seq: value["seq"].as_u64().ok_or_else(bad)?,
        records: value["records"].as_array().cloned().ok_or_else(bad)?,
    })
}

fn file_key(key: &SyncKey, salt: &[u8]) -> Result<aead::LessSafeKey> {
    let mut derived = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, salt)
        .extract(&key.0)
        .expand(&[INFO], hkdf::HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut derived))
        .map_err(|_| anyhow!("could not derive the snapshot's key"))?;
    let unbound = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &derived)
        .map_err(|_| anyhow!("could not derive the snapshot's key"))?;
    Ok(aead::LessSafeKey::new(unbound))
}

fn nonce(chunk: u64, last: bool) -> aead::Nonce {
    let mut bytes = [0u8; 12];
    bytes[..8].copy_from_slice(&chunk.to_be_bytes());
    bytes[11] = u8::from(last);
    aead::Nonce::assume_unique_for_key(bytes)
}

fn aad(header: &[u8], group_id: &str, origin: &str, seq: u64) -> Vec<u8> {
    let mut aad = header.to_vec();
    aad.extend_from_slice(format!("{group_id}\n{origin}\n{seq}").as_bytes());
    aad
}

/// Seal a padded plaintext as `origin`'s snapshot of `group_id` up to `seq`.
pub fn seal(
    key: &SyncKey,
    group_id: &str,
    origin: &str,
    seq: u64,
    plain: &[u8],
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(HEADER + plain.len() + (plain.len() / CHUNK + 1) * TAG);
    out.extend_from_slice(MAGIC);
    let mut salt = [0u8; SALT];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| anyhow!("could not seal the snapshot"))?;
    out.extend_from_slice(&salt);
    let aad = aad(&out, group_id, origin, seq);
    let sealing = file_key(key, &salt)?;
    let chunks: Vec<&[u8]> = if plain.is_empty() {
        vec![&[]]
    } else {
        plain.chunks(CHUNK).collect()
    };
    let last = chunks.len() - 1;
    for (number, chunk) in chunks.into_iter().enumerate() {
        let mut sealed = chunk.to_vec();
        sealing
            .seal_in_place_append_tag(
                nonce(number as u64, number == last),
                aead::Aad::from(&aad),
                &mut sealed,
            )
            .map_err(|_| anyhow!("could not seal the snapshot"))?;
        out.extend_from_slice(&sealed);
    }
    if out.len() > MAX_SEALED {
        bail!(
            "the snapshot is {} MB sealed, and OmniMem Cloud takes up to {} MB",
            out.len() >> 20,
            MAX_SEALED >> 20
        );
    }
    Ok(out)
}

/// Open what the relay says is `origin`'s snapshot of `group_id` up to `seq`.
pub fn open(
    key: &SyncKey,
    group_id: &str,
    origin: &str,
    seq: u64,
    sealed: &[u8],
) -> Result<Vec<u8>> {
    if sealed.len() < HEADER + TAG || &sealed[..MAGIC.len()] != MAGIC {
        bail!("that isn't a telepathy snapshot");
    }
    let (header, body) = sealed.split_at(HEADER);
    let aad = aad(header, group_id, origin, seq);
    let opening = file_key(key, &header[MAGIC.len()..])?;
    let chunks: Vec<&[u8]> = body.chunks(CHUNK + TAG).collect();
    let last = chunks.len() - 1;
    let mut plain = Vec::with_capacity(body.len());
    for (number, chunk) in chunks.into_iter().enumerate() {
        let mut buffer = chunk.to_vec();
        let opened = opening
            .open_in_place(
                nonce(number as u64, number == last),
                aead::Aad::from(&aad),
                &mut buffer,
            )
            .map_err(|_| {
                anyhow!("the group's snapshot doesn't open: it was sealed with another key, for another group or seq, or it is damaged")
            })?;
        plain.extend_from_slice(opened);
    }
    Ok(plain)
}
