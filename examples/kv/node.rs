pub use crate::replica as prev;

/**

Having defined the `Replica` linking our application state to the [`Peer`] which
will gossip with others, we've now described the *local* side of our
application. In order to actually talk to other networked instances of the
key-value store, we'll layer another abstraction: a `Node`.

*/
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::replica::Replica;

#[derive(Debug)]
pub struct Node {
    pub current: tokio::sync::Mutex<watch::Sender<Option<Replica>>>,
    replica: watch::Receiver<Option<Replica>>,
    bookmarks_dir: PathBuf,
    pub stop: CancellationToken,
    pub tasks: TaskTracker,
}

/**

A `Node` wraps a `Replica`, using a [`tokio::sync::Mutex`] so that we can *swap
out* the underlying `Replica` for a new one (we'll show why we need this
shortly!), as well as holding a [`TaskTracker`] for tracking all spawned gossip
tasks, a [`CancellationToken`] to forward graceful shutdown signals, and a
[`PathBuf`] which tells us where our *bookmark(s)* are stored on disk.

*/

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

/// ## A bookmark: recovering "identity space" after a restart

/**

Okay, let's finally get into it: what's all this about "bookmarks" that we've
been foreshadowing?

In [`rumors`], every [`Peer`] receives a unique identity when it joins the
gossip network. Internally, this is a [`Party`](rumors::before::Party) from the
[`before`](rumors::before) crate, which [`rumors`] uses for its causal
[`Version`]s. These identities are *not* like UUIDs -- that is, they are *not*
unchanging probabilistically unique global identifiers. Rather, they are
*dynamic*: when a node joins the gossip network, the extant node through which
it joins *forks* its identity and hands back a share to the newcomer. When a
node wants to leave the gossip network, it can also *retire* its identity by
sending it to another participant, which can *join* it into its own identity.
This design means that the number of bytes required to represent such an
identifier grows roughly with the logarithm of the number of live participants
in the gossip network, shrinking as participants gracefully retire. As a
consequence, causal [`Version`]s can be very small; more importantly, they
*stay* small even if many participants come and go, so long as the number of
concurrent live participants is reasonable.

But what if a participant fails to leave the gossip network gracefully? If a
node crashes, it won't have the opportunity to retire its identifier into
another peer, which prevents that identity from being recycled by another future
peer. As far as anyone else in the gossip network knows, a crashed node looks
identical to one which is merely temporarily inaccessible, so it is not ever
safe to recycle that identifier, since doing so would result in two distinct
participants with duplicate identifiers. This leads to a quandary: if it is
possible for nodes to ungracefully crash, then each time this happens, the
expected representational size of future [`Version`]s used by all [`Peer`]s will
inflate permanently.

The [`Bookmark`](rumors::Bookmark) mechanism of [`rumors`] patches this problem
by *persisting* the identifier of a [`Peer`] so that if that [`Peer`] ever comes
back online after a crash, it can resume its old identity. Doing this means that
the size of [`Version`]s once more scales with the total number of live peers in
the gossip network. Repeated ungraceful restarts no longer represent a slow
space leak if you use a [`Bookmark`](rumors::Bookmark) for nodes to track their
own identities.

In our application, we'll use the default [`FileBookmark`] provided by
[`rumors`] to store bookmark information on the filesystem. Because (for demo
purposes) we want to permit multiple nodes to run on the same computer, we
create a "bookmarks directory" and try creating or opening bookmark files in the
order `0.bookmark`, `1.bookmark`, `2.bookmark`, ... and so on until we find the
first "slot" that is not currently locked by another process:

*/
use std::fs::{self, TryLockError};

use anyhow::Result;
use rumors::{FileBookmark, TokioBlocking};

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

/**

Doing this means that no matter how many KV-store nodes you run on one computer,
each will get a separate persistent identity. It's not guaranteed to be the
*same* identity on each restart, but this is irrelevant -- the only necessity is
that all active identities are unique.

*/

/// ## Joining a gossip network

/**

To join a gossip network, we need to first configure the [`Peer`]. While
[`Peer`] has the convenience method [`join`](Peer::join) to join a network with
the default configuration, our application (as many) is going to want some
tweaks. In particular:

1. We'd like to set a maximum timeout for all gossip sessions, so that if a peer
   stalls indefinitely, we drop the connection and return an error.

2. We'd like to cleanly stop running gossip connections when our
   [`CancellationToken`] tells us that we should be gracefully shutting down.
   This means finishing any individual round of gossip which is in progress, and
   then stopping before any future rounds.

3. We'd like to attach a bookmark to each [`Peer`] we build, so that its
   identity is persisted.

To do this consistently, we'll write a little helper method to create a
[`PeerBuilder`] already configured with our parameters:

*/
use std::time::Duration;

const GOSSIP_TIMEOUT: Duration = Duration::from_secs(30);

