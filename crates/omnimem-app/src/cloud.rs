//! OmniMem Cloud: an instance that runs in its owner's own account enrols
//! with the control plane and tells it, once an hour, that it is healthy.
//!
//! Off until a person runs `omnimem cloud enrol <code>`. Enrolling makes an
//! Ed25519 key that never leaves this machine; the control plane is given
//! the public half, and every later request is signed with the private one.
//! There is no shared secret, and nothing the control plane holds lets it
//! read a memory or act as this instance.
//!
//! Any OmniMem may enrol, wherever it runs. One launched from OmniMem's AWS
//! Marketplace listing can prove it: the EC2 instance identity document says
//! the region, the account, the instance and the Marketplace product it was
//! launched from, with AWS's signature over it. [`aws_identity`] reads both
//! from the metadata service where there is one, and enrolling sends them,
//! once. The control plane gives a Marketplace instance a name,
//! `<name>.<region>.omnimem.cloud`, and points it at the address this
//! instance's signed reports come from, which is why [`client`] calls out
//! over IPv4: the name is an A record. Anywhere else there is no document
//! to send, and the instance enrols without a name.
//!
//! What is sent each hour is [`Report`], and that struct is the whole of it: a
//! version, times and counts. It has no field that could carry a memory's
//! text, the control plane refuses a report with a field it doesn't know,
//! and `omnimem cloud report --dry-run` prints exactly what would go.
//!
//! The protocol is the control plane's `docs/protocol.md`, version 1.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use omnimem_core::Namespace;
use omnimem_engine::{Engine, EngineConfig};
use omnimem_store::Store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

/// `CLOUD_URL`: the control plane. Only worth setting to run one of your own.
pub const CLOUD_URL: &str = "CLOUD_URL";
pub const DEFAULT_URL: &str = "https://api.omnimem.cloud";

/// How long after start the first report goes, and how often the enrolment
/// file is looked for while there isn't one.
const SETTLE: Duration = Duration::from_secs(30);
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// What the control plane may ask for, kept within reason.
const SOONEST: u64 = 300;
const LATEST: u64 = 24 * 3600;

/// The control plane's address: https, or http on this machine for a test.
pub fn cloud_url() -> Result<String> {
    let url = omnimem_core::env::var(CLOUD_URL)
        .map(|url| url.trim().trim_end_matches('/').to_owned())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| DEFAULT_URL.to_owned());
    check_url(&url)?;
    Ok(url)
}

fn check_url(url: &str) -> Result<()> {
    let local = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|prefix| {
            url.strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
        });
    if url.starts_with("https://") || local {
        Ok(())
    } else {
        bail!("{CLOUD_URL} should be an https:// address, not {url:?}")
    }
}

/// This instance, as the control plane knows it. Kept in the data folder,
/// readable by OmniMem's user only: it holds the private key.
#[derive(Clone, Serialize, Deserialize)]
pub struct Enrolment {
    pub url: String,
    pub instance_id: String,
    pub enrolled_at: u64,
    /// `<name>.<region>.omnimem.cloud`, which the control plane keeps
    /// pointing at this instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The Ed25519 key as PKCS#8, base64url.
    key: String,
    /// The control plane's own Ed25519 public key, base64url, as it gave it
    /// when this instance enrolled. A tunnel it offers has to be signed with
    /// it; an enrolment without one is offered none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) offers_key: Option<String>,
}

impl std::fmt::Debug for Enrolment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Enrolment")
            .field("url", &self.url)
            .field("instance_id", &self.instance_id)
            .finish_non_exhaustive()
    }
}

impl Enrolment {
    fn key(&self) -> Result<Ed25519KeyPair> {
        let pkcs8 = URL_SAFE_NO_PAD
            .decode(&self.key)
            .map_err(|_| anyhow!("the enrolment file's key is damaged"))?;
        Ed25519KeyPair::from_pkcs8(&pkcs8)
            .map_err(|_| anyhow!("the enrolment file's key is damaged"))
    }
}

/// The dashboard that goes with a control plane: the same address without
/// its `api.` (`https://api.omnimem.cloud` is run from
/// `https://omnimem.cloud`). A control plane with no `api.` in its name is
/// taken to serve its dashboard itself.
pub fn dashboard_url(control_plane: &str) -> String {
    let url = control_plane.trim().trim_end_matches('/');
    match url.split_once("://") {
        Some((scheme, rest)) => match rest.strip_prefix("api.") {
            Some(host) => format!("{scheme}://{host}"),
            None => url.to_owned(),
        },
        None => url.to_owned(),
    }
}

