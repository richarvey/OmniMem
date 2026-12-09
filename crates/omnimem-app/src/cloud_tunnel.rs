//! A tunnel OmniMem Cloud offers an enrolled instance, picked up without
//! anyone signing in to it: the instance asks, and when the dashboard has
//! switched a tunnel on for it the answer is a Cloudflare Tunnel to run. The
//! keeper in `services.rs` sees the offer appear, runs `cloudflared` for it
//! (`crate::cloudflared`), and stops it again when the offer is withdrawn.
//!
//! On for every enrolled instance unless `CLOUD_TUNNEL` is false. The
//! instance still only calls out: to the control plane to ask, and from
//! `cloudflared` to Cloudflare's edge.
//!
//! What keeps that safe:
//!
//! - **An offer is signed by the control plane**, with the Ed25519 key it
//!   gave when the instance enrolled (`Enrolment::offers_key`). An enrolment
//!   without that key is offered nothing. A forged offer would hand the
//!   instance somebody else's tunnel, so this is the check that matters.
//! - **An offer is sealed to this instance**: X25519 between a one-time key
//!   and a key the instance makes and keeps (`tunnel.key`), HKDF-SHA256,
//!   ChaCha20-Poly1305, with the instance id as the associated data. The
//!   tunnel's token travels inside it and nowhere else.
//! - **An older offer is never taken over a newer one** (`serial`), and a
//!   withdrawn one is never taken again.
//! - **Every field is checked before it is kept**, and the token reaches
//!   `cloudflared` in its environment, never on its command line.
//!
//! The protocol (the service's `docs/protocol.md`, "A tunnel"):
//!
//! ```text
//! enrol's answer gains   "tunnel_key": base64url(Ed25519 public key)
//!
//! POST /v1/instances/{id}/tunnel      signed like every other request
//!   {"public_key": "<the instance's X25519 public key, base64>", "port": 41234}
//!   port is the loopback port cloudflared forwards to (plain HTTP).
//! 200 {"offer": {"ephemeral", "nonce", "sealed", "signature"},   base64url
//!      "ask_again_seconds": 60}
//! 204 or 404: no tunnel for this instance, and any it had is taken down.
//!   The offer it had is then never taken again: switching a tunnel back
//!   on, the control plane must send a higher serial.
//!
//! Either answer may say when to ask next: `ask_again_seconds` in a 200's
//! body, the `x-omnimem-ask-again-seconds` header on a 204. Without one it
//! is a minute, and never under 15 seconds or over an hour.
//!
//! signature = Ed25519 over
//!   "omnimem-cloud-tunnel-v1\n{id}\n{hex sha256(ephemeral || nonce || sealed)}"
//! key       = HKDF-SHA256(salt "omnimem-cloud-tunnel-v1",
//!               ikm X25519(ephemeral, instance), info ephemeral || instance public)
//! sealed    = ChaCha20-Poly1305(key, nonce, aad {id}, the JSON below)
//!   {"v": 2, "serial": 3, "kind": "cloudflared",
//!    "tunnel_id": "<uuid>", "token": "<cloudflared tunnel token>",
//!    "public_url": "https://brave-otter.tunnel.omnimem.cloud"}
//! ```
//!
//! Version 1 offers (WireGuard, in 7.2.0's release candidates) are refused
//! with a line saying to update, as is any version this OmniMem doesn't know.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::agreement::{self, X25519};
use aws_lc_rs::encoding::{AsBigEndian, Curve25519SeedBin};
use aws_lc_rs::{aead, hkdf, signature};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::cloud::{Enrolment, Via, answer, enrolment, keep_private, refusal, try_send_signed};

/// `CLOUD_TUNNEL`: false stops an enrolled instance asking for a tunnel.
pub const CLOUD_TUNNEL: &str = omnimem_core::flag::CLOUD_TUNNEL.name;

const CONTEXT: &[u8] = b"omnimem-cloud-tunnel-v1";
/// The offer format this OmniMem runs, and the only kind of tunnel.
const OFFER_VERSION: u64 = 2;
const OFFER_KIND: &str = "cloudflared";
/// How often to ask when the control plane doesn't say, and its limits.
const ASK_EVERY: u64 = 60;
const SOONEST: u64 = 15;
const LATEST: u64 = 3600;
/// Where a 204, which has no body, says when to ask next.
const ASK_AGAIN_HEADER: &str = "x-omnimem-ask-again-seconds";

