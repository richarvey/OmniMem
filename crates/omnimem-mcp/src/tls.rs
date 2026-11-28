//! HTTPS from the binary itself, for a server with a certificate and nothing
//! in front of it: `MCP_TLS_CERT` and `MCP_TLS_KEY` name two PEM files, and
//! with both set the one port answers HTTPS and nothing else.
//!
//! The certificate is somebody else's to get and renew (certbot, a company
//! CA, Tailscale). What renews it replaces the files, so they are checked
//! every [`RELOAD_EVERY`] and a new pair is served from the next connection
//! on, without a restart. A pair that doesn't load (half written, or a key
//! that isn't the certificate's) leaves the old one being served.
//!
//! Or OmniMem gets the certificate itself: `MCP_ACME_DOMAIN` names what it
//! is for, and `acme.rs` asks Let's Encrypt for it and renews it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum_server::tls_rustls::RustlsConfig;
use omnimem_core::env::{ACME_DIRECTORY, ACME_DOMAIN, ACME_EMAIL, ACME_ROOT, TLS_CERT, TLS_KEY};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// How often the two files are looked at for a renewed certificate.
pub const RELOAD_EVERY: Duration = Duration::from_secs(60);

/// The certificate chain and its key, as PEM files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    /// `MCP_TLS_CERT`: the server's certificate first, then any intermediates.
    pub cert: PathBuf,
    /// `MCP_TLS_KEY`
    pub key: PathBuf,
    /// How often the two files are looked at: [`RELOAD_EVERY`], and shorter
    /// only in tests.
    pub reload_every: Duration,
}

impl TlsFiles {
    pub fn new(cert: impl Into<PathBuf>, key: impl Into<PathBuf>) -> Self {
        Self {
            cert: cert.into(),
            key: key.into(),
            reload_every: RELOAD_EVERY,
        }
    }
}

/// Let's Encrypt's directory, which is where a certificate comes from when
/// `MCP_ACME_DIRECTORY` doesn't say otherwise.
pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
/// Its staging directory: certificates no client trusts, with rate limits
/// loose enough to try a setup against. `MCP_ACME_DIRECTORY=staging`.
pub const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

/// How long after a failed attempt the next one waits, at first. Later ones
/// wait longer: a certificate authority counts failures against the name.
pub const RETRY_AFTER: Duration = Duration::from_secs(120);

/// A certificate OmniMem asks for itself, over ACME.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcmeSetup {
    /// `MCP_ACME_DOMAIN`: the names on the certificate, the first one its
    /// subject. Lower case, and never a wildcard, which this challenge
    /// can't prove.
    pub domains: Vec<String>,
    /// `MCP_ACME_EMAIL`
    pub email: Option<String>,
    /// `MCP_ACME_DIRECTORY`, resolved to a URL.
    pub directory: String,
    /// `MCP_ACME_ROOT`: trust this root as well when talking to the
    /// directory, for an authority of your own.
    pub root: Option<PathBuf>,
    /// Where the account and the certificate are kept. Not a setting: the
    /// app puts it beside the database ([`TlsSetup::keep_in`]).
    pub folder: Option<PathBuf>,
    /// [`RETRY_AFTER`], and shorter only in tests.
    pub retry_after: Duration,
}

impl AcmeSetup {
    pub fn new(domains: Vec<String>, directory: impl Into<String>) -> Self {
        Self {
            domains,
            email: None,
            directory: directory.into(),
            root: None,
            folder: None,
            retry_after: RETRY_AFTER,
        }
    }

