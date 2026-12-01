pub use crate::replica as prev;

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::replica::Replica;

#[derive(Debug)]
pub struct Node {
    replica: watch::Receiver<Option<Replica>>,
    pub current: tokio::sync::Mutex<watch::Sender<Option<Replica>>>,
    bookmarks_dir: PathBuf,
    pub stop: CancellationToken,
    pub tasks: TaskTracker,
}

impl Node {
    pub fn new(bookmarks_dir: impl Into<PathBuf>) -> Arc<Self> {
        let (current, replica) = watch::channel(None);
        Arc::new(Self {
            replica,
            current: tokio::sync::Mutex::new(current),
            bookmarks_dir: bookmarks_dir.into(),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        })
    }
}

use std::collections::BTreeMap;

use crate::table::{Key, Value};

/// ## Reading the inner replica

impl Node {
    pub fn get(&self, key: &Key) -> Option<Value> {
        self.replica.borrow().as_ref()?.get(key)
    }

    pub fn entries(&self) -> BTreeMap<Key, Value> {
        let replica = self.replica.borrow();
        replica.as_ref().map(Replica::entries).unwrap_or_default()
    }
}

use std::fs::{self, TryLockError};

use anyhow::Result;
use rumors::{FileBookmark, TokioBlocking};

/// ## A bookmark: recovering "identity space" after a restart

