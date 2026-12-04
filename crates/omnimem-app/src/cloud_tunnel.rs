//! A tunnel OmniMem Cloud offers an enrolled instance, picked up without
//! anyone signing in to it: the instance asks, and when the dashboard has
//! switched a tunnel on for it the answer is the WireGuard server to join.
//! The supervisor in `services.rs` sees the config file appear and brings
//! the tunnel up, and takes it down again when the offer is withdrawn.
//!
//! On for every enrolled instance on a Linux server unless `CLOUD_TUNNEL`
//! is false (Ric's decision of 29 November 2026). The instance still only
//! calls out: to the control plane to ask, and to the WireGuard server.
//!
//! What keeps that safe:
//!
//! - **The WireGuard key is made here and stays here.** Only its public half
//!   is sent, so the control plane never holds a key that could join the
//!   tunnel as this instance.
//! - **An offer is signed by the control plane**, with the Ed25519 key it
//!   gave when the instance enrolled (`Enrolment::offers_key`). An enrolment
//!   without that key is offered nothing. A forged offer would point the
//!   instance at somebody else's server, so this is the check that matters.
//! - **An offer is sealed to this instance**: X25519 between a one-time key
//!   and the instance's WireGuard key, HKDF-SHA256, ChaCha20-Poly1305, with
//!   the instance id as the associated data. It can carry a preshared key.
//! - **An older offer is never taken over a newer one** (`serial`), and a
//!   withdrawn one is never taken again.
//! - **The config is built from the offer's fields**, each checked, and then
//!   read back through `omnimem_wireguard::parse`, so nothing in an offer
//!   can become a line of its own, and nothing in it is ever run.
//!
//! The protocol, for the control plane (the `omnimem-cloud` repository),
//! which has neither endpoint nor key yet:
//!
//! ```text
//! enrol's answer gains   "tunnel_key": base64url(Ed25519 public key)
//!
//! POST /v1/instances/{id}/tunnel      signed like every other request
//!   {"public_key": "<the instance's WireGuard public key, base64>",
//!    "listen_port": 8765}
//!   listen_port is where the instance answers on its tunnel address, plain
//!   HTTP: the proxy forwards there. It is MCP_PORT, or 8765 (or
//!   WIREGUARD_PORT) when the instance listens on every address, as an
//!   instance serving HTTPS itself on 443 does.
//! 200 {"offer": {"ephemeral", "nonce", "sealed", "signature"},   base64url
//!      "ask_again_seconds": 60}
//! 204 or 404: no tunnel for this instance, and any it had is taken down.
//!   The offer it had is then never taken again: switching a tunnel back
//!   on, the control plane must send a higher serial.
//!
//! Either answer may say when to ask next: `ask_again_seconds` in a 200's
//! body, the `x-omnimem-ask-again-seconds` header on a 204. Without one it
//! is a minute, and the control plane says less (never under 15 seconds)
//! while someone is at the dashboard switching a tunnel on.
//!
//! signature = Ed25519 over
//!   "omnimem-cloud-tunnel-v1\n{id}\n{hex sha256(ephemeral || nonce || sealed)}"
//! key       = HKDF-SHA256(salt "omnimem-cloud-tunnel-v1",
//!               ikm X25519(ephemeral, instance), info ephemeral || instance public)
//! sealed    = ChaCha20-Poly1305(key, nonce, aad {id}, the JSON below)
//!   {"serial": 3, "address": "10.66.66.2/24",
//!    "server_public_key": "…", "endpoint": "wg.omnimem.cloud:51820",
//!    "allowed_ips": ["10.66.66.0/24"], "preshared_key": null,
//!    "public_url": "https://name.tunnel.omnimem.cloud"}
//! ```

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
pub const CLOUD_TUNNEL: &str = "CLOUD_TUNNEL";

const CONTEXT: &[u8] = b"omnimem-cloud-tunnel-v1";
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
    omnimem_core::env::var(CLOUD_TUNNEL).is_none_or(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "false" | "0" | "no" | "off"
        )
    })
}

/// The config the supervisor watches: `<data folder>/cloud/omnimem.conf`.
pub fn conf_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("omnimem.conf")
}

fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("tunnel.key")
}

fn applied_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("tunnel.json")
}

/// What is kept of the offer in force, beside its config: which one it was,
/// the name the proxy forwards, whether OmniMem Cloud has since withdrawn
/// it, and a digest of the config written for it, to tell that config from
/// one a failed write left behind. (The last two default, so a file from
/// before they were kept still reads.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    pub serial: u64,
    pub public_url: String,
    #[serde(default)]
    pub withdrawn: bool,
    #[serde(default)]
    pub config_sha256: Option<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether the config on disk is the one written for `applied`. A record
/// from before digests were kept trusts any config that is there.
fn config_is(conf: &Path, applied: &Applied) -> bool {
    match (&applied.config_sha256, std::fs::read(conf)) {
        (_, Err(_)) => false,
        (None, Ok(_)) => true,
        (Some(digest), Ok(bytes)) => sha256_hex(&bytes) == *digest,
    }
}

/// The offer in force, if there is one.
pub fn applied(data_dir: &Path) -> Option<Applied> {
    let text = std::fs::read_to_string(applied_path(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// This instance's WireGuard key, made the first time it is wanted.
struct TunnelKey {
    private: agreement::PrivateKey,
    /// Both halves as WireGuard writes them: base64 of 32 bytes.
    private_text: String,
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
        Ok(Self {
            private,
            private_text: STANDARD.encode(seed),
            public,
        })
    }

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
                keep_private(&path, key.private_text.as_bytes())?;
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
    serial: u64,
    address: String,
    server_public_key: String,
    endpoint: String,
    allowed_ips: Vec<String>,
    #[serde(default)]
    preshared_key: Option<String>,
    public_url: String,
}

// By hand, since an offer can hold a preshared key.
impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offer")
            .field("serial", &self.serial)
            .field("endpoint", &self.endpoint)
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
    serde_json::from_slice(plain).map_err(|_| anyhow!("the offer isn't one this OmniMem knows"))
}

/// The name a proxy forwards, as `https://host` and nothing after it.
fn public_url(text: &str) -> Option<String> {
    let host = text.strip_prefix("https://")?.trim_end_matches('/');
    let ok = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    ok.then(|| format!("https://{}", host.to_ascii_lowercase()))
}

/// The config for an offer, with this instance's key in it. Each field is
/// one plain token, and the whole is read back before it is believed.
fn config_for(offer: &Offer, key: &TunnelKey) -> Result<String> {
    // No spaces, breaks, commas or comments: each lands after a `Key = ` on
    // a line of its own, and can be nothing but that line's value.
    let plain = |text: &str| {
        !text.is_empty()
            && text.len() <= 256
            && text
                .chars()
                .all(|c| c.is_ascii_graphic() && c != '#' && c != ',')
    };
    let mut fields = vec![
        offer.address.as_str(),
        offer.server_public_key.as_str(),
        offer.endpoint.as_str(),
    ];
    fields.extend(offer.allowed_ips.iter().map(String::as_str));
    fields.extend(offer.preshared_key.as_deref());
    if fields.iter().any(|f| !plain(f)) {
        bail!("the offer has a field that isn't one plain value");
    }
    let mut config = format!(
        "[Interface]\nPrivateKey = {}\nAddress = {}\n\n[Peer]\nPublicKey = {}\n",
        key.private_text, offer.address, offer.server_public_key
    );
    if let Some(preshared) = &offer.preshared_key {
        config.push_str(&format!("PresharedKey = {preshared}\n"));
    }
    config.push_str(&format!(
        "Endpoint = {}\nAllowedIPs = {}\n",
        offer.endpoint,
        offer.allowed_ips.join(", ")
    ));
    let parsed = omnimem_wireguard::parse(&config).map_err(|e| anyhow!("the offer: {e}"))?;
    if !parsed.can_answer_the_peer() {
        bail!("the offer leaves no route back to its server");
    }
    if parsed.peers.len() != 1 || !parsed.ignored.is_empty() {
        bail!("the offer has a field that isn't one plain value");
    }
    Ok(config)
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
/// nothing while its config is on disk as written; one this instance took
/// down itself (`CLOUD_TUNNEL=false`), or whose config a failed write left
/// missing or stale, is written again.
fn apply(data_dir: &Path, offer: &Offer, key: &TunnelKey) -> Result<Asked> {
    let url = public_url(&offer.public_url)
        .ok_or_else(|| anyhow!("the offer's public name isn't an https:// name"))?;
    let conf = conf_path(data_dir);
    if let Some(current) = applied(data_dir) {
        if offer.serial < current.serial {
            bail!("the offer is older than the one in force");
        }
        if offer.serial == current.serial {
            if current.withdrawn {
                bail!("the offer was withdrawn, and only a newer one is taken");
            }
            if config_is(&conf, &current) {
                return Ok(Asked::Unchanged);
            }
        }
    }
    let config = config_for(offer, key)?;
    let now = Applied {
        serial: offer.serial,
        public_url: url,
        withdrawn: false,
        config_sha256: Some(sha256_hex(config.as_bytes())),
    };
    // The name first: the supervisor acts on the config appearing.
    keep_private(&applied_path(data_dir), &serde_json::to_vec(&now)?)?;
    keep_private(&conf, config.as_bytes())?;
    Ok(Asked::Applied(now))
}

/// Remove the tunnel's config, which takes the tunnel down. Only "it wasn't
/// there" is fine: a config that can't be removed is a tunnel still up.
fn remove_conf(data_dir: &Path) -> Result<()> {
    let conf = conf_path(data_dir);
    match std::fs::remove_file(&conf) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", conf.display())),
    }
}

/// OmniMem Cloud has no tunnel for this instance: take it down, and mark
/// the offer in force withdrawn, so it can't be replayed back in. Only a
/// newer serial brings a tunnel back, which the control plane gives when it
/// switches one on again.
fn withdraw(data_dir: &Path) -> Result<()> {
    remove_conf(data_dir)?;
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
    remove_conf(data_dir)
}

/// Everything the tunnel kept, for an instance that has left.
pub fn forget(data_dir: &Path) {
    for path in [
        conf_path(data_dir),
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
        "listen_port": port,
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
    let asked = apply(data_dir, &offer, &key)?;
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
pub fn run(db: &Path, stop: &AtomicBool, port: u16) {
    let data_dir = crate::data_dir(db);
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
mod tests {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    use super::*;

    // Base64 of made-up bytes, never a real key.
    const SERVER_KEY: &str = "ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omnimem-cloud-tunnel-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The control plane's half: a signing key, and an instance enrolled
    /// against it.
    struct Plane {
        signer: Ed25519KeyPair,
        enrolment: Enrolment,
    }

    fn plane() -> Plane {
        let signer = Ed25519KeyPair::generate().unwrap();
        let mut enrolment: Enrolment = serde_json::from_value(serde_json::json!({
            "url": "http://127.0.0.1:1",
            "instance_id": "inst_test",
            "enrolled_at": 1,
            "key": URL_SAFE_NO_PAD.encode(Ed25519KeyPair::generate().unwrap().to_pkcs8().unwrap().as_ref()),
        }))
        .unwrap();
        enrolment.offers_key = Some(URL_SAFE_NO_PAD.encode(signer.public_key().as_ref()));
        Plane { signer, enrolment }
    }

    fn offer(serial: u64) -> Offer {
        Offer {
            serial,
            address: "10.66.66.2/24".into(),
            server_public_key: SERVER_KEY.into(),
            endpoint: "wg.omnimem.cloud:51820".into(),
            allowed_ips: vec!["10.66.66.0/24".into()],
            preshared_key: None,
            public_url: "https://Brave-Otter.tunnel.omnimem.cloud/".into(),
        }
    }

    /// Seal and sign as the control plane would, for the instance whose
    /// public key and id are given.
    fn seal(plane: &Plane, instance_public: &[u8], instance_id: &str, offer: &Offer) -> Envelope {
        let one_time = agreement::PrivateKey::generate(&X25519).unwrap();
        let ephemeral = one_time.compute_public_key().unwrap().as_ref().to_vec();
        let key = agreement::agree(
            &one_time,
            agreement::UnparsedPublicKey::new(&X25519, instance_public),
            anyhow!("agree"),
            |shared| sealing_key(shared, &ephemeral, instance_public),
        )
        .unwrap();
        let nonce = [7u8; 12];
        let mut sealed = serde_json::to_vec(offer).unwrap();
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(instance_id.as_bytes()),
            &mut sealed,
        )
        .unwrap();
        let signature =
            plane
                .signer
                .sign(&signed_message(instance_id, &ephemeral, &nonce, &sealed));
        Envelope {
            ephemeral: URL_SAFE_NO_PAD.encode(&ephemeral),
            nonce: URL_SAFE_NO_PAD.encode(nonce),
            sealed: URL_SAFE_NO_PAD.encode(&sealed),
            signature: URL_SAFE_NO_PAD.encode(signature.as_ref()),
        }
    }

    #[test]
    fn the_tunnel_key_is_made_once_kept_private_and_is_a_wireguard_key() {
        let dir = scratch("key");
        let first = TunnelKey::load_or_make(&dir).unwrap();
        let again = TunnelKey::load_or_make(&dir).unwrap();
        assert_eq!(first.public, again.public);
        assert_eq!(first.public_text().len(), 44);
        assert_eq!(first.private_text.len(), 44);
        assert_ne!(first.private_text, first.public_text());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(key_path(&dir))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(key_path(&dir), "not a key").unwrap();
        assert!(
            TunnelKey::load_or_make(&dir).is_err(),
            "never silently replaced"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_offer_from_the_control_plane_opens_and_becomes_a_config_with_our_key() {
        let dir = scratch("apply");
        let plane = plane();
        let key = TunnelKey::load_or_make(&dir).unwrap();
        let envelope = seal(&plane, &key.public, "inst_test", &offer(3));
        let opened = open(&plane.enrolment, &key, &envelope).unwrap();
        assert!(opened == offer(3));

        let asked = apply(&dir, &opened, &key).unwrap();
        let Asked::Applied(now) = asked else {
            panic!("not applied: {asked:?}")
        };
        assert_eq!(
            (now.serial, now.public_url.as_str(), now.withdrawn),
            (3, "https://brave-otter.tunnel.omnimem.cloud", false)
        );
        assert_eq!(applied(&dir), Some(now));
        // What the supervisor will read: this instance's key, their server.
        let (iface, parsed) = omnimem_wireguard::load(&conf_path(&dir)).unwrap();
        assert_eq!(iface, "omnimem");
        assert_eq!(parsed.private_key, key.private_text);
        assert_eq!(parsed.peers[0].public_key, SERVER_KEY);
        assert_eq!(parsed.peers[0].endpoint, "wg.omnimem.cloud:51820");

        // The same offer again changes nothing; an older one is refused.
        assert_eq!(apply(&dir, &opened, &key).unwrap(), Asked::Unchanged);
        let older = apply(&dir, &offer(2), &key).unwrap_err().to_string();
        assert!(older.contains("older"), "{older}");

        // Withdrawn, the config goes and the offer is marked, so neither it
        // nor an older one can be played back in; a newer serial is taken.
        withdraw(&dir).unwrap();
        assert!(!conf_path(&dir).exists());
        assert!(applied(&dir).unwrap().withdrawn);
        assert!(apply(&dir, &offer(2), &key).is_err());
        let replayed = apply(&dir, &offer(3), &key).unwrap_err().to_string();
        assert!(replayed.contains("withdrawn"), "{replayed}");
        assert!(!conf_path(&dir).exists());
        assert!(matches!(
            apply(&dir, &offer(4), &key).unwrap(),
            Asked::Applied(_)
        ));

        // Taken down from this side, the same offer brings it back.
        local_disable(&dir).unwrap();
        assert!(!conf_path(&dir).exists());
        assert!(matches!(
            apply(&dir, &offer(4), &key).unwrap(),
            Asked::Applied(_)
        ));
        assert!(conf_path(&dir).exists());

        forget(&dir);
        assert!(!key_path(&dir).exists() && applied(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_a_failed_write_left_behind_is_written_again() {
        let dir = scratch("repair");
        let key = TunnelKey::load_or_make(&dir).unwrap();
        apply(&dir, &offer(5), &key).unwrap();
        let good = std::fs::read(conf_path(&dir)).unwrap();
        // As if tunnel.json had been written for serial 5 and the config
        // write then failed, leaving an older config, or none.
        std::fs::write(conf_path(&dir), "[Interface]\nstale\n").unwrap();
        assert!(matches!(
            apply(&dir, &offer(5), &key).unwrap(),
            Asked::Applied(_)
        ));
        assert_eq!(std::fs::read(conf_path(&dir)).unwrap(), good);
        std::fs::remove_file(conf_path(&dir)).unwrap();
        assert!(matches!(
            apply(&dir, &offer(5), &key).unwrap(),
            Asked::Applied(_)
        ));
        assert_eq!(apply(&dir, &offer(5), &key).unwrap(), Asked::Unchanged);

        // A record from before digests were kept still reads, and trusts
        // the config that is there.
        let old = r#"{"serial":5,"public_url":"https://a.example"}"#;
        std::fs::write(applied_path(&dir), old).unwrap();
        let read = applied(&dir).unwrap();
        assert!(!read.withdrawn && read.config_sha256.is_none());
        assert_eq!(apply(&dir, &offer(5), &key).unwrap(), Asked::Unchanged);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_config_that_cant_be_removed_is_not_reported_gone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("stuck");
        let key = TunnelKey::load_or_make(&dir).unwrap();
        apply(&dir, &offer(1), &key).unwrap();
        let folder = dir.join("cloud");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let stuck = withdraw(&dir);
        let disabled = local_disable(&dir);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root may remove it anyway; anyone else is told it couldn't.
        if conf_path(&dir).exists() {
            assert!(stuck.unwrap_err().to_string().contains("removing"));
            assert!(disabled.is_err());
        }
        assert!(withdraw(&dir).is_ok(), "not there is fine");
        assert!(withdraw(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_offer_that_arrives_after_leaving_is_not_put_in_force() {
        let dir = scratch("left");
        let key = TunnelKey::load_or_make(&dir).unwrap();
        // No enrolment in this folder: as after `omnimem cloud leave`.
        assert!(enrolment_gone(&dir));
        apply(&dir, &offer(1), &key).unwrap();
        // What `ask` does when the instance has left meanwhile.
        if enrolment_gone(&dir) {
            forget(&dir);
        }
        assert!(!conf_path(&dir).exists() && applied(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writers_of_the_same_file_never_share_a_half_written_one() {
        let dir = scratch("writers");
        let path = dir.join("cloud").join("tunnel.json");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        keep_private(&path, format!("{i}").repeat(4096).as_bytes()).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        // Whole, from one writer, and nothing left beside it.
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.len(), 4096);
        assert!(text.chars().all(|c| c == text.chars().next().unwrap()));
        let left: Vec<_> = std::fs::read_dir(dir.join("cloud"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["tunnel.json"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_offer_of_the_wrong_sizes_is_refused_before_its_signature_is_checked() {
        let dir = scratch("sizes");
        let plane = plane();
        let key = TunnelKey::load_or_make(&dir).unwrap();
        let mut short_key = seal(&plane, &key.public, "inst_test", &offer(1));
        short_key.ephemeral = URL_SAFE_NO_PAD.encode([1u8; 31]);
        let problem = open(&plane.enrolment, &key, &short_key)
            .unwrap_err()
            .to_string();
        assert!(problem.contains("isn't an X25519 key"), "{problem}");
        let mut long_nonce = seal(&plane, &key.public, "inst_test", &offer(1));
        long_nonce.nonce = URL_SAFE_NO_PAD.encode([1u8; 24]);
        let problem = open(&plane.enrolment, &key, &long_nonce)
            .unwrap_err()
            .to_string();
        assert!(problem.contains("nonce"), "{problem}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_offer_that_isnt_the_control_planes_or_isnt_for_us_is_refused() {
        let dir = scratch("refuse");
        let plane = plane();
        let key = TunnelKey::load_or_make(&dir).unwrap();
        let refused = |enrolment: &Enrolment, envelope: &Envelope, why: &str| {
            let problem = open(enrolment, &key, envelope).unwrap_err().to_string();
            assert!(problem.contains(why), "{why:?} not in {problem:?}");
        };
        let good = seal(&plane, &key.public, "inst_test", &offer(1));

        // Signed by somebody else.
        let stranger = self::plane();
        refused(&stranger.enrolment, &good, "isn't signed by OmniMem Cloud");
        // An enrolment that was given no key takes nothing.
        let mut keyless = plane.enrolment.clone();
        keyless.offers_key = None;
        refused(&keyless, &good, "no key to check");
        // Changed on the way.
        let mut changed = seal(&plane, &key.public, "inst_test", &offer(1));
        changed.sealed = URL_SAFE_NO_PAD.encode([0u8; 64]);
        refused(&plane.enrolment, &changed, "isn't signed by OmniMem Cloud");
        // Properly signed, but sealed to another instance's key, or id.
        let other = TunnelKey::load_or_make(&scratch("refuse-other")).unwrap();
        let theirs = seal(&plane, &other.public, "inst_test", &offer(1));
        refused(&plane.enrolment, &theirs, "isn't sealed to this instance");
        let mut renamed = plane.enrolment.clone();
        renamed.instance_id = "inst_other".into();
        refused(&renamed, &good, "isn't signed by OmniMem Cloud");
        // A field this OmniMem doesn't know is not quietly dropped.
        let mut extra = serde_json::to_value(offer(1)).unwrap();
        extra["post_up"] = "touch /tmp/x".into();
        let odd: Offer = serde_json::from_value(serde_json::to_value(offer(1)).unwrap()).unwrap();
        assert!(serde_json::from_value::<Offer>(extra).is_err());
        assert!(odd == offer(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_in_an_offer_can_become_a_line_of_its_own() {
        let dir = scratch("inject");
        let key = TunnelKey::load_or_make(&dir).unwrap();
        let bad = |change: &dyn Fn(&mut Offer)| {
            let mut offer = offer(1);
            change(&mut offer);
            assert!(apply(&dir, &offer, &key).is_err());
            assert!(!conf_path(&dir).exists(), "nothing written");
        };
        bad(&|o| o.endpoint = "wg.example.com:51820\nPostUp = touch /tmp/x".into());
        bad(&|o| o.address = "10.66.66.2/24\n[Peer]".into());
        bad(&|o| o.allowed_ips = vec!["10.66.66.0/24, 0.0.0.0/0".into()]);
        bad(&|o| o.server_public_key = "short".into());
        bad(&|o| o.preshared_key = Some("x # y".into()));
        bad(&|o| o.allowed_ips.clear());
        // No way back to the server: a one-host address and a default route.
        bad(&|o| {
            o.address = "10.66.66.2/32".into();
            o.allowed_ips = vec!["0.0.0.0/0".into()];
        });
        bad(&|o| o.public_url = "http://plain.example".into());
        bad(&|o| o.public_url = "https://a.example/path?x".into());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn it_asks_every_minute_unless_told_otherwise_and_never_too_often() {
        assert_eq!(ask_again(None), Duration::from_secs(60));
        assert_eq!(ask_again(Some(15)), Duration::from_secs(15));
        assert_eq!(ask_again(Some(300)), Duration::from_secs(300));
        // A control plane can't make an instance hammer it, or go quiet for good.
        assert_eq!(ask_again(Some(0)), Duration::from_secs(15));
        assert_eq!(ask_again(Some(u64::MAX)), Duration::from_secs(3600));
    }

    #[test]
    fn asking_is_on_unless_the_setting_says_otherwise() {
        let _env = crate::TestEnv::set(&[(CLOUD_TUNNEL, None)]);
        assert!(enabled());
        drop(_env);
        for off in ["false", "0", "No", " off "] {
            let _env = crate::TestEnv::set(&[(CLOUD_TUNNEL, Some(off.as_ref()))]);
            assert!(!enabled(), "{off}");
        }
        let _env = crate::TestEnv::set(&[(CLOUD_TUNNEL, Some("true".as_ref()))]);
        assert!(enabled());
    }
}
