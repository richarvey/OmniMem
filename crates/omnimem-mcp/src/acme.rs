//! A certificate OmniMem fetches for itself: `MCP_ACME_DOMAIN` names what it
//! is for, and Let's Encrypt (or the authority `MCP_ACME_DIRECTORY` points
//! at) is asked for it over ACME, RFC 8555.
//!
//! The name is proved with the TLS-ALPN-01 challenge, RFC 8737: the
//! authority connects to port 443 of the name offering the `acme-tls/1`
//! protocol, and is shown a throwaway self-signed certificate carrying a
//! digest only this account could have made. So it needs no port 80, no
//! second listener and no DNS credentials, only that port 443 of the name
//! reaches this server. It can't prove a wildcard.
//!
//! The account and the certificate are kept beside the database, the keys
//! readable by OmniMem's user alone, so a restart asks for nothing. A
//! certificate is renewed two thirds of the way through its life, and a
//! failed attempt waits longer each time before the next, since an authority
//! counts failures against the name.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum_server::accept::Accept;
use axum_server::tls_rustls::RustlsAcceptor;
use bytes::Bytes;
use http_body_util::BodyExt;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType,
    HttpClient, Identifier, NewAccount, NewOrder, Order, OrderStatus, RetryPolicy,
};
use omnimem_core::env::{ACME_DOMAIN, ACME_ROOT};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::tls::{AcmeSetup, certified_pem, provider};

/// The protocol a certificate authority offers when it comes to check a
/// name, and nothing else ever does.
pub(crate) const ACME_TLS: &[u8] = b"acme-tls/1";

/// How long one attempt may take, start to finish.
const ATTEMPT: Duration = Duration::from_secs(300);
/// How long the authority gets to check the names once told they are ready.
const VALIDATION: Duration = Duration::from_secs(90);
/// The longest sleep between looks at the clock, so a machine that was
/// suspended or had its clock set still renews in time.
const LONGEST_SLEEP: Duration = Duration::from_secs(3600);
/// What each failure in a row multiplies the first wait by: with two minutes
/// that is 2, 10 and 30 minutes, then 1, 3 and 6 hours.
const BACKOFF: [u32; 6] = [1, 5, 15, 30, 90, 180];

/// Which certificate a connection is shown: the one being served, or, for an
/// authority checking a name, that name's answer.
#[derive(Debug, Default)]
pub(crate) struct Certificates {
    serving: RwLock<Option<Arc<CertifiedKey>>>,
    answers: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl Certificates {
    fn serve(&self, certificate: CertifiedKey) {
        *self.serving.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(certificate));
    }

    fn serving(&self) -> Option<Arc<CertifiedKey>> {
        self.serving
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn answer(&self, name: &str, certificate: CertifiedKey) {
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_ascii_lowercase(), Arc::new(certificate));
    }

    fn forget_answers(&self) {
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let checking = hello
            .alpn()
            .is_some_and(|mut offered| offered.any(|protocol| protocol == ACME_TLS));
        if checking {
            // Only for a name being proved right now. Anyone else offering
            // the protocol gets no certificate, so no handshake.
            let name = hello.server_name()?.to_ascii_lowercase();
            return self
                .answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&name)
                .cloned();
        }
        self.serving()
    }
}

/// Clears the answers when an attempt ends, however it ends.
struct Answering<'a>(&'a Certificates);

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.0.forget_answers();
    }
}

/// Ends a connection that negotiated `acme-tls/1` once its handshake is
/// done, as RFC 8737 asks: the challenge certificate is not one to speak
/// HTTP behind.
#[derive(Clone)]
pub(crate) struct ChallengesEndAtTheHandshake(pub RustlsAcceptor);

impl<S> Accept<TcpStream, S> for ChallengesEndAtTheHandshake
where
    RustlsAcceptor: Accept<TcpStream, S>,
    <RustlsAcceptor as Accept<TcpStream, S>>::Future: Send + 'static,
    <RustlsAcceptor as Accept<TcpStream, S>>::Stream: HasAlpn,
{
    type Stream = <RustlsAcceptor as Accept<TcpStream, S>>::Stream;
    type Service = <RustlsAcceptor as Accept<TcpStream, S>>::Service;
    type Future = Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let accepting = self.0.accept(stream, service);
        Box::pin(async move {
            let (stream, service) = accepting.await?;
            if stream.alpn() == Some(ACME_TLS) {
                return Err(io::Error::other("a certificate authority's check, done"));
            }
            Ok((stream, service))
        })
    }
}