    fn from_values(
        domains: &str,
        email: Option<String>,
        directory: Option<String>,
        root: Option<String>,
    ) -> Result<Self, String> {
        let domains: Vec<String> = domains
            .split(',')
            .map(|name| name.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        if domains.is_empty() {
            return Err(format!(
                "{ACME_DOMAIN} names nothing to get a certificate for"
            ));
        }
        for name in &domains {
            if name.starts_with("*.") {
                return Err(format!(
                    "{ACME_DOMAIN} can't hold a wildcard ({name}): OmniMem proves a name by answering for it on port 443, which a wildcard has no one address for"
                ));
            }
            if !is_dns_name(name) {
                return Err(format!(
                    "{ACME_DOMAIN} should be a DNS name such as omnimem.example.com, not {name:?}"
                ));
            }
        }
        let directory = match directory.as_deref() {
            None => LETS_ENCRYPT.to_owned(),
            Some(word) if word.eq_ignore_ascii_case("staging") => LETS_ENCRYPT_STAGING.to_owned(),
            Some(url) if url.starts_with("https://") => url.to_owned(),
            Some(other) => {
                return Err(format!(
                    "{ACME_DIRECTORY} should be an https:// directory URL, or staging for Let's Encrypt's test certificates, not {other:?}"
                ));
            }
        };
        if let Some(email) = &email
            && (!email.contains('@') || email.contains(char::is_whitespace))
        {
            return Err(format!("{ACME_EMAIL} should be an email address"));
        }
        Ok(Self {
            email,
            root: root.map(PathBuf::from),
            ..Self::new(domains, directory)
        })
    }
}

/// A name a public certificate can be for: dotted labels of letters, digits
/// and hyphens. An address is not one.
fn is_dns_name(name: &str) -> bool {
    name.len() <= 253
        && name.contains('.')
        && name.parse::<std::net::IpAddr>().is_err()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
        && name
            .rsplit('.')
            .next()
            .is_some_and(|tld| tld.chars().any(|c| c.is_ascii_lowercase()))
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TlsSetup {
    /// Plain HTTP, for loopback or a proxy that does the HTTPS.
    #[default]
    Off,
    On(TlsFiles),
    /// HTTPS with a certificate OmniMem fetches and renews itself.
    Acme(AcmeSetup),
    /// A setting that is half made or makes no sense. Serving plain HTTP
    /// where HTTPS was asked for would be the worse surprise, so it refuses.
    Invalid(String),
}

impl TlsSetup {
    pub fn from_env() -> Self {
        let var = crate::http::var;
        Self::from_values(
            var(TLS_CERT),
            var(TLS_KEY),
            var(ACME_DOMAIN).map(|domains| {
                AcmeSetup::from_values(
                    &domains,
                    var(ACME_EMAIL),
                    var(ACME_DIRECTORY),
                    var(ACME_ROOT),
                )
            }),
        )
    }

    fn from_values(
        cert: Option<String>,
        key: Option<String>,
        acme: Option<Result<AcmeSetup, String>>,
    ) -> Self {
        match (cert, key, acme) {
            (None, None, None) => Self::Off,
            (None, None, Some(Ok(acme))) => Self::Acme(acme),
            (None, None, Some(Err(problem))) => Self::Invalid(problem),
            (Some(_), _, Some(_)) | (_, Some(_), Some(_)) => Self::Invalid(format!(
                "{ACME_DOMAIN} is set as well as {TLS_CERT} or {TLS_KEY}: either OmniMem fetches the certificate or you give it one, not both"
            )),
            (Some(cert), Some(key), None) => Self::On(TlsFiles::new(cert, key)),
            (Some(_), None, None) => Self::Invalid(format!(
                "{TLS_CERT} is set without {TLS_KEY}: HTTPS needs both, the certificate and its key"
            )),
            (None, Some(_), None) => Self::Invalid(format!(
                "{TLS_KEY} is set without {TLS_CERT}: HTTPS needs both, the certificate and its key"
            )),
        }
    }

    /// Whether the port answers HTTPS.
    pub fn is_on(&self) -> bool {
        matches!(self, Self::On(_) | Self::Acme(_))
    }

    /// The names a fetched certificate is for, which are also names the
    /// server is reached by.
    pub fn domains(&self) -> &[String] {
        match self {
            Self::Acme(acme) => &acme.domains,
            _ => &[],
        }
    }

    /// Keep a fetched certificate and its account in `folder`, unless the
    /// setup already says where.
    pub fn keep_in(&mut self, folder: impl Into<PathBuf>) {
        if let Self::Acme(acme) = self
            && acme.folder.is_none()
        {
            acme.folder = Some(folder.into());
        }
    }
}

/// Read the pair into what rustls serves, checking the key is the
/// certificate's own. Errors name the setting and the file, never the key.
pub fn load(files: &TlsFiles) -> Result<Arc<rustls::ServerConfig>, String> {
    let certified = certified(files)?;
    served_by(Arc::new(SingleCertAndKey::from(certified)), &[b"http/1.1"])
}

/// The two files as a certificate and the key that signs for it.
pub(crate) fn certified(files: &TlsFiles) -> Result<CertifiedKey, String> {
    // A publisher can commit the whole identity with one rename. Take one
    // snapshot too: two opens could straddle that rename during startup.
    if files.cert == files.key {
        let pem = std::fs::read_to_string(&files.cert).map_err(|e| {
            format!(
                "{TLS_CERT} ({}) could not be read: {e}",
                files.cert.display()
            )
        })?;
        return certified_pem(&pem, &pem)
            .map_err(|e| format!("{TLS_CERT} and {TLS_KEY} ({}): {e}", files.cert.display()));
    }
    let chain = CertificateDer::pem_file_iter(&files.cert)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| unreadable(TLS_CERT, &files.cert, &e))?;
    if chain.is_empty() {
        return Err(format!(
            "{TLS_CERT} ({}) holds no certificate: it should be a PEM file, the server's certificate first",
            files.cert.display()
        ));
    }
    let key = PrivateKeyDer::from_pem_file(&files.key)
        .map_err(|e| unreadable(TLS_KEY, &files.key, &e))?;
    CertifiedKey::from_der(chain, key, &provider()).map_err(|e| {
        format!(
            "{TLS_KEY} ({}) does not go with {TLS_CERT} ({}): {e}",
            files.key.display(),
            files.cert.display()
        )
    })
}

/// A PEM chain and its PEM key as what rustls serves, checked to go together.
pub(crate) fn certified_pem(chain: &str, key: &str) -> Result<CertifiedKey, String> {
    let chain = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("the certificate is not PEM: {e}"))?;
    if chain.is_empty() {
        return Err("no certificate in the chain".into());
    }
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
        .map_err(|e| format!("the key is not PEM: {e}"))?;
    CertifiedKey::from_der(chain, key, &provider())
        .map_err(|e| format!("the key does not go with the certificate: {e}"))
}

