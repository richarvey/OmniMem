//! HTTPS from the binary itself, for a server with a certificate and nothing
//! in front of it: `MCP_TLS_CERT` and `MCP_TLS_KEY` name two PEM files, and
//! with both set the one port answers HTTPS and nothing else.
//!
//! The certificate is somebody else's to get and renew (certbot, a company
//! CA, Tailscale). What renews it replaces the files, so they are checked
//! every [`RELOAD_EVERY`] and a new pair is served from the next connection
//! on, without a restart. A pair that doesn't load (half written, or a key
//! that isn't the certificate's) leaves the old one being served.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum_server::tls_rustls::RustlsConfig;
use omnimem_core::env::{TLS_CERT, TLS_KEY};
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

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TlsSetup {
    /// Plain HTTP, for loopback or a proxy that does the HTTPS.
    #[default]
    Off,
    On(TlsFiles),
    /// One of the two settings without the other. Serving plain HTTP where
    /// HTTPS was asked for would be the worse surprise, so it refuses.
    Invalid(String),
}

impl TlsSetup {
    pub fn from_env() -> Self {
        Self::from_values(crate::http::var(TLS_CERT), crate::http::var(TLS_KEY))
    }

    fn from_values(cert: Option<String>, key: Option<String>) -> Self {
        match (cert, key) {
            (None, None) => Self::Off,
            (Some(cert), Some(key)) => Self::On(TlsFiles::new(cert, key)),
            (Some(_), None) => Self::Invalid(format!(
                "{TLS_CERT} is set without {TLS_KEY}: HTTPS needs both, the certificate and its key"
            )),
            (None, Some(_)) => Self::Invalid(format!(
                "{TLS_KEY} is set without {TLS_CERT}: HTTPS needs both, the certificate and its key"
            )),
        }
    }

    pub fn is_on(&self) -> bool {
        matches!(self, Self::On(_))
    }
}

/// Read the pair into what rustls serves, checking the key is the
/// certificate's own. Errors name the setting and the file, never the key.
pub fn load(files: &TlsFiles) -> Result<Arc<rustls::ServerConfig>, String> {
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
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let certified = CertifiedKey::from_der(chain, key, &provider).map_err(|e| {
        format!(
            "{TLS_KEY} ({}) does not go with {TLS_CERT} ({}): {e}",
            files.key.display(),
            files.cert.display()
        )
    })?;
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("setting up TLS: {e}"))?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified)));
    // HTTP/1.1 only, as the plain listener is.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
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

/// What changes when either file is replaced: time and size of both, read
/// through a symlink, since certbot's `live/` folder is all symlinks.
type Stamp = [Option<(SystemTime, u64)>; 2];

fn stamp(files: &TlsFiles) -> Stamp {
    [&files.cert, &files.key].map(|path| {
        std::fs::metadata(path)
            .ok()
            .and_then(|meta| Some((meta.modified().ok()?, meta.len())))
    })
}

/// Serve a renewed pair once it is on disk. Runs until `shutdown`.
pub(crate) async fn watch(files: TlsFiles, live: RustlsConfig, shutdown: CancellationToken) {
    let mut serving = stamp(&files);
    // A pair that failed is not tried, or complained about, again until it
    // changes: a renewal half way through fails once and then loads.
    let mut refused = serving;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(files.reload_every) => {}
        }
        let now = stamp(&files);
        if now == serving || now == refused {
            continue;
        }
        let loaded = {
            let files = files.clone();
            tokio::task::spawn_blocking(move || load(&files)).await
        };
        let Ok(loaded) = loaded else { continue };
        match loaded {
            Ok(config) => {
                live.reload_from_config(config);
                serving = now;
                refused = now;
                info!(cert = %files.cert.display(), "serving the renewed certificate");
            }
            Err(problem) => {
                refused = now;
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
        assert_eq!(TlsSetup::from_values(None, None), TlsSetup::Off);
        assert!(TlsSetup::from_values(Some("c.pem".into()), Some("k.pem".into())).is_on());
        for (cert, key, missing) in [
            (Some("c.pem".to_owned()), None, TLS_KEY),
            (None, Some("k.pem".to_owned()), TLS_CERT),
        ] {
            let TlsSetup::Invalid(problem) = TlsSetup::from_values(cert, key) else {
                panic!("one file alone must refuse");
            };
            assert!(problem.contains(&format!("without {missing}")), "{problem}");
        }
    }
}