/// The protocol a finished handshake settled on.
pub(crate) trait HasAlpn {
    fn alpn(&self) -> Option<&[u8]>;
}

impl HasAlpn for tokio_rustls::server::TlsStream<TcpStream> {
    fn alpn(&self) -> Option<&[u8]> {
        self.get_ref().1.alpn_protocol()
    }
}

/// Where one authority's account and certificate are kept.
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    account: PathBuf,
    bundle: PathBuf,
}

impl Kept {
    /// A folder for each directory, so a staging certificate is never taken
    /// for a real one after the setting changes. Only the paths: nothing is
    /// made.
    fn at(setup: &AcmeSetup) -> Result<(Self, PathBuf, PathBuf), String> {
        let root = setup.folder.as_ref().ok_or_else(|| {
            format!("{ACME_DOMAIN} is set but nothing says where to keep the certificate")
        })?;
        let host = setup
            .directory
            .trim_start_matches("https://")
            .split(['/', ':', '?'])
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            .collect::<String>();
        let digest = Sha256::digest(setup.directory.as_bytes());
        let tag: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
        let folder = root.join(format!("{host}-{tag}"));
        let kept = Self {
            account: folder.join("account.json"),
            bundle: folder.join("identity.pem"),
        };
        Ok((kept, root.clone(), folder))
    }

    fn open(setup: &AcmeSetup) -> Result<Self, String> {
        let (kept, root, folder) = Self::at(setup)?;
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("making {} for the certificate: {e}", folder.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&root, &folder] {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
            }
        }
        Ok(kept)
    }

    /// The certificate on disk, if there is a whole one.
    fn read(&self) -> Option<CertifiedKey> {
        let folder = self.bundle.parent()?;
        let pair = match std::fs::read_to_string(&self.bundle) {
            Ok(pem) => certified_pem(&pem, &pem),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Earlier builds kept two files. Use them without reissuing;
                // the next renewal publishes the first complete bundle.
                let chain = match std::fs::read_to_string(folder.join("cert.pem")) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
                    other => other,
                };
                chain
                    .and_then(|chain| Ok((chain, std::fs::read_to_string(folder.join("key.pem"))?)))
                    .map_err(|e| e.to_string())
                    .and_then(|(chain, key)| certified_pem(&chain, &key))
            }
            Err(e) => Err(e.to_string()),
        };
        match pair {
            Ok(certificate) => Some(certificate),
            Err(problem) => {
                warn!(folder = %folder.display(), "the certificate kept from last time can't be used, asking for a new one: {problem}");
                None
            }
        }
    }

    /// Publish the same verified pair to disk and to the resolver. One
    /// rename commits the chain and key, including across a server restart.
    fn write(&self, chain: &str, key: &str) -> Result<CertifiedKey, String> {
        let pem = format!("{chain}\n{key}");
        let certificate = certified_pem(&pem, &pem)?;
        write_private(&self.bundle, pem.as_bytes())?;
        Ok(certificate)
    }
}

/// Written beside and renamed, readable by this user only.
fn write_private(path: &Path, contents: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let suffix = getrandom::u64().map_err(|e| format!("creating a private temporary file: {e}"))?;
    let beside = path.with_extension(format!("{suffix:016x}.new"));
    let failed = |e: io::Error| format!("writing {}: {e}", path.display());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&beside).map_err(failed)?;
    let publish = || -> io::Result<()> {
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&beside, path)?;
        #[cfg(unix)]
        std::fs::File::open(path.parent().expect("the ACME directory"))?.sync_all()?;
        Ok(())
    };
    if let Err(e) = publish() {
        let _ = std::fs::remove_file(&beside);
        return Err(failed(e));
    }
    Ok(())
}

/// When to replace a certificate: two thirds of the way through its life, or
/// now (`None`) if it isn't for every name asked for or can't be read.
fn renew_at(leaf: &CertificateDer<'_>, domains: &[String]) -> Option<SystemTime> {
    use x509_parser::extensions::GeneralName;
    let (_, certificate) = x509_parser::parse_x509_certificate(leaf).ok()?;
    let names: Vec<String> = certificate
        .subject_alternative_name()
        .ok()??
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::DNSName(name) => Some(name.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if !domains.iter().all(|wanted| names.contains(wanted)) {
        return None;
    }
    let from = certificate.validity().not_before.timestamp();
    let to = certificate.validity().not_after.timestamp();
    if to <= from {
        return None;
    }
    let at = from + (to - from) / 3 * 2;
    Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(at).unwrap_or(0)))
}