/// How long to wait before asking again, from what the control plane said
/// (if anything), kept within limits it can't talk its way out of.
fn ask_again(said: Option<u64>) -> Duration {
    Duration::from_secs(said.unwrap_or(ASK_EVERY).clamp(SOONEST, LATEST))
}
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// Whether an enrolled instance asks for a tunnel: yes, unless told not to.
pub fn enabled() -> bool {
    omnimem_core::flag::CLOUD_TUNNEL.get()
}

fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("tunnel.key")
}

fn applied_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("cloudflared.json")
}

/// The token of the offer in force: what the keeper watches, and what it
/// hands `cloudflared`. Its owner's alone.
pub fn token_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("cloudflared.token")
}

/// What 7.2.0's release candidates kept for a WireGuard offer: the config,
/// which holds a WireGuard private key, and the record of it. Neither means
/// anything now, so both go.
fn wireguard_leftovers(data_dir: &Path) -> [PathBuf; 2] {
    let cloud = data_dir.join("cloud");
    [cloud.join("omnimem.conf"), cloud.join("tunnel.json")]
}

/// Take away what a WireGuard offer left behind, once, quietly.
pub(crate) fn forget_wireguard(data_dir: &Path) {
    for path in wireguard_leftovers(data_dir) {
        let _ = std::fs::remove_file(path);
    }
}

/// What is kept of the offer in force, beside its token: which one it was,
/// the name it is reached by, whether OmniMem Cloud has since withdrawn it,
/// and a digest of the token written for it, to tell that token from one a
/// failed write left behind. Never the token itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    pub serial: u64,
    pub tunnel_id: String,
    pub public_url: String,
    #[serde(default)]
    pub withdrawn: bool,
    pub token_sha256: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The token on disk, if it is the one written for `applied`.
fn token_for(data_dir: &Path, applied: &Applied) -> Option<String> {
    let token = std::fs::read_to_string(token_path(data_dir)).ok()?;
    (sha256_hex(token.as_bytes()) == applied.token_sha256).then_some(token)
}

/// The offer in force, if there is one (withdrawn or not).
pub fn applied(data_dir: &Path) -> Option<Applied> {
    let text = std::fs::read_to_string(applied_path(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// The tunnel to run now: an offer in force, not withdrawn, with its token
/// on disk as it was written. `None` is no tunnel.
pub fn in_force(data_dir: &Path) -> Option<(Applied, String)> {
    let applied = applied(data_dir).filter(|a| !a.withdrawn)?;
    let token = token_for(data_dir, &applied)?;
    Some((applied, token))
}

/// This instance's X25519 key, made the first time it is wanted. It does
/// one thing: open the offers sealed to it.
struct TunnelKey {
    private: agreement::PrivateKey,
    public: Vec<u8>,
}

impl TunnelKey {
    fn from_seed(seed: &[u8]) -> Result<Self> {
        let damaged = || anyhow!("the tunnel key file is damaged");
        let private =
            agreement::PrivateKey::from_private_key(&X25519, seed).map_err(|_| damaged())?;
        let public = private
            .compute_public_key()
            .map_err(|_| damaged())?
            .as_ref()
            .to_vec();
        Ok(Self { private, public })
    }

    /// The key file is base64 of the 32-byte seed, as 7.2.0's release
    /// candidates wrote it, so an instance that had one keeps it.
    fn load_or_make(data_dir: &Path) -> Result<Self> {
        let path = key_path(data_dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let seed = STANDARD
                    .decode(text.trim())
                    .map_err(|_| anyhow!("the tunnel key file is damaged"))?;
                Self::from_seed(&seed)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let made = agreement::PrivateKey::generate(&X25519)
                    .map_err(|_| anyhow!("could not make a tunnel key"))?;
                let seed: Curve25519SeedBin<'static> = made
                    .as_be_bytes()
                    .map_err(|_| anyhow!("could not make a tunnel key"))?;
                let key = Self::from_seed(seed.as_ref())?;
                keep_private(&path, STANDARD.encode(seed.as_ref()).as_bytes())?;
                Ok(key)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn public_text(&self) -> String {
        STANDARD.encode(&self.public)
    }
}

/// An offer as it arrives: sealed and signed.
#[derive(Debug, Deserialize)]
struct Envelope {
    ephemeral: String,
    nonce: String,
    sealed: String,
    signature: String,
}

/// What an offer says, once opened.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    v: u64,
    serial: u64,
    kind: String,
    tunnel_id: String,
    token: String,
    public_url: String,
}

// By hand, since an offer holds the tunnel's token.
impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offer")
            .field("serial", &self.serial)
            .field("tunnel_id", &self.tunnel_id)
            .field("public_url", &self.public_url)
            .finish_non_exhaustive()
    }
}

fn signed_message(instance_id: &str, ephemeral: &[u8], nonce: &[u8], sealed: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    for part in [ephemeral, nonce, sealed] {
        hasher.update(part);
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut message = CONTEXT.to_vec();
    message.extend_from_slice(format!("\n{instance_id}\n{digest}").as_bytes());
    message
}

fn sealing_key(
    shared: &[u8],
    ephemeral: &[u8],
    instance_public: &[u8],
) -> Result<aead::LessSafeKey> {
    let mut key = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, CONTEXT)
        .extract(shared)
        .expand(&[ephemeral, instance_public], hkdf::HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut key))
        .map_err(|_| anyhow!("could not derive the offer's key"))?;
    let unbound = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &key)
        .map_err(|_| anyhow!("could not derive the offer's key"))?;
    Ok(aead::LessSafeKey::new(unbound))
}

