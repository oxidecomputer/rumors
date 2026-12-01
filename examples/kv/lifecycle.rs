pub use crate::tls as prev;

/// ## A node is a server *and* a client

/// ### Dialing other nodes

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use http::uri::Authority;
use tokio::time::sleep;
use tracing::warn;

use crate::node::Node;
use crate::tls::Tls;

const RETRY_MIN: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(30);

impl Node {
    async fn connect(&self, tls: &Tls, address: &Authority) -> Result<()> {
        let handshake = tls.connect(address);
        let Some(halves) = self.stop.run_until_cancelled(handshake).await else {
            return Ok(());
        };
        let (read, write) = halves?;
        self.gossip_over(read, write).await
    }

    pub async fn dial(self: Arc<Self>, tls: Tls, address: Authority) {
        let mut retry = Duration::ZERO;
        while self.stop.run_until_cancelled(sleep(retry)).await.is_some() {
            retry = match self.connect(&tls, &address).await {
                Ok(()) => RETRY_MIN,
                Err(e) => {
                    warn!(%address, error = &*e, "connection to peer ended");
                    (retry * 2).clamp(RETRY_MIN, RETRY_MAX)
                }
            };
        }
    }
}

/// ### Serving incoming connections

use std::error::Error;
use std::net::SocketAddr;

use tokio::net::{TcpListener, TcpStream};

const ACCEPT_BACKOFF: Duration = Duration::from_millis(500);

impl Node {
    async fn accept(&self, tls: &Tls, tcp: TcpStream, address: SocketAddr) {
        let accepted = async {
            let handshake = tls.accept(tcp);
            let Some(halves) = self.stop.run_until_cancelled(handshake).await else {
                return Ok(());
            };
            let (read, write) = halves?;
            self.gossip_over(read, write).await
        };
        if let Err(e) = accepted.await {
            warn!(%address, error = &*e, "connection from peer ended");
        }
    }

    pub async fn serve(self: Arc<Self>, tls: Tls, listener: TcpListener) {
        while let Some(accepted) = self.stop.run_until_cancelled(listener.accept()).await {
            let (tcp, address) = match accepted {
                Ok(accepted) => accepted,
                Err(e) => {
                    warn!(error = &e as &dyn Error, "cannot accept connections");
                    self.stop.run_until_cancelled(sleep(ACCEPT_BACKOFF)).await;
                    continue;
                }
            };
            self.tasks.spawn({
                let node = self.clone();
                let tls = tls.clone();
                async move { node.accept(&tls, tcp, address).await }
            });
        }
    }
}

/// ## Starting the node
impl Node {
    pub async fn start(
        self: &Arc<Self>,
        tls: &Tls,
        listener: TcpListener,
        peers: &[Authority],
    ) -> Result<()> {
        self.seed().await?;
        self.tasks.spawn(self.clone().serve(tls.clone(), listener));
        for address in peers {
            self.tasks
                .spawn(self.clone().dial(tls.clone(), address.clone()));
        }
        Ok(())
    }
}

/// ## Stopping the node

/// ### Preserving "identity space" during retirement

use tokio::io::AsyncWriteExt;

impl Node {
    pub async fn retire(&self, tls: &Tls, peers: &[Authority]) {
        let replica = self.current.lock().await.send_replace(None);
        if let Some(replica) = replica {
            let mut peer = replica.peer;
            for address in peers {
                if let Ok((read, write)) = tls.connect(address).await {
                    use rumors::Retire::*;
                    peer = match peer.retire(read, write).await {
                        Retired { connection } => {
                            if let Ok((_, mut write)) = connection.into_halves() {
                                let _ = write.shutdown().await;
                            }
                            return;
                        }
                        Declined {
                            peer, mut write, ..
                        } => {
                            let _ = write.shutdown().await;
                            peer
                        }
                        Recovered { peer, .. } => peer,
                    };
                }
            }
        }
    }
}

/// ### It is now safe to turn off your computer

impl Node {
    pub async fn shutdown(&self, tls: &Tls, peers: &[Authority]) {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        self.retire(tls, peers).await;
    }
}

pub use crate::api as next;