use rumors::{Peer, PeerBuilder};
use tokio::time::sleep;
use tracing::debug;

impl Node {
    pub async fn peer_builder(&self) -> Result<PeerBuilder<Update, FileBookmark<TokioBlocking>>> {
        let stop = self.stop.child_token();
        let until = stop.clone();
        Ok(Peer::builder()
            .gossip_timeout(|| sleep(GOSSIP_TIMEOUT))
            .gossip_until(move || until.clone().cancelled_owned())
            .bookmark(self.claim_bookmark().await?))
    }
}

/**

Then we can use that pre-configured builder to join a remote gossip connection!

Notice that [`rumors`], being sans-IO, only requires for gossip that we provide
an [`AsyncBufRead`] and an [`AsyncWrite`]. At this level of abstraction in our
application, we'll continue to be non-specific; we're still not hardcoding our
particular choice of transport.

Before we try to join, notice that we check to see whether we've already
instantiated a `Replica` in our state; if so, we bail out and return it.
Otherwise, we join the remote peer (creating a local [`Peer`] for ourselves),
wrap it in our application's `Replica`, and set that as our current replica.
Finally, we spawn a new task to consistently keep that replica updated.

*/
use anyhow::bail;
use rumors::Join;
use tokio::io::{AsyncBufRead, AsyncWrite};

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

        match self.peer_builder().await?.join(read, write).await {
            Join::Connected { peer, connection } => {
                debug!(network = %peer.network(), "joined network");
                let replica = Replica::new(peer, self.stop.child_token());
                current.send_replace(Some(replica.clone()));
                self.tasks.spawn(replica.clone().keep_updated());
                connection.into_halves()?;
                Ok(replica)
            }
            Join::Bounced { .. } => bail!("both ends were waiting to join a network"),
            Join::BookmarkFailed { unbookmarked, .. } => Err(unbookmarked.error.into()),
            Join::Unbookmarked { unbookmarked, .. } => Err(unbookmarked.error.into()),
            Join::Failed { error, .. } => Err(error.into()),
        }
    }
}

/**

That's the happy path, at least, when [`join`](PeerBuilder::join) yields
[`Join::Connected`]. There are four other errors which can occur when attempting
to join a network, and we handle each above slightly differently (though
ultimately all are propagated upwards):

1. If both sides of the connection were trying to join the gossip network for
   the first time, then neither has an identity that it could fork off to hand
   to the other. We report this error.

2. If we can't read or decode the stored bookmark (e.g. due to a filesystem
   error), [`Join::BookmarkFailed`] hands us back the builder without its
   bookmark, in an [`UnbookmarkedBuilder`](rumors::UnbookmarkedBuilder), along
   with the connection (on which nothing has been sent). In some applications,
   you might
   [`retry_bookmark`](rumors::UnbookmarkedBuilder::retry_bookmark) with
   repaired or different storage, or
   [`continue_unbookmarked`](rumors::UnbookmarkedBuilder::continue_unbookmarked)
   and join without one. Here, we just propagate the error.

3. If we initially manage to instantiate the bookmark, but then it subsequently
   fails while being used, [`Join::Unbookmarked`] hands us back an error
   containing an unbookmarked (but usable) [`Peer`]. In some applications, you
   might choose to retry or continue in this degraded state; here, we just
   propagate the error.

4. Any other error, we propagate as well.

*/

/// ## Creating a gossip network

/**

So we can join a gossip network... but if everyone could only join a gossip
network but nobody could create one, there would be no way to get started!

To create a new gossip network, [`rumors`] provides a different terminal method
on [`PeerBuilder`]: [`seed`](PeerBuilder::seed). This says, "I am the
distinguished first peer of this network, and I will require others to join me."

Later, as we flesh out the full lifecycle of a node, we will use our own
`Node::join` and `Node::seed` methods to bootstrap a gossip network.

*/

impl Node {
    pub async fn seed(&self) -> Result<()> {
        let current = self.current.lock().await;
        if current.borrow().is_some() {
            return Ok(());
        }

        let peer = self
            .peer_builder()
            .await?
            .seed()
            .await
            .map_err(|unbookmarked| unbookmarked.error)?;

        debug!(network = %peer.network(), "seeded network");
        let replica = Replica::new(peer, self.stop.child_token());
        current.send_replace(Some(replica.clone()));
        self.tasks.spawn(replica.keep_updated());

        Ok(())
    }
}

/// ## Submitting updates

/**

Just like in `Replica`, we'd like to be able to send `Update`s of our own, in
addition to keeping up with `Update`s we learn from peers on the network.

A wrinkle: our `Node` has an optional `Replica`, which can be swapped out for a
new one if we join a different gossip network. We'll need this functionality so
that a new gossip network can be bootstrapped from thin air, with no
distinguished peer (we'll see how shortly!), but for the time being, it means we
need to handle this extra state. We'll define a helper method that waits until
the inner replica exists, then immediately returns it:

*/