/// Read an opened offer: one of the version and kind this OmniMem runs, or
/// a refusal that says to update. Only then is it held to the exact fields.
fn read_offer(plain: &[u8]) -> Result<Offer> {
    let value: serde_json::Value = serde_json::from_slice(plain)
        .map_err(|_| anyhow!("the offer isn't one this OmniMem knows"))?;
    let version = value["v"].as_u64();
    let kind = value["kind"].as_str();
    if version != Some(OFFER_VERSION) || kind != Some(OFFER_KIND) {
        let version = version.map_or_else(|| "1".to_owned(), |v| v.to_string());
        let kind = kind.unwrap_or("wireguard");
        bail!(
            "OmniMem Cloud offered a tunnel this OmniMem can't run (version {version}, \
             {kind}): update OmniMem to use it"
        );
    }
    serde_json::from_value(value).map_err(|_| anyhow!("the offer isn't one this OmniMem knows"))
}

/// Check an offer is the control plane's and open it. Every failure says
/// the same little: which check failed, and nothing of what was sent.
fn open(enrolment: &Enrolment, key: &TunnelKey, envelope: &Envelope) -> Result<Offer> {
    let part = |text: &str, what: &str| {
        URL_SAFE_NO_PAD
            .decode(text)
            .map_err(|_| anyhow!("the offer's {what} is not base64"))
    };
    let ephemeral = part(&envelope.ephemeral, "key")?;
    let nonce = part(&envelope.nonce, "nonce")?;
    let mut sealed = part(&envelope.sealed, "body")?;
    let signature = part(&envelope.signature, "signature")?;
    if sealed.len() > 16 * 1024 {
        bail!("the offer is far too long to be one");
    }
    // Sizes first, so nothing malformed reaches the signature check.
    if ephemeral.len() != 32 {
        bail!("the offer's key isn't an X25519 key");
    }
    if nonce.len() != 12 {
        bail!("the offer's nonce isn't 12 bytes");
    }

    let offers_key = enrolment
        .offers_key
        .as_deref()
        .and_then(|k| URL_SAFE_NO_PAD.decode(k).ok())
        .ok_or_else(|| anyhow!("this enrolment has no key to check an offer with"))?;
    signature::UnparsedPublicKey::new(&signature::ED25519, &offers_key)
        .verify(
            &signed_message(&enrolment.instance_id, &ephemeral, &nonce, &sealed),
            &signature,
        )
        .map_err(|_| anyhow!("the offer isn't signed by OmniMem Cloud"))?;

    let cannot = || anyhow!("the offer isn't sealed to this instance");
    let opening = agreement::agree(
        &key.private,
        agreement::UnparsedPublicKey::new(&X25519, ephemeral.as_slice()),
        cannot(),
        |shared| sealing_key(shared, &ephemeral, &key.public),
    )?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce).map_err(|_| cannot())?;
    let plain = opening
        .open_in_place(
            nonce,
            aead::Aad::from(enrolment.instance_id.as_bytes()),
            &mut sealed,
        )
        .map_err(|_| cannot())?;
    read_offer(plain)
}