impl Node {
    pub async fn claim_bookmark(&self) -> Result<FileBookmark<TokioBlocking>> {
        fs::create_dir_all(&self.bookmarks_dir)?;
        let mut slot = 0;
        loop {
            let path = self.bookmarks_dir.join(format!("{slot}.bookmark"));
            match FileBookmark::new(path, TokioBlocking).await {
                Ok(bookmark) => return Ok(bookmark),
                Err(TryLockError::WouldBlock) => slot += 1,
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
}

use std::time::Duration;

use rumors::Peer;
use tokio::time::sleep;
use tracing::debug;

/// ## Creating a gossip network

const GOSSIP_TIMEOUT: Duration = Duration::from_secs(30);

impl Node {
    pub async fn seed(&self) -> Result<()> {
        let current = self.current.lock().await;
        if current.borrow().is_some() {
            return Ok(());
        }

        let stop = self.stop.child_token();
        let until = stop.clone();
        let peer = Peer::builder()
            .gossip_timeout(|| sleep(GOSSIP_TIMEOUT))
            .gossip_until(move || until.clone().cancelled_owned())
            .bookmark(self.claim_bookmark().await?)
            .seed()
            .await
            .map_err(|unbookmarked| unbookmarked.error)?;

        debug!(network = %peer.network(), "seeded network");
        let replica = Replica::new(peer, stop);
        current.send_replace(Some(replica.clone()));
        self.tasks.spawn(replica.keep_updated());

        Ok(())
    }
}

use anyhow::bail;
use rumors::Join;
use tokio::io::{AsyncBufRead, AsyncWrite};

/// ## Joining a gossip network
impl Node {
    pub async fn join(
        &self,
        read: impl AsyncBufRead + Unpin + Send,
        write: impl AsyncWrite + Unpin + Send,
    ) -> Result<Replica> {
        let current = self.current.lock().await;
        let existing = current.borrow().clone();
        if let Some(replica) = existing {
            return Ok(replica);
        }

        let stop = self.stop.child_token();
        let until = stop.clone();
        match Peer::builder()
            .gossip_timeout(|| sleep(GOSSIP_TIMEOUT))
            .gossip_until(move || until.clone().cancelled_owned())
            .bookmark(self.claim_bookmark().await?)
            .join(read, write)
            .await
        {
            Join::Connected { peer, connection } => {
                debug!(network = %peer.network(), "joined network");
                let replica = Replica::new(peer, stop);
                current.send_replace(Some(replica.clone()));
                self.tasks.spawn(replica.clone().keep_updated());
                connection.into_halves()?;
                Ok(replica)
            }
            Join::BookmarkFailed { error, .. } => Err(error.into()),
            Join::Unbookmarked { unbookmarked, .. } => Err(unbookmarked.error.into()),
            Join::Bounced { .. } => bail!("both ends were waiting to join a network"),
            Join::Failed { error, .. } => Err(error.into()),
        }
    }
}

/// ## Submitting updates
impl Node {
    pub async fn wait_for_replica(&self) -> Option<Replica> {
        let mut replica = self.replica.clone();
        replica.wait_for(Option::is_some).await.ok()?.clone()
    }
}

use anyhow::Context;
use tokio::time::timeout;

use crate::table::Update;

const REJOIN_WAIT: Duration = Duration::from_secs(5);

impl Node {
    pub async fn update(&self, updates: &[Update]) -> Result<()> {
        if timeout(REJOIN_WAIT, self.wait_for_replica()).await.is_err() {
            self.seed().await?;
        }

        let current = self.current.lock().await;
        let replica = current.borrow().clone();
        replica
            .context("not replicating any network right now")?
            .update(updates)
            .await?;

        Ok(())
    }
}

#[cfg(test)]
mod update_tests {
    use anyhow::Result;

    use crate::node::Node;
    use crate::table::{Key, Update, Value};

    #[tokio::test]
    async fn a_node_reads_its_own_writes() -> Result<()> {
        let bookmarks = tempfile::tempdir()?;
        let node = Node::new(bookmarks.path());
        node.seed().await?;

        let key: Key = "greeting".try_into()?;
        let value: Value = "hello".try_into()?;

        node.update(&[Update::insert(key.clone(), value.clone())])
            .await?;

        assert_eq!(node.get(&key), Some(value));

        Ok(())
    }
}

use std::io;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

use rumors::error::DataLoss;
use rumors::{Network, Participant};

/// ## Gossiping with other nodes

/// ### Gossip, built to converge on one "winning" network
impl Node {
    pub async fn gossip_over(
        &self,
        mut read: impl AsyncBufRead + Unpin + Send,
        mut write: impl AsyncWrite + Unpin + Send,
    ) -> Result<()> {
        async fn remote_spoke(read: &mut (impl AsyncBufRead + Unpin)) -> io::Result<bool> {
            Ok(!read.fill_buf().await?.is_empty())
        }

        let replica = tokio::select! {
            Some(replica) = self.wait_for_replica() => Some(replica),
            spoke = remote_spoke(&mut read) => match spoke? {
                true => Some(self.join(&mut read, &mut write).await?),
                false => None,
            },
            () = self.stop.cancelled() => None,
        };

        if let Some(replica) = replica
            && let Err(error) = replica.peer.gossip(&mut read, &mut write).await
        {
            match error.yielding_peer(DataLoss::Forbid) {
                Some(Participant::Remote) => { /* remote yields to local */ }
                Some(Participant::Local) => self.discard_if_empty(replica.peer.network()).await,
                None => return Err(error.into()),
            }
        }

        timeout(GOSSIP_TIMEOUT, write.shutdown()).await??;
        Ok(())
    }

    async fn discard_if_empty(&self, network: Network) {
        let current = self.current.lock().await;
        let replica = current.borrow().clone();
        if let Some(replica) = replica
            && replica.peer.network() == network
            && replica.peer.snapshot().latest().is_empty()
        {
            current.send_replace(None);
            replica.stop.cancel();
        }
    }
}

#[cfg(test)]
mod gossip_over_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::Result;
    use tokio::time::sleep;

    use crate::node::Node;
    use crate::table::{Key, Update};

    #[tokio::test]
    async fn peers_agree_even_after_writing_at_once() -> Result<()> {
        use tokio::io::BufReader;

        fn connect_continuously(a: &Arc<Node>, b: &Arc<Node>) {
            let (a_end, b_end) = tokio::io::duplex(64 * 1024);
            for (node, end) in [(a.clone(), a_end), (b.clone(), b_end)] {
                let (read, write) = tokio::io::split(end);
                tokio::spawn(async move { node.gossip_over(BufReader::new(read), write).await });
            }
        }

        let bookmarks = tempfile::tempdir()?;
        let alice = Node::new(bookmarks.path());
        let bob = Node::new(bookmarks.path());

        alice.seed().await?;
        connect_continuously(&alice, &bob);
        bob.wait_for_replica().await;

        let key: Key = "greeting".try_into()?;
        let alice_hi = [Update::insert(key.clone(), "hi".try_into()?)];
        let bob_hey = [Update::insert(key.clone(), "hey".try_into()?)];
        tokio::try_join!(alice.update(&alice_hi), bob.update(&bob_hey))?;

        while alice.get(&key) != bob.get(&key) {
            sleep(Duration::from_millis(10)).await;
        }

        Ok(())
    }
}

pub use crate::tls as next;
