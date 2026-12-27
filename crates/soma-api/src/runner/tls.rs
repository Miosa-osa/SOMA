use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, SystemTime},
};

use rustls::{
    SignatureScheme,
    client::ResolvesClientCert,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

/// How often the certificate files are checked for a renewal.
const WATCH_INTERVAL: Duration = Duration::from_secs(5);

/// One certificate of this runner, presented in every new handshake and reloaded on change: the
/// public one, over TCP and QUIC, the one of its links with peers, in both directions, and the one
/// it shows the control plane.
///
/// The files are re-read while their modification time or size is not that of the pair in
/// service. A renewal that cannot be loaded (a file not readable yet, a half-written one, a key
/// that does not match) leaves the previous certificate in service, so a bad push never takes the
/// listener down, and is tried again at every check until it loads.
pub struct CertificateStore {
    certificate: PathBuf,
    private_key: PathBuf,
    current: RwLock<Loaded>,
}

struct Loaded {
    key: Arc<CertifiedKey>,
    /// The files `key` was read from. Only a pair that loaded is recorded: what made one fail,
    /// such as its permissions, can be put right without changing its time or size.
    stamp: Stamp,
}

type Stamp = [(Option<SystemTime>, u64); 2];

impl CertificateStore {
    /// Loads the certificate chain and private key.
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error when either file is unreadable or they do not form a
    /// usable certified key.
    pub fn load(certificate: PathBuf, private_key: PathBuf) -> io::Result<Self> {
        let stamp = stamp(&certificate, &private_key);
        let key = Arc::new(certified_key(&certificate, &private_key)?);
        Ok(Self {
            certificate,
            private_key,
            current: RwLock::new(Loaded { key, stamp }),
        })
    }

    /// Re-reads the files if they are not the ones in service.
    ///
    /// Returns whether a new certificate was installed.
    ///
    /// # Errors
    ///
    /// Returns the load failure of a changed pair, on every call until it loads or the files are
    /// again the ones in service; the previous certificate stays in service.
    pub fn reload_if_changed(&self) -> io::Result<bool> {
        let stamp = stamp(&self.certificate, &self.private_key);
        if stamp == self.read().stamp {
            return Ok(false);
        }
        let key = Arc::new(certified_key(&self.certificate, &self.private_key)?);
        *self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Loaded { key, stamp };
        Ok(true)
    }

    /// The certified key in service now.
    #[must_use]
    pub fn current(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.read().key)
    }

    /// A TLS server configuration that resolves through this store.
    ///
    /// # Errors
    ///
    /// Returns the protocol-version failure of the crypto provider, which only a broken build
    /// produces.
    pub fn server_config(
        self: &Arc<Self>,
        alpn: &[&[u8]],
        tls13_only: bool,
    ) -> io::Result<rustls::ServerConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ServerConfig::builder_with_provider(provider);
        let builder = if tls13_only {
            builder.with_protocol_versions(&[&rustls::version::TLS13])
        } else {
            builder.with_safe_default_protocol_versions()
        }
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let mut config = builder
            .with_no_client_auth()
            .with_cert_resolver(self.resolver());
        config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
        Ok(config)
    }

    /// What a TLS configuration asks for the certificate in service, as a server or as a client.
    pub(crate) fn resolver(self: &Arc<Self>) -> Arc<Resolver> {
        Arc::new(Resolver(Arc::clone(self)))
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Loaded> {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Checks for a renewed certificate for the life of the process. `which` names it in the log.
pub async fn watch(store: Arc<CertificateStore>, which: &'static str) {
    let mut interval = tokio::time::interval(WATCH_INTERVAL);
    // A renewal that keeps failing is tried at every check and reported once per cause.
    let mut reported = None;
    loop {
        interval.tick().await;
        let watched = Arc::clone(&store);
        match tokio::task::spawn_blocking(move || watched.reload_if_changed()).await {
            Ok(Ok(reloaded)) => {
                reported = None;
                if reloaded {
                    eprintln!("soma-api: runner {which} certificate reloaded");
                }
            }
            Ok(Err(error)) => {
                let cause = error.to_string();
                if reported.as_ref() != Some(&cause) {
                    eprintln!(
                        "soma-api: runner {which} certificate reload failed, keeping the old one: {cause}"
                    );
                    reported = Some(cause);
                }
            }
            Err(error) => eprintln!("soma-api: runner {which} certificate watch failed: {error}"),
        }
    }
}

pub(crate) struct Resolver(Arc<CertificateStore>);

impl fmt::Debug for Resolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CertificateStore")
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.current())
    }
}

impl ResolvesClientCert for Resolver {
    fn resolve(
        &self,
        _issuers: &[&[u8]],
        _schemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        Some(self.0.current())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

fn certified_key(certificate: &Path, private_key: &Path) -> io::Result<CertifiedKey> {
    let chain = CertificateDer::pem_file_iter(certificate)
        .map_err(|error| pem_error(&error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| pem_error(&error))?;
    if chain.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the certificate file holds no certificate",
        ));
    }
    let key = PrivateKeyDer::from_pem_file(private_key).map_err(|error| pem_error(&error))?;
    let signing_key = rustls::crypto::ring::sign::any_supported_type(&key)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let certified = CertifiedKey::new(chain, signing_key);
    certified
        .keys_match()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(certified)
}

fn stamp(certificate: &Path, private_key: &Path) -> Stamp {
    let one = |path: &Path| {
        std::fs::metadata(path).map_or((None, 0), |metadata| {
            (metadata.modified().ok(), metadata.len())
        })
    };
    [one(certificate), one(private_key)]
}

fn pem_error(error: &rustls_pki_types::pem::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("PEM: {error}"))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::Path,
        time::{Duration, SystemTime},
    };

    use super::CertificateStore;
    use crate::runner::journal::tests::scratch;

    /// What made a renewal unreadable can be put right without changing its time or its size, as
    /// a `chmod` does, so nothing about the files says to look again.
    #[test]
    fn a_renewal_that_could_not_be_read_once_is_served_when_it_can() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runner");
        let read = |name: &str| fs::read(fixtures.join(name)).expect("fixture");
        let directory = scratch("certificates");
        let (certificate, key) = (directory.join("c.pem"), directory.join("k.pem"));
        fs::write(&certificate, read("server.pem")).expect("certificate");
        fs::write(&key, read("server-key.pem")).expect("key");
        let store = CertificateStore::load(certificate.clone(), key.clone()).expect("loaded");
        let first = store.current();
        assert!(!store.reload_if_changed().expect("unchanged"));

        let renewed = SystemTime::now() + Duration::from_secs(60);
        let put = |path: &Path, bytes: &[u8]| {
            fs::write(path, bytes).expect("written");
            let file = fs::File::options().write(true).open(path).expect("opened");
            file.set_modified(renewed).expect("dated");
        };
        let renewed_key = read("peer-key.pem");
        put(&certificate, &read("peer.pem"));
        put(&key, &vec![b'-'; renewed_key.len()]);
        for _ in 0..2 {
            assert!(store.reload_if_changed().is_err());
            assert_eq!(store.current().cert, first.cert);
        }

        put(&key, &renewed_key);
        assert!(store.reload_if_changed().expect("readable"));
        assert_ne!(store.current().cert, first.cert);
        assert!(!store.reload_if_changed().expect("in service"));
        fs::remove_dir_all(directory).expect("removed");
    }
}