impl Node {
    pub async fn wait_for_replica(&self) -> Option<Replica> {
        let mut replica = self.replica.clone();
        replica.wait_for(Option::is_some).await.ok()?.clone()
    }
}

/**

Then, we can use this to define the `update` function for `Node`s:

1. Wait for there to be a replica to apply updates to (maximum 5 seconds), or if
   we haven't joined another peer by then, seed a new replica.

2. Then, send the updates to whichever replica became available.

Waiting for a replica to become available (for a bounded time) is a good
strategy here, because [`rumors`] does not allow independently seeded [`Peer`]s
to gossip with one another. All peers in a gossip network must have descended
from some sequence of [`join`](Peer::join)s from one [`seed`](Peer::seed). This
is required to ensure that peers share causality with one another. However, this
means that if we were to send updates into our own replica before joining any
peers, we'd be unable to merge with any peers who also did the same. This
5-second grace period strikes a balance between availability and partition
tolerance.

*/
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

/// ## Reading the inner replica

/**

Then of course, we can forward read-only accessors through the inner replica.
Quite humdrum, but it gets us to an important milestone...

*/
use std::collections::BTreeMap;

use crate::table::{Key, Value};

impl Node {
    pub fn get(&self, key: &Key) -> Option<Value> {
        self.replica.borrow().as_ref()?.get(key)
    }

    pub fn entries(&self) -> BTreeMap<Key, Value> {
        let replica = self.replica.borrow();
        replica.as_ref().map(Replica::entries).unwrap_or_default()
    }
}

/**

... **our first test!**

Now, we've finally built out enough functionality that we can run our node and
read its contents. And look: we can!

*/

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

/// ## Gossiping with other nodes

/**

That's all well and good, but what about getting two nodes to gossip? We're so
close -- let's do it!

*/

/// ### Gossip, built to converge on one "winning" network

/**

It's here that we need some mildly tricky logic to accomplish leaderless
bootstrapping for the gossip network. In a setting where there is no
distinguished "first peer" to seed the gossip network, we'd still like every
peer to converge on the same gossip network, so they can all gossip! But how?

Here's our strategy: *every* node at first declares itself to be the seed, and
attempts to gossip with every other node it knows about. At first, every other
node will say "sorry, you're not part of my gossip network" and reject the
connection. But if we have an transitive, anti-symmetric rule for determining
who "wins" in such a conflict, each node can decide whether to "lose" by
discarding its own replica and attempting to join the *peer's* gossip network,
or to "win" by expecting the peer to join *its own* gossip network.

To make this easier, [`rumors`] bakes in two different such heuristics: one
which forbids the possibility of discarding a replica that already contains
messages, meaning that if both sides have messages, neither wins or loses, and
one which permits such potential data loss, meaning that no matter what, one
side always wins and the other loses. The latter heuristic biases towards the
side with more messages, so as to minimize data loss. In our case, we trade the
possibility of a partition for the guarantee that we'll never discard data. In
other cases, you might make the other trade, depending on your application's
needs.

Let's take a look at how this works, walking through it step by step below:

*/
use std::io;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

use rumors::error::DataLoss;
use rumors::{Network, Participant};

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
                None => return Err(error.into()),
                Some(Participant::Remote) => { /* remote yields to local */ }
                Some(Participant::Local) => self.discard_if_empty(replica.peer.network()).await,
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

/**

First, we define a helper function `remote_spoke` which peeks the read-end of
the connection to the peer and resolves when there are bytes available, or when
the connection is closed. We then use this to select on several possibilities:

1. If the replica was already available, or becomes available because another
   task joined a different peer, then we immediately yield that replica.

2. If the remote side began to gossip with us, then we join its gossip network
   and return the resultant replica.

3. If we receive a stop signal for graceful shutdown, we don't return a replica,
   we just stop.

Then, provided we were able to obtain a replica by one of the above means, we
start continuously gossiping over the connection. Note that [`Peer::gossip`]
doesn't merely run a single round of gossip over the connection; it continues to
propagate changes to the [`Peer`] until it is stopped. So when it's done, we
just need to check whether it returned an error, handle that error, and then
shut down the connection.

Most errors returned by gossip are irrelevant for our decentralized consensus
procedure for converging on a single gossip network. The errors that matter are
[`rumors::error::NetworkMismatch`]. When that's our error,
[`yielding_peer`](rumors::Error::yielding_peer) will tell us (given a
[`DataLoss`] policy) which peer should "yield" to the other, i.e. discard its
own replica and join the peer's network.

We only do this if our replica is empty, ensuring that we won't lose data, but
meaning that it's possible for two partitions of our key-value store to come up
separately and be unable to speak with one another. For this application, that's
acceptable, even preferable.

With gossip now fully defined, we can write a test that it works as intended:

*/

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

/**

And it does!

*/
pub use crate::tls as next;