/// The name a tunnel is reached by, as `https://host` and nothing after it.
fn public_url(text: &str) -> Option<String> {
    let host = text.strip_prefix("https://")?.trim_end_matches('/');
    let ok = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    ok.then(|| format!("https://{}", host.to_ascii_lowercase()))
}

/// A tunnel's id as Cloudflare writes one: a UUID, lower-case.
fn tunnel_id(text: &str) -> Option<String> {
    let groups: Vec<&str> = text.split('-').collect();
    let shaped = groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|g| g.chars().all(|c| c.is_ascii_hexdigit()));
    shaped.then(|| text.to_ascii_lowercase())
}

/// A token is one opaque printable word (Cloudflare's are base64 of a
/// small JSON object): no spaces, breaks or NULs, and not absurdly long.
fn plain_token(text: &str) -> bool {
    !text.is_empty() && text.len() <= 4096 && text.chars().all(|c| c.is_ascii_graphic())
}

/// What became of asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// A new offer is in force.
    Applied(Applied),
    /// The offer already in force is still the one.
    Unchanged,
    /// There is no tunnel for this instance, and none is left set up.
    None,
}

/// Put an opened offer in force, unless it is older than the one that is,
/// or is the one OmniMem Cloud withdrew. The same offer again changes
/// nothing while its token is on disk as written; one this instance took
/// down itself (`CLOUD_TUNNEL=false`), or whose token a failed write left
/// missing or stale, is written again.
fn apply(data_dir: &Path, offer: &Offer) -> Result<Asked> {
    let url = public_url(&offer.public_url)
        .ok_or_else(|| anyhow!("the offer's public name isn't an https:// name"))?;
    let id =
        tunnel_id(&offer.tunnel_id).ok_or_else(|| anyhow!("the offer's tunnel id isn't one"))?;
    if !plain_token(&offer.token) {
        bail!("the offer's token isn't one plain value");
    }
    if let Some(current) = applied(data_dir) {
        if offer.serial < current.serial {
            bail!("the offer is older than the one in force");
        }
        if offer.serial == current.serial {
            if current.withdrawn {
                bail!("the offer was withdrawn, and only a newer one is taken");
            }
            if token_for(data_dir, &current).is_some() {
                return Ok(Asked::Unchanged);
            }
        }
    }
    let now = Applied {
        serial: offer.serial,
        tunnel_id: id,
        public_url: url,
        withdrawn: false,
        token_sha256: sha256_hex(offer.token.as_bytes()),
    };
    // The record first: the keeper acts on the token that matches it.
    keep_private(&applied_path(data_dir), &serde_json::to_vec(&now)?)?;
    keep_private(&token_path(data_dir), offer.token.as_bytes())?;
    Ok(Asked::Applied(now))
}

/// Remove the tunnel's token, which stops `cloudflared`. Only "it wasn't
/// there" is fine: a token that can't be removed is a tunnel still up.
fn remove_token(data_dir: &Path) -> Result<()> {
    let token = token_path(data_dir);
    match std::fs::remove_file(&token) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", token.display())),
    }
}

/// OmniMem Cloud has no tunnel for this instance: take it down, and mark
/// the offer in force withdrawn, so it can't be replayed back in. Only a
/// newer serial brings a tunnel back, which the control plane gives when it
/// switches one on again.
fn withdraw(data_dir: &Path) -> Result<()> {
    remove_token(data_dir)?;
    if let Some(mut current) = applied(data_dir)
        && !current.withdrawn
    {
        current.withdrawn = true;
        keep_private(&applied_path(data_dir), &serde_json::to_vec(&current)?)?;
    }
    Ok(())
}

/// Take the tunnel down from this side (`CLOUD_TUNNEL=false`, or an
/// instance no longer enrolled), leaving the offer as it was: asking again
/// later, the same offer brings it back.
pub(crate) fn local_disable(data_dir: &Path) -> Result<()> {
    forget_wireguard(data_dir);
    remove_token(data_dir)
}

/// Everything the tunnel kept, for an instance that has left. The
/// `cloudflared` downloaded for it stays: it is a program, not a secret.
pub fn forget(data_dir: &Path) {
    forget_wireguard(data_dir);
    for path in [
        token_path(data_dir),
        applied_path(data_dir),
        key_path(data_dir),
    ] {
        let _ = std::fs::remove_file(path);
    }
}