/// This instance's page on the dashboard, which the settings panel links
/// to. `None` for an id that isn't one (it goes in a link), or a control
/// plane whose address isn't https or this machine's.
pub fn account_url(enrolment: &Enrolment) -> Option<String> {
    let id = &enrolment.instance_id;
    let plain = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !plain || check_url(enrolment.url.trim_end_matches('/')).is_err() {
        return None;
    }
    Some(format!(
        "{}/app/instance?id={id}",
        dashboard_url(&enrolment.url)
    ))
}

/// `<data folder>/cloud/instance.json`
pub fn enrolment_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud").join("instance.json")
}

/// The enrolment, or `None` for an instance that hasn't enrolled.
pub fn enrolment(data_dir: &Path) -> Result<Option<Enrolment>> {
    let path = enrolment_path(data_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("{} is not an enrolment", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Written beside and renamed into place, mode 600.
fn keep(data_dir: &Path, enrolment: &Enrolment) -> Result<()> {
    keep_private(
        &enrolment_path(data_dir),
        &serde_json::to_vec_pretty(enrolment)?,
    )
}

/// A file its owner alone can read (mode 600, in a folder of mode 700),
/// written beside it and renamed into place. The file beside has a name no
/// other writer uses, this process's or another's, so two writers (the CLI
/// and the service, or two of the service's threads) never share one
/// half-written file, and one that fails takes only its own away.
pub(crate) fn keep_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let folder = path.parent().expect("the file has a folder");
    std::fs::create_dir_all(folder).with_context(|| format!("making {}", folder.display()))?;
    let name = path
        .file_name()
        .expect("the file has a name")
        .to_string_lossy();
    let beside = folder.join(format!(
        "{name}.{}.{}.new",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700));
    }
    let written = options
        .open(&beside)
        .with_context(|| format!("writing {}", beside.display()))
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()?;
            Ok(())
        })
        .and_then(|()| {
            std::fs::rename(&beside, path).with_context(|| format!("writing {}", path.display()))
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    written
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Which connection a request goes over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Via {
    /// A small request to the control plane: 20 seconds in all.
    Control,
    /// A report, over IPv4: the control plane points this instance's name
    /// at the address a signed report came from, and that record is an A
    /// record. (An IPv6 control plane, such as one at `[::1]` while it is
    /// worked on, is reached as it is.)
    Report,
    /// A part of a backup, up to 64 MiB: ten seconds to connect, and five
    /// minutes to send or fetch it, which an ordinary uplink needs.
    Transfer,
    /// Telepathy's pull, which the relay holds while nothing is waiting:
    /// 10 seconds as this machine asks (25 at most), so a minute in all
    /// covers it.
    Held,
}

fn client(via: Via, url: &str) -> Result<reqwest::blocking::Client> {
    let mut builder = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("omnimem/", env!("CARGO_PKG_VERSION")));
    builder = match via {
        Via::Transfer => builder
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_mins(5)),
        Via::Held => builder
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_mins(1)),
        Via::Control | Via::Report => builder.timeout(Duration::from_secs(20)),
    };
    if via == Via::Report && !names_an_ipv6_host(url) {
        builder = builder.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    }
    builder
        .build()
        .context("setting up the connection to OmniMem Cloud")
}

/// Whether a URL's host is an IPv6 address, written in brackets.
fn names_an_ipv6_host(url: &str) -> bool {
    url.split_once("://")
        .is_some_and(|(_, rest)| rest.starts_with('['))
}

/// The most of a control plane's answer that is read: its answers are small
/// JSON, and one that isn't is not read into memory whole.
const ANSWER_LIMIT: u64 = 1 << 20;

