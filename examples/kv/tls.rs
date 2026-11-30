use std::sync::Arc;

use anyhow::Result;
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::credentials::Credentials;

#[derive(Clone)]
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

use crate::credentials::NETWORK_NAME;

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

    use crate::credentials::Credentials;
    use crate::tls::Tls;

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
