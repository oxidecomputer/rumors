pub use crate::tls as prev;

/**

We've now written enough of our node that we can fill in the entire rest of its
lifecycle, from start to shutdown.

*/

/// ## A node is a server *and* a client

/**

Having set up our mTLS-authenticated transport, we'll now add methods to `Node`
which *use* that transport to connect our local `Node` to remote ones over the
network.

The [`rumors`] protocol is fundamentally symmetrical and does not have a
built-in notion of "server" and "client". Each node will therefore act as both a
TCP/TLS server and client, both accepting connections from peers and connecting
out to peers. Once each connection is established, [`rumors`] doesn't care who
established it.

*/

/// ### Dialing other nodes

/**

To connect *once* to another node, we make a connection to the specified
address, or stop if cancelled by the [`CancellationToken`], then continuously
gossip over the connection until the connection closes or is otherwise stopped.

*/
use std::sync::Arc;

use anyhow::Result;
use http::uri::Authority;
use tokio::time::sleep;
use tracing::warn;

use crate::node::Node;
use crate::tls::Tls;

impl Node {
    async fn connect(&self, tls: &Tls, address: &Authority) -> Result<()> {
        let handshake = tls.connect(address);
        let Some(halves) = self.stop.run_until_cancelled(handshake).await else {
            return Ok(());
        };
        let (read, write) = halves?;
        self.gossip_over(read, write).await
    }
}

/**

But of course, connections can fail, and we'd like to retry if they do. So we
build in exponential backoff and a retry loop, with a minimum retry of half a
second and a maximum of 30 seconds.

We'll use this `dial` function in our application directly, since it will keep
trying to do gossip whenever the peer can be reached.

*/
use std::time::Duration;

const RETRY_MIN: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(30);

impl Node {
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

/**

Meanwhile, we split the server side of the `Node` into a function to accept a
single connection on an already-created [`TcpStream`], and one to serve many
connections.

The first is almost the same as `connect`, except it runs the accept-side of the
TLS handshake.

*/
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
}

/**

In the second, we take a [`TcpListener`] and repeatedly accept connections until
we receive a cancellation signal, spawning each into a new task which accepts
the TLS connection and continues gossip on it until cancelled.

*/

impl Node {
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

/**

With both server- and client-side in place, we can define the whole lifecycle of
a `Node`.

*/

/// ## Starting the node

/**

First, a node starts up by seeding its inner replica and spawning a task to
listen for incoming gossip connections. Then, for all the peers it already knows
about, it connects out to them and continuously gossips with each in a separate
task.

*/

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

/**

Our simple application does not support dynamic discovery of peers, but if we
were to augment our application messages to let peers declare themselves through
gossip, you could wire this in so that a node adds new connections dynamically
as it discovers peers. Here, we just set up all the connections at the start.

*/

/// ## Stopping the node

/**

At the end of a node's lifecycle, we will tell it to shut down, so it can
gracefully release its various resources.

*/

/// ### Preserving "identity space" during retirement

/**

The most important resource we need to manually attend to is the node's
*identity*. While our bookmark mechanism means that we can recover a node's
identity upon an ungraceful restart, we'd still prefer to *retire* the node when
it shuts down, so that if it never comes back into the gossip network, its
identity can be recycled by other nodes.

To do this, we iterate through each peer, attempting to retire into each in turn
until either we succeed or run out of peers. We don't have any retry logic here,
though in a more sophisticated application, you might imagine retrying multiple
times if you reach the end of the list unsuccessfully.

*/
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

/**

Fully shutting down a node, then, means triggering its
[`CancellationToken`](tokio_util::sync::CancellationToken) to wind down all its
various tasks, closing its [`TaskTracker`](tokio_util::task::TaskTracker) so we
can wait for those tasks to drain, waiting for them, and finally attempting to
retire this node's identity before we finish shutdown.

*/

impl Node {
    pub async fn shutdown(&self, tls: &Tls, peers: &[Authority]) {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        self.retire(tls, peers).await;
    }
}

pub use crate::api as next;