/// A response's body, if it is no longer than `limit` bytes.
pub(crate) fn body_bytes(response: reqwest::blocking::Response, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    response.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn body_text(response: reqwest::blocking::Response) -> Option<String> {
    use std::io::Read;
    let mut text = String::new();
    response
        .take(ANSWER_LIMIT + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= ANSWER_LIMIT).then_some(text)
}

/// A response's body as JSON, if it is JSON (and no more than a megabyte).
pub(crate) fn answer(response: reqwest::blocking::Response) -> Option<serde_json::Value> {
    serde_json::from_str(&body_text(response)?).ok()
}

/// What the control plane said went wrong, in its own words when it gave any.
pub(crate) fn refusal(response: reqwest::blocking::Response) -> anyhow::Error {
    let status = response.status();
    let said = answer(response).and_then(|body| body["error"].as_str().map(str::to_owned));
    match said {
        Some(said) => anyhow!("OmniMem Cloud said: {said}"),
        None => anyhow!("OmniMem Cloud answered {status}"),
    }
}

/// The EC2 metadata service, which only an instance can reach.
const METADATA: &str = "http://169.254.169.254";

/// What AWS says this instance is, and AWS's signature over it.
pub struct AwsIdentity {
    /// The identity document, exactly as given: the signature is over
    /// these bytes.
    pub document: String,
    pub signature: String,
}

/// The instance identity document and its base64 signature, from the
/// metadata service (IMDSv2). Neither is a secret or a credential: the
/// document names the instance, its account, its region and the Marketplace
/// product it was launched from, and anyone can check the signature. `None`
/// on a machine that isn't an EC2 instance, which is no error: it enrols
/// without one.
pub fn aws_identity() -> Option<AwsIdentity> {
    identity_from(METADATA).ok()
}

fn identity_from(metadata: &str) -> Result<AwsIdentity> {
    // No proxy: the metadata service is on the instance's own link.
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let token = client
        .put(format!("{metadata}/latest/api/token"))
        .header("X-aws-ec2-metadata-token-ttl-seconds", "60")
        .send()?
        .error_for_status()?
        .text()?;
    let read = |what: &str| -> Result<String> {
        let text = client
            .get(format!(
                "{metadata}/latest/dynamic/instance-identity/{what}"
            ))
            .header("X-aws-ec2-metadata-token", token.trim())
            .send()?
            .error_for_status()?
            .text()?;
        // A real one is under 1 KB.
        if text.is_empty() || text.len() > 4096 {
            bail!("the metadata service's {what} isn't one");
        }
        Ok(text)
    };
    Ok(AwsIdentity {
        document: read("document")?,
        signature: read("signature")?,
    })
}

/// A name the control plane gave: host name characters only, since it is
/// printed and offered as a command's argument.
fn host_name(said: &serde_json::Value) -> Option<String> {
    said.as_str()
        .filter(|name| {
            (4..=253).contains(&name.len())
                && name.contains('.')
                && name.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                })
        })
        .map(str::to_owned)
}

/// What enrolling sends: the code, the public half of the key, a label if
/// one was given, and AWS's word for where this instance runs if it has it.
fn enrol_request(
    code: &str,
    public_key: &[u8],
    label: Option<&str>,
    aws: Option<&AwsIdentity>,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "code": code.trim(),
        "public_key": URL_SAFE_NO_PAD.encode(public_key),
    });
    if let Some(aws) = aws {
        body["aws"] =
            serde_json::json!({ "document": aws.document, "signature": aws.signature.trim() });
    }
    if let Some(label) = label {
        body["label"] = label.into();
    }
    body
}

/// Enrol this instance with a code its owner made. Makes the key, sends the
/// public half with the code (and, on an EC2 instance, AWS's word for where
/// it runs), and keeps what comes back.
pub fn enrol(data_dir: &Path, code: &str, label: Option<&str>) -> Result<Enrolment> {
    enrol_as(data_dir, code, label, aws_identity)
}

fn enrol_as(
    data_dir: &Path,
    code: &str,
    label: Option<&str>,
    identity: impl FnOnce() -> Option<AwsIdentity>,
) -> Result<Enrolment> {
    if let Some(already) = enrolment(data_dir)? {
        bail!(
            "this instance is already enrolled as {} with {}: `omnimem cloud leave` first",
            already.instance_id,
            already.url
        );
    }
    let url = cloud_url()?;
    let aws = identity();
    let pair = Ed25519KeyPair::generate().map_err(|_| anyhow!("could not make a key"))?;
    let pkcs8 = pair
        .to_pkcs8()
        .map_err(|_| anyhow!("could not make a key"))?;
    let body = enrol_request(code, pair.public_key().as_ref(), label, aws.as_ref());
    // Over IPv4, as a report is: the instance's name points at where this
    // came from.
    let response = client(Via::Report, &url)?
        .post(format!("{url}/v1/enrol"))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&body)?)
        .send()
        .with_context(|| format!("could not reach {url}"))?;
    if !response.status().is_success() {
        return Err(refusal(response));
    }
    let said = answer(response).ok_or_else(|| anyhow!("OmniMem Cloud's answer wasn't JSON"))?;
    let instance_id = said["instance_id"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .ok_or_else(|| anyhow!("OmniMem Cloud's answer has no instance id"))?
        .to_owned();
    let enrolment = Enrolment {
        url,
        instance_id,
        enrolled_at: now(),
        name: host_name(&said["name"]),
        key: URL_SAFE_NO_PAD.encode(pkcs8.as_ref()),
        // 32 bytes, or it is nothing: a key that can't be one is no key.
        offers_key: said["tunnel_key"]
            .as_str()
            .filter(|key| URL_SAFE_NO_PAD.decode(key).is_ok_and(|raw| raw.len() == 32))
            .map(str::to_owned),
    };
    keep(data_dir, &enrolment)?;
    Ok(enrolment)
}

