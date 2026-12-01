pub use crate::node as prev;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// ## Credentials for membership in the gossip network

#[derive(Debug)]
pub struct Credentials {
    pub cert: CertificateDer<'static>,
    pub key: PrivateKeyDer<'static>,
}

use anyhow::Result;
use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;

/// ### Generating a self-signed certificate

const NETWORK_NAME: &str = "kv.example.rumors.invalid";

impl Credentials {
    pub fn generate() -> Result<Self> {
        let mut params = CertificateParams::new([NETWORK_NAME.to_owned()])?;
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];

        let key = KeyPair::generate()?;
        let cert = params.self_signed(&key)?;

        Ok(Self {
            cert: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        })
    }
}

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::Context;
use pem::Pem;
use tempfile::NamedTempFile;
use tracing::info;

/// ### Storing credentials on disk

const CREDENTIALS_FILE: &str = "credentials.pem";

impl Credentials {
    pub fn store(&self, dir: &Path) -> Result<()> {
        let pem = pem::encode_many(&[
            Pem::new("CERTIFICATE", self.cert.to_vec()),
            Pem::new("PRIVATE KEY", self.key.secret_der()),
        ]);

        fs::create_dir_all(dir)?;
        let mut file = NamedTempFile::new_in(dir)?;
        file.write_all(pem.as_bytes())?;

        let path = dir.join(CREDENTIALS_FILE);
        match file.persist_noclobber(&path) {
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {}
            Ok(_) => info!(path = %path.display(), "created"),
            Err(error) => {
                return Err(error.error).with_context(|| format!("creating {}", path.display()));
            }
        }
        Ok(())
    }
}

use rustls::pki_types::pem::PemObject;

/// ### Loading credentials from disk

impl Credentials {
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        fn read_pem<T: PemObject>(path: &Path) -> Result<T> {
            T::from_pem_file(path).with_context(|| format!("reading {}", path.display()))
        }

        let path = dir.join(CREDENTIALS_FILE);
        if !path.exists() {
            Self::generate()?.store(dir)?;
        }

        Ok(Self {
            cert: read_pem(&path)?,
            key: read_pem(&path)?,
        })
    }
}

use std::sync::Arc;

use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// ## Configuring mTLS using our credentials

#[derive(Clone)]
#[allow(missing_debug_implementations)]
pub struct Tls {
    connector: TlsConnector,
    acceptor: TlsAcceptor,
}

impl Tls {
    pub fn new(credentials: Credentials) -> Result<Self> {
        let Credentials { cert, key } = credentials;

        let mut roots = RootCertStore::empty();
        roots.add(cert.clone())?;
        let roots = Arc::new(roots);

        let client = ClientConfig::builder()
            .with_root_certificates(roots.clone())
            .with_client_auth_cert(vec![cert.clone()], key.clone_key())?;

        let verifier = WebPkiClientVerifier::builder(roots).build()?;
        let server = ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert], key)?;

        Ok(Self {
            connector: Arc::new(client).into(),
            acceptor: Arc::new(server).into(),
        })
    }
}

use std::time::Duration;

use http::uri::Authority;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncBufRead, AsyncWrite, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// ## Connecting, and accepting connections

pub const DEFAULT_GOSSIP_PORT: u16 = 9000;

const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);

impl Tls {
    pub async fn connect(
        &self,
        address: &Authority,
    ) -> Result<(
        impl AsyncBufRead + Unpin + Send,
        impl AsyncWrite + Unpin + Send,
    )> {
        let host = address.host().trim_start_matches('[').trim_end_matches(']');
        let port = address.port_u16().unwrap_or(DEFAULT_GOSSIP_PORT);
        let name = ServerName::try_from(NETWORK_NAME)?;
        let handshake = async {
            let tcp = TcpStream::connect((host, port)).await?;
            tcp.set_nodelay(true)?;
            self.connector.connect(name, tcp).await
        };
        let (read, write) = tokio::io::split(timeout(HANDSHAKE_DEADLINE, handshake).await??);
        Ok((BufReader::new(read), write))
    }
}

impl Tls {
    pub async fn accept(
        &self,
        tcp: TcpStream,
    ) -> Result<(
        impl AsyncBufRead + Unpin + Send,
        impl AsyncWrite + Unpin + Send,
    )> {
        tcp.set_nodelay(true)?;
        let handshake = self.acceptor.accept(tcp);
        let (read, write) = tokio::io::split(timeout(HANDSHAKE_DEADLINE, handshake).await??);
        Ok((BufReader::new(read), write))
    }
}

#[cfg(test)]
mod accept_tests {
    use anyhow::Result;

    use crate::tls::{Credentials, Tls};

    #[tokio::test]
    async fn only_peers_holding_the_same_credentials_can_connect() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.to_string().parse()?;

        let can_connect = async |client: &Tls, server: &Tls| {
            let connect = client.connect(&address);
            let accept = async { server.accept(listener.accept().await?.0).await };
            let (connected, accepted) = tokio::join!(connect, accept);
            connected.is_ok() && accepted.is_ok()
        };

        let peers = [
            Tls::new(Credentials::generate()?)?,
            Tls::new(Credentials::generate()?)?,
        ];

        for (n, p) in peers.iter().enumerate() {
            for (m, q) in peers.iter().enumerate() {
                assert_eq!(n == m, can_connect(p, q).await);
            }
        }

        Ok(())
    }
}

pub use crate::lifecycle as next;