/// Ask the control plane once, and act on the answer. Says how long to wait
/// before asking again. An answer that can't be had or believed changes
/// nothing: a control plane that is down takes no tunnel with it.
pub fn ask(data_dir: &Path, enrolment: &Enrolment, port: u16) -> Result<(Asked, Duration)> {
    let key = TunnelKey::load_or_make(data_dir)?;
    let path = format!("/v1/instances/{}/tunnel", enrolment.instance_id);
    let body = serde_json::to_vec(&serde_json::json!({
        "public_key": key.public_text(),
        "port": port,
    }))?;
    // Behind a request already going (a backup's upload, say), this waits
    // for its next turn: nothing has changed meanwhile.
    let Some(response) =
        try_send_signed(Via::Control, enrolment, reqwest::Method::POST, &path, body)?
    else {
        return Ok((Asked::Unchanged, Duration::from_secs(SOONEST)));
    };
    let status = response.status();
    if status == reqwest::StatusCode::NO_CONTENT || status == reqwest::StatusCode::NOT_FOUND {
        withdraw(data_dir)?;
        let said = response
            .headers()
            .get(ASK_AGAIN_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse().ok());
        return Ok((Asked::None, ask_again(said)));
    }
    if !status.is_success() {
        return Err(refusal(response));
    }
    let said = answer(response).ok_or_else(|| anyhow!("OmniMem Cloud's answer wasn't JSON"))?;
    let every = ask_again(said["ask_again_seconds"].as_u64());
    let envelope: Envelope = serde_json::from_value(said["offer"].clone())
        .map_err(|_| anyhow!("OmniMem Cloud's answer has no offer in it"))?;
    let offer = open(enrolment, &key, &envelope)?;
    // The instance may have left while this was asked (`omnimem cloud
    // leave`, which forgets the tunnel): then nothing is put in force, and
    // anything that slipped in meanwhile is taken away again.
    if enrolment_gone(data_dir) {
        forget(data_dir);
        return Ok((Asked::None, every));
    }
    let asked = apply(data_dir, &offer)?;
    if enrolment_gone(data_dir) {
        forget(data_dir);
        return Ok((Asked::None, every));
    }
    Ok((asked, every))
}

fn enrolment_gone(data_dir: &Path) -> bool {
    matches!(enrolment(data_dir), Ok(None))
}

/// Ask for as long as the services run. Costs a look for a file once a
/// minute until the instance is enrolled, and sends nothing before that.
/// `port` is the loopback listener `cloudflared` forwards to.
pub fn run(db: &Path, stop: &AtomicBool, port: u16) {
    let data_dir = crate::data_dir(db);
    forget_wireguard(&data_dir);
    let mut said = String::new();
    let mut note = |line: String, problem: bool| {
        if line != said {
            if problem {
                warn!("{line}");
            } else {
                info!("{line}");
            }
            said = line;
        }
    };
    loop {
        let next = match enrolment(&data_dir) {
            Ok(None) => {
                // Not enrolled, or no longer: no tunnel of OmniMem Cloud's.
                if let Err(problem) = local_disable(&data_dir) {
                    note(format!("OmniMem Cloud's tunnel: {problem:#}"), true);
                }
                LOOK_EVERY
            }
            Ok(Some(enrolment)) if enrolment.offers_key.is_none() => {
                note(
                    "OmniMem Cloud gave this instance no key for tunnel offers, so none is asked for".into(),
                    false,
                );
                Duration::from_secs(LATEST)
            }
            Ok(Some(enrolment)) => match ask(&data_dir, &enrolment, port) {
                Ok((asked, every)) => {
                    match asked {
                        Asked::Applied(now) => note(
                            format!("OmniMem Cloud switched a tunnel on: {}", now.public_url),
                            false,
                        ),
                        Asked::None => note(
                            "OmniMem Cloud has no tunnel for this instance".into(),
                            false,
                        ),
                        Asked::Unchanged => {}
                    }
                    every
                }
                Err(problem) => {
                    note(format!("OmniMem Cloud's tunnel: {problem:#}"), true);
                    Duration::from_secs(ASK_EVERY)
                }
            },
            Err(problem) => {
                note(format!("OmniMem Cloud: {problem:#}"), true);
                Duration::from_secs(LATEST)
            }
        };
        if !crate::update::wait(stop, next) {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