/// aws-lc-rs, named outright: the process default panics when two providers
/// are compiled in and nobody has installed one.
pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// What rustls serves, given who picks the certificate. HTTP/1.1 only, as
/// the plain listener is, plus whatever else `alpn` lists.
pub(crate) fn served_by(
    resolver: Arc<dyn rustls::server::ResolvesServerCert>,
    alpn: &[&[u8]],
) -> Result<Arc<rustls::ServerConfig>, String> {
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("setting up TLS: {e}"))?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    config.alpn_protocols = alpn.iter().map(|name| name.to_vec()).collect();
    Ok(Arc::new(config))
}

fn unreadable(setting: &str, path: &Path, error: &rustls_pki_types::pem::Error) -> String {
    format!("{setting} ({}) could not be read: {error}", path.display())
}

/// Says so once at start when anyone on the machine can read the key.
pub(crate) fn warn_if_key_is_public(files: &TlsFiles) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&files.key)
            && meta.permissions().mode() & 0o004 != 0
        {
            warn!(
                key = %files.key.display(),
                "{TLS_KEY} is readable by every user on this machine: chmod 600 it, or 640 with a group OmniMem is in"
            );
        }
    }
    #[cfg(not(unix))]
    let _ = files;
}

/// Read through symlinks (certbot's `live/` folder). On Unix a rename can
/// replace an inode with another of the same size within one clock tick.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: SystemTime,
    size: u64,
    #[cfg(unix)]
    inode: u64,
}

fn stamp(files: &TlsFiles) -> [Option<Stamp>; 2] {
    [&files.cert, &files.key].map(|path| {
        let meta = std::fs::metadata(path).ok()?;
        Some(Stamp {
            modified: meta.modified().ok()?,
            size: meta.len(),
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(&meta),
        })
    })
}