/// The headers a signed request carries: the time, a signature over the
/// protocol version, method, path, time and the body's SHA-256, and that
/// SHA-256 itself, so a large body can be checked as it is stored without
/// being read twice.
fn signed(
    enrolment: &Enrolment,
    method: &str,
    path: &str,
    timestamp: u64,
    body: &[u8],
) -> Result<[(&'static str, String); 3]> {
    let digest: String = Sha256::digest(body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let message = format!("omnimem-cloud-v1\n{method}\n{path}\n{timestamp}\n{digest}");
    let signature = enrolment.key()?.sign(message.as_bytes());
    Ok([
        ("x-omnimem-timestamp", timestamp.to_string()),
        (
            "x-omnimem-signature",
            URL_SAFE_NO_PAD.encode(signature.as_ref()),
        ),
        ("x-omnimem-content-sha256", digest),
    ])
}

/// The time of the last signed request this process sent. Requests go one
/// at a time and each with a later time than the last, since the control
/// plane takes them only in order: the reporter, the tunnel and backups
/// would otherwise overtake each other and be refused. It is held while a
/// request is answered, a backup's part included, so what polls on a timer
/// uses [`try_send_signed`] and waits for its next turn instead.
static LAST_SIGNED: std::sync::Mutex<u64> = std::sync::Mutex::new(0);

/// Set while the request holding [`LAST_SIGNED`] is telepathy's held pull,
/// which ends within 10 seconds whatever happens (25 at the very most). A poll that finds one
/// waits for it, rather than giving up its turn as it would behind a
/// backup's upload: a machine that has joined spends most of its time in a
/// held pull, and the reporter and the tunnel would otherwise rarely get in.
static HELD_POLL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the control plane says of a request whose time isn't after the
/// last one it took from this instance (`signedOver` in omnimem-cloud).
const SEEN_ALREADY: &str = "that request has been seen already";

pub(crate) fn send_signed(
    enrolment: &Enrolment,
    method: reqwest::Method,
    path: &str,
    body: Vec<u8>,
) -> Result<reqwest::blocking::Response> {
    send_signed_via(Via::Control, enrolment, method, path, body)
}

pub(crate) fn send_signed_via(
    via: Via,
    enrolment: &Enrolment,
    method: reqwest::Method,
    path: &str,
    body: Vec<u8>,
) -> Result<reqwest::blocking::Response> {
    let mut last = LAST_SIGNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    send_holding(&mut last, via, enrolment, method, path, "", &[], body)
}

/// [`send_signed`], unless another request is being answered: then `None`
/// at once, for something on a timer to try at its next turn, rather than
/// wait behind a backup's upload.
pub(crate) fn try_send_signed(
    via: Via,
    enrolment: &Enrolment,
    method: reqwest::Method,
    path: &str,
    body: Vec<u8>,
) -> Result<Option<reqwest::blocking::Response>> {
    try_send_signed_with(via, enrolment, method, path, "", &[], body)
}

/// [`try_send_signed`] with a query string (which isn't signed, so nothing
/// that matters goes in it) and headers of its own.
pub(crate) fn try_send_signed_with(
    via: Via,
    enrolment: &Enrolment,
    method: reqwest::Method,
    path: &str,
    query: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> Result<Option<reqwest::blocking::Response>> {
    let mut last = match LAST_SIGNED.try_lock() {
        Ok(last) => last,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock)
            if HELD_POLL.load(std::sync::atomic::Ordering::Acquire) =>
        {
            LAST_SIGNED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
        Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
    };
    let held = via == Via::Held;
    if held {
        HELD_POLL.store(true, std::sync::atomic::Ordering::Release);
    }
    let sent = send_holding(
        &mut last, via, enrolment, method, path, query, headers, body,
    );
    if held {
        HELD_POLL.store(false, std::sync::atomic::Ordering::Release);
    }
    sent.map(Some)
}

#[allow(clippy::too_many_arguments)]
fn send_holding(
    last: &mut u64,
    via: Via,
    enrolment: &Enrolment,
    method: reqwest::Method,
    path: &str,
    query: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> Result<reqwest::blocking::Response> {
    let client = client(via, &enrolment.url)?;
    // Shared, not copied, each time it is sent: a part can be 64 MiB.
    let body = bytes::Bytes::from(body);
    // The control plane wants each request newer than the last, to the
    // second. Another process of this instance (a command run beside the
    // service, which has just sent several) may already be a few seconds
    // ahead of this one's clock, so a request refused as seen already is
    // sent again a little further on each time: 1, 2, 4, 8 and 16 seconds,
    // which stays well inside the five minutes a clock may be out by. Any
    // other refusal (a key it no longer takes, a clock that is out) is
    // answered at once: sending it again changes nothing.
    const TRIES: u32 = 6;
    for attempt in 0..TRIES {
        let ahead = if attempt == 0 { 0 } else { 1 << (attempt - 1) };
        let timestamp = (now() + ahead).max(*last + 1);
        *last = timestamp;
        let mut request = client
            .request(method.clone(), format!("{}{path}{query}", enrolment.url))
            .body(body.clone());
        for (name, value) in signed(enrolment, method.as_str(), path, timestamp, &body)? {
            request = request.header(name, value);
        }
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = request
            .send()
            .with_context(|| format!("could not reach {}", enrolment.url))?;
        if response.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let said = body_text(response)
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|body| body["error"].as_str().map(str::to_owned));
        match said {
            Some(said) if said == SEEN_ALREADY && attempt + 1 < TRIES => {}
            Some(said) => bail!("OmniMem Cloud said: {said}"),
            None => bail!(
                "OmniMem Cloud answered {}",
                reqwest::StatusCode::UNAUTHORIZED
            ),
        }
    }
    unreachable!("the loop returns or fails on its last pass")
}

/// Leave: the control plane forgets this instance's report and stops taking
/// its key, then the key is deleted here. If the control plane can't be
/// reached the key is kept, so leaving can be tried again.
pub fn leave(data_dir: &Path) -> Result<Enrolment> {
    let enrolment = enrolment(data_dir)?.ok_or_else(|| anyhow!("this instance isn't enrolled"))?;
    let path = format!("/v1/instances/{}", enrolment.instance_id);
    let response = send_signed(&enrolment, reqwest::Method::DELETE, &path, Vec::new())?;
    if !response.status().is_success() {
        return Err(refusal(response));
    }
    std::fs::remove_file(enrolment_path(data_dir))?;
    // The tunnel it set up goes with it, and the key made for it.
    crate::cloud_tunnel::forget(data_dir);
    // Telepathy can't go on without the enrolment: the running OmniMem sees
    // the file gone and stops recording.
    let _ = std::fs::remove_file(crate::cloud_telepathy::state_path(data_dir));
    Ok(enrolment)
}

/// Everything OmniMem Cloud is told about this instance. Numbers, a version
/// and a flag: there is deliberately no string a memory could end up in, and
/// no map with keys of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub version: &'static str,
    pub started_at: u64,
    pub memories: MemoryCounts,
    pub store_bytes: u64,
    pub queue_depth: u64,
    pub last_backup_at: Option<u64>,
    pub certificate_expires_at: Option<u64>,
    pub update_available: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MemoryCounts {
    pub episodic: u64,
    pub project: u64,
    pub knowledge: u64,
    pub preference: u64,
    pub skill: u64,
}

fn seconds(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// The newest backup file's time.
fn last_backup(dir: &Path) -> Option<u64> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|entry| entry.metadata().ok()?.modified().ok())
        .filter_map(seconds)
        .max()
}

/// What this instance would report now. `started_at` is when its services
/// started.
pub fn report(store: &Store, backup_dir: &Path, db: &Path, started_at: u64) -> Result<Report> {
    let counted = store.count_all_records()?;
    let count = |namespace| counted.get(&namespace).copied().unwrap_or(0) as u64;
    // The database and its write-ahead log.
    let store_bytes = [
        db.to_path_buf(),
        PathBuf::from(format!("{}-wal", db.display())),
    ]
    .iter()
    .filter_map(|path| std::fs::metadata(path).ok())
    .map(|meta| meta.len())
    .sum();
    let mut tls = omnimem_mcp::TlsSetup::from_env();
    tls.keep_in(crate::data_dir(db).join("acme"));
    Ok(Report {
        version: env!("CARGO_PKG_VERSION"),
        started_at,
        memories: MemoryCounts {
            episodic: count(Namespace::Episodic),
            project: count(Namespace::Project),
            knowledge: count(Namespace::Knowledge),
            preference: count(Namespace::Preference),
            skill: count(Namespace::Skill),
        },
        store_bytes,
        queue_depth: store.enrichment_pending()? as u64,
        last_backup_at: last_backup(backup_dir),
        certificate_expires_at: omnimem_mcp::certificate_expires_at(&tls),
        update_available: omnimem_engine::release::newer_release(store, env!("CARGO_PKG_VERSION"))
            .is_some(),
    })
}

/// [`report`] from a terminal, for `omnimem cloud report`: the store opened
/// without its vectors, and this moment standing in for the services' start.
pub fn report_preview(db: &Path) -> Result<Report> {
    let store = Store::open_lazy(db).with_context(|| format!("opening {}", db.display()))?;
    let backups = EngineConfig::from_env(crate::data_dir(db).join("backups")).backup_dir;
    report(&store, &backups, db, now())
}

/// Send one report. Answers with how long the control plane asks to wait
/// before the next.
/// Or `None` when another request is being answered (a backup going up,
/// say): then the report waits for its next turn rather than behind it.
pub fn send_report(enrolment: &Enrolment, report: &Report) -> Result<Option<Duration>> {
    let path = format!("/v1/instances/{}/report", enrolment.instance_id);
    let body = serde_json::to_vec(report)?;
    let sent = try_send_signed(
        Via::Report,
        enrolment,
        reqwest::Method::POST,
        &path,
        body.clone(),
    );
    // A machine with no IPv4 route reports as it can, without the A record.
    let response = match sent {
        Err(problem) if unreachable_over_ipv4(&problem) => {
            try_send_signed(Via::Control, enrolment, reqwest::Method::POST, &path, body)?
        }
        sent => sent?,
    };
    let Some(response) = response else {
        return Ok(None);
    };
    if !response.status().is_success() {
        return Err(refusal(response));
    }
    let every = answer(response)
        .and_then(|said| said["report_every_seconds"].as_u64())
        .unwrap_or(3600);
    Ok(Some(Duration::from_secs(every.clamp(SOONEST, LATEST))))
}

/// Whether sending over IPv4 failed for want of an IPv4 route.
fn unreachable_over_ipv4(problem: &anyhow::Error) -> bool {
    problem
        .chain()
        .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
        .any(reqwest::Error::is_connect)
}

/// Report for as long as the services run. An instance that isn't enrolled
/// costs a look for a file once a minute, so `omnimem cloud enrol` takes
/// effect without a restart, and nothing is sent anywhere until then.
pub fn run_reports(engine: &Arc<Engine>, db: &Path, stop: &AtomicBool) {
    let started_at = now();
    let data_dir = crate::data_dir(db);
    let mut said_why = false;
    if !crate::update::wait(stop, SETTLE) {
        return;
    }
    loop {
        let next = match enrolment(&data_dir) {
            Ok(None) => LOOK_EVERY,
            Ok(Some(enrolment)) => {
                let sent = report(engine.store(), &engine.config().backup_dir, db, started_at)
                    .and_then(|r| send_report(&enrolment, &r));
                match sent {
                    // Another request is going (a backup, say): next turn.
                    Ok(None) => Duration::from_secs(SOONEST),
                    Ok(Some(every)) => {
                        if !said_why {
                            info!(instance = %enrolment.instance_id, "reporting to OmniMem Cloud");
                        }
                        said_why = true;
                        every
                    }
                    Err(problem) => {
                        warn!("could not report to OmniMem Cloud: {problem:#}");
                        said_why = false;
                        Duration::from_secs(SOONEST)
                    }
                }
            }
            Err(problem) => {
                warn!("OmniMem Cloud: {problem:#}");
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
    use super::*;
    use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};

    #[test]
    fn the_control_plane_is_reached_over_https_or_on_this_machine() {
        for good in [
            DEFAULT_URL,
            "https://cloud.example.com",
            "http://127.0.0.1:8787",
            "http://localhost:8787",
        ] {
            check_url(good).unwrap();
        }
        for bad in [
            "http://cloud.example.com",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com:80",
            "ftp://127.0.0.1",
            "api.omnimem.cloud",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }

    fn enrolled() -> Enrolment {
        let pair = Ed25519KeyPair::generate().unwrap();
        Enrolment {
            url: "http://127.0.0.1:1".into(),
            instance_id: "inst_test".into(),
            enrolled_at: 1,
            name: None,
            key: URL_SAFE_NO_PAD.encode(pair.to_pkcs8().unwrap().as_ref()),
            offers_key: None,
        }
    }

    /// The dashboard is the control plane's address without its `api.`, and
    /// the panel's link is this instance's page there.
    #[test]
    fn the_dashboard_is_the_control_plane_without_its_api() {
        assert_eq!(dashboard_url(DEFAULT_URL), "https://omnimem.cloud");
        assert_eq!(
            dashboard_url("https://api.staging.example.org/"),
            "https://staging.example.org"
        );
        // One of your own with no `api.` serves its dashboard itself.
        assert_eq!(
            dashboard_url("https://cloud.example.org"),
            "https://cloud.example.org"
        );
        let mut enrolment = enrolled();
        enrolment.url = DEFAULT_URL.into();
        enrolment.instance_id = "inst_01JABCDEF".into();
        assert_eq!(
            account_url(&enrolment).as_deref(),
            Some("https://omnimem.cloud/app/instance?id=inst_01JABCDEF")
        );
        // An id that isn't one never goes in a link, nor an address that
        // `CLOUD_URL` wouldn't take.
        enrolment.instance_id = "inst\"><script>".into();
        assert_eq!(account_url(&enrolment), None);
        enrolment.instance_id = "inst_ok".into();
        enrolment.url = "javascript:alert(1)".into();
        assert_eq!(account_url(&enrolment), None);
        enrolment.url = "http://example.org".into();
        assert_eq!(account_url(&enrolment), None);
    }

    /// A control plane that refuses every request with this 401, counting
    /// how many it was sent.
    fn refusing(error: &'static str) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    if line.map_or(true, |l| l.is_empty()) {
                        break;
                    }
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = serde_json::json!({ "error": error }).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 401 Unauthorized\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, count)
    }

    #[test]
    fn only_a_request_refused_as_seen_already_is_sent_again() {
        use std::sync::atomic::Ordering;
        // A key it no longer takes: said at once, sent once.
        let (url, count) = refusing("not signed by this instance");
        let enrolment = Enrolment { url, ..enrolled() };
        let problem = send_signed(&enrolment, reqwest::Method::POST, "/v1/x", b"{}".to_vec())
            .unwrap_err()
            .to_string();
        assert!(problem.contains("not signed by this instance"), "{problem}");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // Seen already: tried again, further on each time, then given up.
        let (url, count) = refusing(SEEN_ALREADY);
        let enrolment = Enrolment { url, ..enrolled() };
        let problem = send_signed(&enrolment, reqwest::Method::POST, "/v1/x", b"{}".to_vec())
            .unwrap_err()
            .to_string();
        assert!(problem.contains("seen already"), "{problem}");
        assert_eq!(count.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn a_poll_waits_its_turn_rather_than_behind_a_long_request() {
        let (url, count) = refusing("not signed by this instance");
        let enrolment = Enrolment { url, ..enrolled() };
        let held = LAST_SIGNED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let polled = try_send_signed(
            Via::Control,
            &enrolment,
            reqwest::Method::POST,
            "/v1/x",
            Vec::new(),
        );
        drop(held);
        assert!(matches!(polled, Ok(None)), "skipped, not sent");
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn a_report_goes_over_ipv4_unless_the_control_plane_is_an_ipv6_address() {
        assert!(names_an_ipv6_host("http://[::1]:8787"));
        assert!(!names_an_ipv6_host("https://api.omnimem.cloud"));
        assert!(!names_an_ipv6_host("http://127.0.0.1:8787"));
        assert!(client(Via::Report, "http://[::1]:8787").is_ok());
        assert!(client(Via::Transfer, "https://api.omnimem.cloud").is_ok());
    }

    #[test]
    fn a_request_is_signed_over_its_method_path_time_and_body() {
        let enrolment = enrolled();
        let body = br#"{"queue_depth":0}"#;
        let [(_, at), (_, signature), (_, digest)] = signed(
            &enrolment,
            "POST",
            "/v1/instances/inst_test/report",
            1_795_000_000,
            body,
        )
        .unwrap();
        assert_eq!(
            digest,
            Sha256::digest(body)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        assert_eq!(at, "1795000000");
        let public = enrolment.key().unwrap().public_key().as_ref().to_vec();
        let verify = |message: &str| {
            UnparsedPublicKey::new(&ED25519, &public)
                .verify(
                    message.as_bytes(),
                    &URL_SAFE_NO_PAD.decode(&signature).unwrap(),
                )
                .is_ok()
        };
        // The line the control plane rebuilds, with the body's SHA-256.
        let hash: String = Sha256::digest(body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let message =
            |path: &str, time: u64| format!("omnimem-cloud-v1\nPOST\n{path}\n{time}\n{hash}");
        assert!(verify(&message(
            "/v1/instances/inst_test/report",
            1_795_000_000
        )));
        assert!(!verify(&message(
            "/v1/instances/inst_other/report",
            1_795_000_000
        )));
        assert!(!verify(&message(
            "/v1/instances/inst_test/report",
            1_795_000_001
        )));
    }

    #[test]
    fn the_enrolment_is_kept_for_this_user_only_and_never_printed() {
        let dir = std::env::temp_dir().join(format!("omnimem-cloud-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(enrolment(&dir).unwrap().is_none());
        let made = enrolled();
        keep(&dir, &made).unwrap();
        let read = enrolment(&dir).unwrap().unwrap();
        assert_eq!(read.instance_id, "inst_test");
        assert!(read.key().is_ok());
        assert!(
            !format!("{read:?}").contains(&made.key),
            "Debug must not show the key"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(enrolment_path(&dir))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Enrolling twice is refused before anything is sent anywhere.
        let again = enrol_as(&dir, "AAAA-BBBB-CCCC", None, || unreachable!()).unwrap_err();
        assert!(again.to_string().contains("already enrolled"), "{again}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A metadata service, as far as enrolling uses it: a token for a PUT,
    /// then the document and its signature for that token and no other.
    fn metadata_service() -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                let headers: Vec<String> = lines
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .map(|line| line.to_ascii_lowercase())
                    .collect();
                let has = |header: &str| headers.iter().any(|line| line == header);
                let body = match request.as_str() {
                    "PUT /latest/api/token HTTP/1.1"
                        if has("x-aws-ec2-metadata-token-ttl-seconds: 60") =>
                    {
                        "made-up-token\n"
                    }
                    "GET /latest/dynamic/instance-identity/document HTTP/1.1"
                        if has("x-aws-ec2-metadata-token: made-up-token") =>
                    {
                        "{\n  \"region\" : \"eu-west-1\"\n}"
                    }
                    "GET /latest/dynamic/instance-identity/signature HTTP/1.1"
                        if has("x-aws-ec2-metadata-token: made-up-token") =>
                    {
                        "c2lnbmVk\n"
                    }
                    _ => "",
                };
                let status = if body.is_empty() {
                    "401 Unauthorized"
                } else {
                    "200 OK"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        address
    }

    #[test]
    fn the_identity_document_is_read_with_a_token_and_kept_byte_for_byte() {
        let identity = identity_from(&metadata_service()).unwrap();
        // Its own spacing and all: the signature is over exactly this.
        assert_eq!(identity.document, "{\n  \"region\" : \"eu-west-1\"\n}");
        assert_eq!(identity.signature.trim(), "c2lnbmVk");
    }

    #[test]
    fn a_machine_with_no_metadata_service_enrols_without_proof() {
        // A port nothing listens on, standing in for a machine that isn't
        // an EC2 instance.
        let nothing = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", nothing.local_addr().unwrap());
        drop(nothing);
        let none = identity_from(&address).ok();
        assert!(none.is_none());

        // What it sends says nothing about where it runs.
        let sent = enrol_request(" AAAA-BBBB-CCCC\n", &[7; 32], Some("laptop"), none.as_ref());
        let fields: Vec<&str> = sent
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(fields, ["code", "public_key", "label"]);
        assert_eq!(sent["code"], "AAAA-BBBB-CCCC");

        // An EC2 instance sends the document as it was read, and the
        // signature without the line end the metadata service adds.
        let aws = identity_from(&metadata_service()).unwrap();
        let sent = enrol_request("AAAA-BBBB-CCCC", &[7; 32], None, Some(&aws));
        assert_eq!(
            sent["aws"]["document"],
            "{\n  \"region\" : \"eu-west-1\"\n}"
        );
        assert_eq!(sent["aws"]["signature"], "c2lnbmVk");
    }

    #[test]
    fn a_name_from_the_control_plane_is_a_host_name_or_nothing() {
        let name = |text: &str| host_name(&serde_json::Value::from(text));
        assert_eq!(
            name("team-memory.eu-west-1.omnimem.cloud").as_deref(),
            Some("team-memory.eu-west-1.omnimem.cloud")
        );
        for bad in [
            "",
            "a..b",
            "-a.b.c",
            "a b.c",
            "a.b;rm -rf",
            "A.b.c",
            "a.b.c\n",
            "$(x).b.c",
            // One label alone isn't a name under a domain, and no label is
            // longer than DNS allows.
            "localhost",
        ] {
            assert_eq!(name(bad), None, "{bad}");
        }
        let long = format!("{}.omnimem.cloud", "a".repeat(64));
        assert_eq!(name(&long), None);
        let longest = format!("{}.omnimem.cloud", "a".repeat(63));
        assert_eq!(name(&longest).as_deref(), Some(longest.as_str()));
        assert_eq!(host_name(&serde_json::Value::Null), None);
    }

    /// The control plane refuses a report with a field it doesn't know, so
    /// this list and its `src/report.ts` change together or not at all.
    #[test]
    fn a_report_is_these_fields_and_no_others() {
        let report = Report {
            version: "7.2.0",
            started_at: 1,
            memories: MemoryCounts::default(),
            store_bytes: 2,
            queue_depth: 3,
            last_backup_at: None,
            certificate_expires_at: Some(4),
            update_available: false,
        };
        let json = serde_json::to_value(&report).unwrap();
        let keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "version",
                "started_at",
                "memories",
                "store_bytes",
                "queue_depth",
                "last_backup_at",
                "certificate_expires_at",
                "update_available"
            ]
        );
        let namespaces: Vec<&str> = json["memories"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            namespaces,
            ["episodic", "project", "knowledge", "preference", "skill"]
        );
        // The only string in it is the version.
        let strings = json
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, value)| value.is_string())
            .count();
        assert_eq!(strings, 1);
    }
}