/// When a certificate runs out, for the log.
fn days_left(leaf: &CertificateDer<'_>) -> Option<i64> {
    let (_, certificate) = x509_parser::parse_x509_certificate(leaf).ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some((certificate.validity().not_after.timestamp() - i64::try_from(now).ok()?) / 86_400)
}

/// When the certificate this setup serves runs out, in seconds since 1970:
/// the one fetched last, or the one in `MCP_TLS_CERT`. `None` without HTTPS,
/// or before there is a certificate.
pub fn certificate_expires_at(setup: &crate::tls::TlsSetup) -> Option<u64> {
    use crate::tls::TlsSetup;
    use rustls::pki_types::pem::PemObject as _;
    let path = match setup {
        TlsSetup::On(files) => files.cert.clone(),
        // One file holds the chain and then the key; the chain is read.
        TlsSetup::Acme(acme) => Kept::at(acme).ok()?.0.bundle,
        TlsSetup::Off | TlsSetup::Invalid(_) => return None,
    };
    let leaf = CertificateDer::pem_file_iter(path).ok()?.next()?.ok()?;
    let (_, certificate) = x509_parser::parse_x509_certificate(&leaf).ok()?;
    u64::try_from(certificate.validity().not_after.timestamp()).ok()
}

/// instant-acme's requests, sent by reqwest: the one HTTP client OmniMem
/// has, with the system's roots and aws-lc-rs.
struct Http(reqwest::Client);

impl HttpClient for Http {
    fn request(
        &self,
        request: http::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move {
            let other = |e: Box<dyn std::error::Error + Send + Sync>| instant_acme::Error::Other(e);
            let (parts, body) = request.into_parts();
            let body = match body.collect().await {
                Ok(body) => body.to_bytes(),
                Err(never) => match never {},
            };
            let request = reqwest::Request::try_from(http::Request::from_parts(parts, body))
                .map_err(|e| other(Box::new(e)))?;
            let response = client
                .execute(request)
                .await
                .map_err(|e| other(Box::new(e)))?;
            Ok(BytesResponse::from(http::Response::from(response)))
        })
    }
}

fn http_client(setup: &AcmeSetup) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("omnimem/", env!("CARGO_PKG_VERSION")));
    if let Some(root) = &setup.root {
        let pem = std::fs::read(root)
            .map_err(|e| format!("{ACME_ROOT} ({}) could not be read: {e}", root.display()))?;
        let root = reqwest::Certificate::from_pem(&pem).map_err(|e| {
            format!(
                "{ACME_ROOT} ({}) is not a PEM certificate: {e}",
                root.display()
            )
        })?;
        builder = builder.tls_certs_merge([root]);
    }
    builder
        .build()
        .map_err(|e| format!("setting up the certificate authority's client: {e}"))
}

/// What `serve_with` needs to answer HTTPS with a fetched certificate.
pub(crate) struct Fetching {
    pub certificates: Arc<Certificates>,
    setup: AcmeSetup,
    kept: Kept,
    http: reqwest::Client,
}

/// Before the port is taken: the folder, the client, and last time's
/// certificate if there is one, so a restart serves at once. Anything wrong
/// with the settings is an error here, not something found at renewal.
pub(crate) fn start(setup: &AcmeSetup) -> Result<Fetching, String> {
    let kept = Kept::open(setup)?;
    let http = http_client(setup)?;
    let certificates = Arc::new(Certificates::default());
    if let Some(certificate) = kept.read() {
        certificates.serve(certificate);
    }
    Ok(Fetching {
        certificates,
        setup: setup.clone(),
        kept,
        http,
    })
}