/// Serve a renewed pair once it is on disk. Runs until `shutdown`.
pub(crate) async fn watch(files: TlsFiles, live: RustlsConfig, shutdown: CancellationToken) {
    // Startup loaded the files before spawning this task. A renewal in that
    // gap must be picked up on the first poll. After that, don't retry (or
    // complain about) even a bad pair until it changes.
    let mut checked = None;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(files.reload_every) => {}
        }
        let now = stamp(&files);
        if checked == Some(now) {
            continue;
        }
        let loaded = {
            let files = files.clone();
            tokio::task::spawn_blocking(move || load(&files)).await
        };
        let Ok(loaded) = loaded else { continue };
        checked = Some(now);
        match loaded {
            Ok(config) => {
                live.reload_from_config(config);
                info!(cert = %files.cert.display(), "loaded the certificate from disk");
            }
            Err(problem) => {
                warn!("keeping the certificate already being served: {problem}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_needs_both_files() {
        assert_eq!(TlsSetup::from_values(None, None, None), TlsSetup::Off);
        assert!(TlsSetup::from_values(Some("c.pem".into()), Some("k.pem".into()), None).is_on());
        for (cert, key, missing) in [
            (Some("c.pem".to_owned()), None, TLS_KEY),
            (None, Some("k.pem".to_owned()), TLS_CERT),
        ] {
            let TlsSetup::Invalid(problem) = TlsSetup::from_values(cert, key, None) else {
                panic!("one file alone must refuse");
            };
            assert!(problem.contains(&format!("without {missing}")), "{problem}");
        }
    }

    fn acme(domains: &str, directory: Option<&str>) -> Result<AcmeSetup, String> {
        AcmeSetup::from_values(domains, None, directory.map(str::to_owned), None)
    }

    #[test]
    fn a_fetched_certificate_is_for_dns_names_from_lets_encrypt_by_default() {
        let setup = acme(" OmniMem.Example.com. , mcp.example.com", None).unwrap();
        assert_eq!(setup.domains, ["omnimem.example.com", "mcp.example.com"]);
        assert_eq!(setup.directory, LETS_ENCRYPT);
        assert_eq!(
            acme("a.example.com", Some("Staging")).unwrap().directory,
            LETS_ENCRYPT_STAGING
        );
        assert_eq!(
            acme("a.example.com", Some("https://ca.internal/acme/directory"))
                .unwrap()
                .directory,
            "https://ca.internal/acme/directory"
        );
        let setup = TlsSetup::from_values(None, None, Some(Ok(setup)));
        assert!(setup.is_on());
        assert_eq!(setup.domains().len(), 2);
    }

    #[test]
    fn what_no_authority_would_sign_refuses_to_start() {
        for (domains, directory, says) in [
            ("*.example.com", None, "wildcard"),
            ("192.0.2.7", None, "DNS name"),
            ("localhost", None, "DNS name"),
            ("omnimem.example.com/mcp", None, "DNS name"),
            (" , ", None, "names nothing"),
            (
                "a.example.com",
                Some("http://ca.internal/directory"),
                "https://",
            ),
        ] {
            let problem = acme(domains, directory).unwrap_err();
            assert!(problem.contains(says), "{domains}: {problem}");
        }
        let problem =
            AcmeSetup::from_values("a.example.com", Some("not an address".into()), None, None)
                .unwrap_err();
        assert!(problem.contains(ACME_EMAIL), "{problem}");
    }

    #[test]
    fn fetching_a_certificate_and_being_given_one_refuses_to_start() {
        let both = TlsSetup::from_values(
            Some("c.pem".into()),
            Some("k.pem".into()),
            Some(acme("a.example.com", None)),
        );
        assert!(
            matches!(&both, TlsSetup::Invalid(p) if p.contains("not both")),
            "{both:?}"
        );
        let bad = TlsSetup::from_values(None, None, Some(acme("*.example.com", None)));
        assert!(matches!(bad, TlsSetup::Invalid(_)));
    }

    #[test]
    fn the_app_says_where_a_fetched_certificate_is_kept_once() {
        let mut setup = TlsSetup::Acme(acme("a.example.com", None).unwrap());
        setup.keep_in("/data/acme");
        setup.keep_in("/elsewhere");
        let TlsSetup::Acme(acme) = setup else {
            unreachable!()
        };
        assert_eq!(acme.folder.as_deref(), Some(Path::new("/data/acme")));
    }
}
