pub use crate::node as prev;

/**

Up until this point, thanks to [`rumors`]'s sans-IO design, we have built our
entire application without discussing anything about how our nodes will actually
talk to one another. Now, in the final stretch to a full running key-value
store, we need to get concrete about transport.

*/

/// ## Credentials for membership in the gossip network

/**

The adversary model for [`rumors`] assumes that the application ensures each
[`Peer`] is authenticated and authorized, and each authorized [`Peer`] is
granted full control to send or redact any message. In other words, [`rumors`]
is not Byzantine-fault-tolerant, and it's the application's responsibility to
connect peers over authenticated (and usually, encrypted) channels.

For our key-value store, we'll route gossip over TLS via TCP, with each side
authenticating the other, i.e. mutual-TLS (mTLS). For simplicity, we will create
a single self-signed certificate to be used by every peer in our application,
and configure that certificate as the single trust root. This means that
possession of that certificate and its corresponding private key acts as an
authorization token, permitting any such peer to join the gossip network. We'll
treat these two items collectively as a single unit:

*/
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

#[derive(Debug)]
pub struct Credentials {
    pub cert: CertificateDer<'static>,
    pub key: PrivateKeyDer<'static>,
}

/// ### Generating a self-signed certificate

/**

When generating our self-signed certificates, we need a `subject_alt_names` to
supply. It doesn't really matter what this is, but we choose
`kv.example.rumors.invalid`, making use of the [`.invalid`
TLD](https://en.wikipedia.org/wiki/.invalid), which is specified to never be
assigned in DNS.

*/
use anyhow::Result;
use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;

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

/// ### Storing credentials on disk

/**

With `Credentials` in hand, we can store them to disk in a single file, taking
advantage of the fact that the PEM format permits multiple concatenated items to
be present in a single file.

We're careful here to write our credentials to a tempfile, and then atomically
rename it into the correct filepath, ensuring that we never overwrite existing
credentials, and we never can observe a torn write.

*/
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::Context;
use pem::Pem;
use tempfile::NamedTempFile;
use tracing::info;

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

/// ### Loading credentials from disk

/**

Because PEM files can contain objects of differing types, and ours contains
exactly two of distinct types, reading back our credentials is as simple as
reading the pem file twice: once for a certificate, and the other for a private
key.

In general, we always want to create credentials if they don't exist, so this
function does so: if no such credentials exist, it generates them, persists
them, and then reads them.

*/
use rustls::pki_types::pem::PemObject;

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

/// ## Configuring mTLS using our credentials

/**

Having figured out persistence for our credentials, now we can step up a level
of abstraction and define a `Tls`, which bundles together a [`TlsAcceptor`] and
a [`TlsConnector`] from [`tokio_rustls`]. Given `Credentials`, we can build one
of these by configuring it for mandatory mTLS using the self-signed certificate
and its corresponding private key as the sole trust root and client identity
alike. This makes sure we will only talk to nodes who share our credentials.

*/
use std::sync::Arc;

use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, TlsConnector};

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

/// ## Connecting, and accepting connections

/**

Using a `Tls` thus created, we can connect to another host at a given `address`,
returning a split [`AsyncBufRead`] and [`AsyncWrite`], perfect for setting up
gossip.

*/
use std::time::Duration;

use http::uri::Authority;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncBufRead, AsyncWrite, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

/**

If the given address doesn't specify a port, we default to our arbitrary default
gossip port of 9000.

*/

pub const DEFAULT_GOSSIP_PORT: u16 = 9000;

/**

We also impose a deadline for the initial TLS handshake. We've already set up a
timeout for gossip within our [`Peer`](rumors::Peer), but this can't affect what
happens before a connection is established. This second timeout ensures that if
the peer stalls on the underlying TCP connection, we don't stall forever too.

*/

const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);

/**

And then we can put it together:

*/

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

/**

Some other things to notice about the above code:

- While we return an abstract `impl AsyncBufRead` and an `impl AsyncWrite`, the
  concrete types are fixed at this point: we are in actuality creating a
  [`TcpStream`], splitting it, and wrapping the read half in a `BufReader`.

- We make sure to [`set_nodelay`](TcpStream::set_nodelay) on the [`TcpStream`],
  which ensures that we don't get spurious latency from Nagle's algorithm.

Next up, we can also accept connections. Here, we expect to be *handed* a
[`TcpStream`] by a [`TcpListener`](tokio::net::TcpListener) that itself is
calling [`accept`](tokio::net::TcpListener::accept) in a loop. Our
responsibility here is merely to [`set_nodelay`](TcpStream::set_nodelay), handle
the TLS-layer accept, split the stream, and wrap the read-end in a
[`BufReader`]:

*/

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

/**

With all that put together, we can now test our authentication/authorization.

In the test below, we generate two sets of credentials and try connecting
between every pair of them, asserting that the connection is accepted only when
the two share credentials:

*/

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