impl Fetching {
    /// Fetch the certificate when there is none, renew it when it is due.
    /// Runs until `shutdown`.
    pub(crate) async fn keep_renewed(self, shutdown: CancellationToken) {
        let names = self.setup.domains.join(", ");
        let mut failures = 0usize;
        let mut not_before = UNIX_EPOCH;
        loop {
            let serving = self.certificates.serving();
            let due = serving
                .as_ref()
                .and_then(|pair| renew_at(pair.cert.first()?, &self.setup.domains))
                .unwrap_or(UNIX_EPOCH)
                .max(not_before);
            let wait = due
                .duration_since(SystemTime::now())
                .unwrap_or_default()
                .min(LONGEST_SLEEP);
            if !wait.is_zero() {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait) => continue,
                }
            }
            info!(names = %names, directory = %self.setup.directory, "asking for a certificate");
            let attempt = tokio::time::timeout(ATTEMPT, self.obtain());
            let outcome = tokio::select! {
                () = shutdown.cancelled() => return,
                outcome = attempt => outcome,
            };
            match outcome.unwrap_or_else(|_| Err("it took more than five minutes".into())) {
                Ok(certificate) => {
                    let days = certificate.cert.first().and_then(days_left);
                    self.certificates.serve(certificate);
                    failures = 0;
                    not_before = UNIX_EPOCH;
                    info!(names = %names, days_left = ?days, "serving a new certificate");
                }
                Err(problem) => {
                    let wait = self.setup.retry_after * BACKOFF[failures.min(BACKOFF.len() - 1)];
                    failures += 1;
                    not_before = SystemTime::now() + wait;
                    let meanwhile = if serving.is_some() {
                        "the certificate already here carries on being served"
                    } else {
                        "until there is one, nothing can connect over HTTPS"
                    };
                    warn!(
                        names = %names,
                        retry_in_seconds = wait.as_secs(),
                        "no certificate: {problem}. {meanwhile}"
                    );
                }
            }
        }
    }

    async fn obtain(&self) -> Result<CertifiedKey, String> {
        let account = self.account().await?;
        let identifiers: Vec<Identifier> = self
            .setup
            .domains
            .iter()
            .map(|name| Identifier::Dns(name.clone()))
            .collect();
        let mut order = account
            .new_order(&NewOrder::new(&identifiers))
            .await
            .map_err(|e| format!("the order was refused: {e}"))?;

        let _answering = Answering(&self.certificates);
        {
            let mut authorizations = order.authorizations();
            while let Some(next) = authorizations.next().await {
                let mut authorization = next.map_err(|e| e.to_string())?;
                let name = authorization.identifier().to_string();
                match authorization.status {
                    AuthorizationStatus::Pending => {}
                    AuthorizationStatus::Valid => continue,
                    other => {
                        return Err(format!(
                            "{name} can't be proved: its authorisation is {other:?}"
                        ));
                    }
                }
                let mut challenge = authorization
                    .challenge(ChallengeType::TlsAlpn01)
                    .ok_or_else(|| {
                        format!("the authority offers no tls-alpn-01 challenge for {name}, the only one OmniMem answers")
                    })?;
                let answer = answer_for(&name, challenge.key_authorization().digest().as_ref())?;
                self.certificates.answer(&name, answer);
                challenge.set_ready().await.map_err(|e| e.to_string())?;
            }
        }

        let patience = RetryPolicy::default().timeout(VALIDATION);
        let status = order
            .poll_ready(&patience)
            .await
            .map_err(|e| e.to_string())?;
        if status != OrderStatus::Ready {
            return Err(why(&mut order).await);
        }
        let key = order.finalize().await.map_err(|e| e.to_string())?;
        let chain = order
            .poll_certificate(&patience)
            .await
            .map_err(|e| e.to_string())?;
        self.kept.write(&chain, &key)
    }

    /// The account from last time, or a new one. Setting `MCP_ACME_DOMAIN`
    /// is what agrees to the authority's terms, which the guide says.
    async fn account(&self) -> Result<Account, String> {
        let builder = || Account::builder_with_http(Box::new(Http(self.http.clone())));
        let kept = std::fs::read_to_string(&self.kept.account)
            .ok()
            .and_then(|text| serde_json::from_str::<AccountCredentials>(&text).ok());
        if let Some(credentials) = kept {
            return builder()
                .from_credentials(credentials)
                .await
                .map_err(|e| format!("the authority could not be reached: {e}"));
        }
        let contact = self
            .setup
            .email
            .as_ref()
            .map(|email| format!("mailto:{email}"));
        let contacts: Vec<&str> = contact.iter().map(String::as_str).collect();
        let (account, credentials) = builder()
            .create(
                &NewAccount {
                    contact: &contacts,
                    terms_of_service_agreed: true,
                    only_return_existing: false,
                },
                self.setup.directory.clone(),
                None,
            )
            .await
            .map_err(|e| format!("no account could be made: {e}"))?;
        let json = serde_json::to_vec(&credentials).map_err(|e| e.to_string())?;
        write_private(&self.kept.account, &json)?;
        Ok(account)
    }
}

/// What the authority said about the names it could not check.
async fn why(order: &mut Order) -> String {
    let mut reasons = Vec::new();
    let mut authorizations = order.authorizations();
    while let Some(Ok(mut authorization)) = authorizations.next().await {
        let name = authorization.identifier().to_string();
        let Ok(state) = authorization.refresh().await else {
            continue;
        };
        for challenge in &state.challenges {
            if let Some(problem) = &challenge.error {
                let said = problem
                    .detail
                    .clone()
                    .or_else(|| problem.r#type.clone())
                    .unwrap_or_else(|| "no reason given".into());
                reasons.push(format!("{name}: {said}"));
            }
        }
    }
    if reasons.is_empty() {
        "the authority could not check the name on port 443".into()
    } else {
        format!(
            "the authority could not check the name on port 443 ({})",
            reasons.join("; ")
        )
    }
}

/// The certificate RFC 8737 asks for: self-signed, for the one name, with
/// the digest of the key authorisation in a critical extension.
fn answer_for(name: &str, digest: &[u8]) -> Result<CertifiedKey, String> {
    let failed = |e: rcgen::Error| format!("making the challenge certificate: {e}");
    let mut params = rcgen::CertificateParams::new(vec![name.to_owned()]).map_err(failed)?;
    params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
    let key = rcgen::KeyPair::generate().map_err(failed)?;
    let certificate = params.self_signed(&key).map_err(failed)?;
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    // Not `CertifiedKey::from_der`, which reads the certificate to check the
    // key against it and refuses the critical extension it doesn't know.
    let key = provider()
        .key_provider
        .load_private_key(key)
        .map_err(|e| format!("making the challenge certificate: {e}"))?;
    Ok(CertifiedKey::new(vec![certificate.der().clone()], key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tls::served_by;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::{
        ClientConfig, ClientConnection, DigitallySignedStruct, ServerConnection, SignatureScheme,
    };
    use rustls_pki_types::{ServerName, UnixTime};

    const NAME: &str = "omnimem.test";

    fn made(names: &[&str], from: (i32, u8, u8), to: (i32, u8, u8)) -> (String, String) {
        let mut params = rcgen::CertificateParams::new(
            names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(),
        )
        .unwrap();
        params.not_before = rcgen::date_time_ymd(from.0, from.1, from.2);
        params.not_after = rcgen::date_time_ymd(to.0, to.1, to.2);
        let key = rcgen::KeyPair::generate().unwrap();
        (params.self_signed(&key).unwrap().pem(), key.serialize_pem())
    }

    /// A client that takes whatever certificate it is shown, so the test can
    /// look at which one that was.
    #[derive(Debug)]
    struct Anything;

    impl ServerCertVerifier for Anything {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    /// A handshake in memory. The leaf the client was shown and the protocol
    /// agreed, or `None` when the server would not shake hands.
    fn handshake(
        certificates: &Arc<Certificates>,
        name: &str,
        alpn: &[&[u8]],
    ) -> Option<(CertificateDer<'static>, Option<Vec<u8>>)> {
        let server = served_by(certificates.clone(), &[b"http/1.1", ACME_TLS]).unwrap();
        let mut client = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Anything))
            .with_no_client_auth();
        client.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
        let mut client = ClientConnection::new(
            Arc::new(client),
            ServerName::try_from(name.to_owned()).unwrap(),
        )
        .unwrap();
        let mut server = ServerConnection::new(server).unwrap();
        for _ in 0..20 {
            let mut wire = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut wire).unwrap();
            }
            if !wire.is_empty() {
                server.read_tls(&mut wire.as_slice()).unwrap();
                if server.process_new_packets().is_err() {
                    return None;
                }
            }
            let mut wire = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut wire).unwrap();
            }
            if !wire.is_empty() {
                client.read_tls(&mut wire.as_slice()).unwrap();
                if client.process_new_packets().is_err() {
                    return None;
                }
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                let leaf = client.peer_certificates()?.first()?.clone().into_owned();
                return Some((leaf, client.alpn_protocol().map(<[u8]>::to_vec)));
            }
        }
        None
    }

    fn leaf(pair: &CertifiedKey) -> CertificateDer<'static> {
        pair.cert[0].clone().into_owned()
    }

    #[test]
    fn an_authority_is_shown_the_answer_and_everyone_else_the_certificate() {
        let certificates = Arc::new(Certificates::default());
        assert!(
            handshake(&certificates, NAME, &[b"http/1.1"]).is_none(),
            "with no certificate yet there is nothing to shake hands with"
        );

        let (chain, key) = made(&[NAME], (2026, 1, 1), (2026, 4, 1));
        let real = certified_pem(&chain, &key).unwrap();
        let real_leaf = leaf(&real);
        certificates.serve(real);
        let answer = answer_for(NAME, &[7; 32]).unwrap();
        let answer_leaf = leaf(&answer);
        certificates.answer(NAME, answer);

        let (shown, agreed) = handshake(&certificates, NAME, &[b"http/1.1"]).unwrap();
        assert_eq!(shown, real_leaf);
        assert_eq!(agreed.as_deref(), Some(&b"http/1.1"[..]));

        let (shown, agreed) = handshake(&certificates, "OmniMem.Test", &[ACME_TLS]).unwrap();
        assert_eq!(shown, answer_leaf, "the authority sees the answer");
        assert_eq!(agreed.as_deref(), Some(ACME_TLS));
        let (_, extension) = x509_parser::parse_x509_certificate(&shown).unwrap();
        let acme = extension
            .extensions()
            .iter()
            .find(|e| e.oid.to_id_string() == "1.3.6.1.5.5.7.1.31")
            .expect("the acmeIdentifier extension");
        assert!(acme.critical);
        assert_eq!(acme.value, [&[0x04, 0x20][..], &[7; 32]].concat());

        assert!(
            handshake(&certificates, "other.test", &[ACME_TLS]).is_none(),
            "a name that isn't being proved gets no answer, and not the real certificate"
        );

        certificates.forget_answers();
        assert!(
            handshake(&certificates, NAME, &[ACME_TLS]).is_none(),
            "once the attempt is over the answer is gone"
        );
        assert!(handshake(&certificates, NAME, &[b"http/1.1"]).is_some());
    }

    #[test]
    fn a_certificate_is_renewed_two_thirds_of_the_way_through_its_life() {
        let (chain, key) = made(&[NAME, "second.test"], (2026, 1, 1), (2026, 4, 1));
        let pair = certified_pem(&chain, &key).unwrap();
        let wanted = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        // 90 days from 1 January: day 60 is 2 March.
        let day = |at: SystemTime| at.duration_since(UNIX_EPOCH).unwrap().as_secs() / 86_400;
        let first_of_january = 20_454;
        assert_eq!(
            renew_at(&pair.cert[0], &wanted(&[NAME])).map(day),
            Some(first_of_january + 60)
        );
        assert!(renew_at(&pair.cert[0], &wanted(&["second.test", NAME])).is_some());
        assert_eq!(
            renew_at(&pair.cert[0], &wanted(&[NAME, "third.test"])),
            None,
            "a certificate without one of the names is replaced now"
        );
    }

    #[test]
    fn a_certificate_that_cannot_be_read_for_its_names_or_dates_is_replaced_now() {
        let wanted = vec![NAME.to_owned()];
        // For an address and nothing else: no DNS name to match.
        let (chain, key) = made(&["192.0.2.7"], (2026, 1, 1), (2026, 4, 1));
        let by_address = certified_pem(&chain, &key).unwrap();
        assert_eq!(renew_at(&by_address.cert[0], &wanted), None);
        assert!(renew_at(&by_address.cert[0], &[]).is_some());
        // A life that ends before it starts.
        let (chain, key) = made(&[NAME], (2026, 4, 1), (2026, 1, 1));
        let backwards = certified_pem(&chain, &key).unwrap();
        assert_eq!(renew_at(&backwards.cert[0], &wanted), None);
        // Not a certificate at all.
        let nonsense = CertificateDer::from(vec![0x30, 0x03, 0x02, 0x01, 0x01]);
        assert_eq!(renew_at(&nonsense, &wanted), None);
        assert_eq!(days_left(&nonsense), None);

        let (chain, key) = made(&[NAME], (2020, 1, 1), (2020, 1, 11));
        let long_gone = certified_pem(&chain, &key).unwrap();
        assert!(days_left(&long_gone.cert[0]).unwrap() < -365);
    }

    #[test]
    fn a_kept_pair_that_cannot_be_used_is_asked_for_again() {
        let root =
            std::env::temp_dir().join(format!("omnimem-acme-unusable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let kept = Kept::open(&AcmeSetup {
            folder: Some(root.clone()),
            ..AcmeSetup::new(vec![NAME.into()], crate::tls::LETS_ENCRYPT)
        })
        .unwrap();
        let folder = kept.bundle.parent().unwrap();
        let (chain, key) = made(&[NAME], (2026, 1, 1), (2026, 4, 1));

        // An older build's certificate with its key gone.
        std::fs::write(folder.join("cert.pem"), &chain).unwrap();
        assert!(kept.read().is_none());
        // Its key, but another certificate's.
        let (_, other) = made(&[NAME], (2026, 1, 1), (2026, 4, 1));
        std::fs::write(folder.join("key.pem"), &other).unwrap();
        assert!(kept.read().is_none());
        std::fs::write(folder.join("key.pem"), &key).unwrap();
        assert!(kept.read().is_some());

        // A bundle that is there but isn't a file to read wins over the
        // older pair, and is not usable either.
        std::fs::create_dir(&kept.bundle).unwrap();
        assert!(kept.read().is_none());
        // And nothing can be published over it, which is said, not hidden.
        let problem = kept.write(&chain, &key).unwrap_err();
        assert!(
            problem.starts_with(&format!("writing {}:", kept.bundle.display())),
            "{problem}"
        );
        let left: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".new"))
            .collect();
        assert!(
            left.is_empty(),
            "a failed write leaves nothing behind: {left:?}"
        );

        let nowhere = root.join("no-such-folder").join("identity.pem");
        let problem = write_private(&nowhere, b"x").unwrap_err();
        assert!(
            problem.starts_with(&format!("writing {}:", nowhere.display())),
            "{problem}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_key_that_is_not_the_certificates_is_never_kept() {
        let (chain, _) = made(&[NAME], (2026, 1, 1), (2026, 4, 1));
        let (_, other) = made(&[NAME], (2026, 1, 1), (2026, 4, 1));
        let problem = certified_pem(&chain, &other).unwrap_err();
        assert!(problem.contains("does not go with"), "{problem}");
        assert!(certified_pem("", &other).is_err());
    }

    #[test]
    fn each_authority_keeps_its_own_folder_readable_by_this_user_only() {
        let root = std::env::temp_dir().join(format!("omnimem-acme-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let setup = |directory: &str| AcmeSetup {
            folder: Some(root.clone()),
            ..AcmeSetup::new(vec![NAME.into()], directory)
        };
        let real = Kept::open(&setup(crate::tls::LETS_ENCRYPT)).unwrap();
        let staging = Kept::open(&setup(crate::tls::LETS_ENCRYPT_STAGING)).unwrap();
        assert_ne!(real.bundle, staging.bundle);
        assert!(
            real.bundle
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("acme-v02.api.letsencrypt.org-"),
            "{}",
            real.bundle.display()
        );
        assert!(real.read().is_none(), "nothing kept yet");

        let (chain, key) = made(&[NAME], (2026, 1, 1), (2026, 4, 1));
        let folder = real.bundle.parent().unwrap();
        write_private(&folder.join("cert.pem"), chain.as_bytes()).unwrap();
        write_private(&folder.join("key.pem"), key.as_bytes()).unwrap();
        let old = leaf(&real.read().expect("the legacy pair"));

        let (renewal, next_key) = made(&[NAME], (2026, 3, 1), (2026, 6, 1));
        std::fs::write(real.bundle.with_extension("unfinished.new"), &renewal).unwrap();
        assert_eq!(leaf(&real.read().unwrap()), old, "interrupted first write");
        let new = leaf(&real.write(&renewal, &next_key).unwrap());
        assert_ne!(old, new);
        assert_eq!(
            leaf(&real.read().unwrap()),
            new,
            "prefer the committed bundle"
        );
        assert!(real.write(&chain, &next_key).is_err());
        assert_eq!(
            leaf(&real.read().unwrap()),
            new,
            "a bad renewal keeps the pair"
        );
        assert!(
            staging.read().is_none(),
            "a real certificate is not a staging one"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&real.bundle), 0o600);
            assert_eq!(mode(folder), 0o700);
        }

        let nowhere = AcmeSetup::new(vec![NAME.into()], crate::tls::LETS_ENCRYPT);
        assert!(Kept::open(&nowhere).unwrap_err().contains(ACME_DOMAIN));
        let _ = std::fs::remove_dir_all(&root);
    }
}
