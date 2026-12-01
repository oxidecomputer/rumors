pub use crate::table as prev;

/// ## A replica is a table, plus a way to send updates

/**

Now that we've built the model of our application's state, it's time to define
what it means for us to drive that model dynamically, keeping it up to date with
incoming updates from peers, and adding our own locally submitted updates into
the mix.

To do this, we'll need to pull in some more things from [`rumors`], as well as a
couple of synchronization primitives from [`tokio`]. We'll discuss these more in
detail later, but let's briefly introduce them now:

*/
use rumors::Peer;
/**

A [`Peer`] is the central type of [`rumors`]. Once instantiated, it can be
cloned any number of times and used concurrently from different tasks. It
affords us the ability to [`send`](Peer::send) and [`redact`](Peer::redact)
messages, and listen to streams of incoming messages (with our own mixed in),
alongside a whole host of other abilities.

[`Peer`]s are parameterized by our *application message type* (in this case,
`Update`), as well as, optionally, the type of *bookmark* we are using. We'll
discuss bookmarks later on; for now, suffice to say a bookmark is a minimal
persistence mechanism which stores the unique identity of the peer.

*/
use rumors::{FileBookmark, TokioBlocking};
/**

Because we're using [`tokio`] in this application, we'll use a `Peer<Update,
FileBookmark<TokioBlocking>>`. We'll also make use of a couple other [`tokio`]
niceties: [`watch`](tokio::sync::watch) channels and
[`CancellationToken`](tokio_util::sync::CancellationToken)s. Respectively, these
will allow us to subscribe to updates to our own application state, and
implement graceful shutdown.

*/
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::table::{Table, Update};

/**

A `Replica`, then, is our next layer of abstraction, wrapping a `Table` in a
[`watch::Sender`](tokio::sync::watch::Sender), and pairing it with an
already-established [`Peer`] we'll use for gossip, as well as a
[`CancellationToken`] we'll use to wait for shutdown.

It's worth noting that, because [`rumors`] is a sans-IO library, nothing here is
specific to a particular transport yet. In fact, we can build the majority of
our application before we get to the point of specifying *how* our nodes will
actually talk to one another!

*/

#[derive(Debug, Clone)]
pub struct Replica {
    table: watch::Sender<Table>,
    pub peer: Peer<Update, FileBookmark<TokioBlocking>>,
    pub stop: CancellationToken,
}

impl Replica {
    pub fn new(peer: Peer<Update, FileBookmark<TokioBlocking>>, stop: CancellationToken) -> Self {
        Self {
            table: watch::Sender::new(Table::default()),
            peer,
            stop,
        }
    }
}

/// ## Synchronizing application state with application messages

/**

A `Replica` is a pair of a [`Peer`] and a `Table`, conceptually. In order for it
to be useful, we need a way to continuously apply incoming updates from the
[`Peer`] to the `Table`, and for us to apply updates locally to the `Table` and
have them be broadcast as updates to other peers.

To accomplish this, we will split this functionality in two:

1. We will subscribe to all messages received by the [`Peer`] and reflect them
   in the `Table`;

2. We will apply updates locally *not* by directly manipulating the `Table`,
   *but instead* by submitting them into the [`Peer`], so that they are
   processed just as any other updates would be, by (1).

By doing things this way, there is exactly one place where *all* updates are
applied to the application state. We don't have to care whether the updates are
locally injected or remotely received via gossip with other peers. This
separation of concerns also ensures that each update is processed once.

*/

/// ### Keeping up to date with every update

/**

With a `Replica` in hand, the first task is to ensure that we promptly apply any
updates we receive to our underlying application state.

We'll do this by subscribing to a stream of
[`causal_messages`](Peer::causal_messages) from our [`Peer`], and then iterating
over that stream until either it is exhausted, or we receive a stop-signal from
the application via our [`CancellationToken`].

The stream of messages we get pairs each `Update` with its causal version, and
guarantees that those [`Version`]s are in causal order (that is to say,
non-decreasing). In the case of concurrent messages, nodes might see different
orders, but if messages have an observed ordering, every node will process them
in the same order.

For each versioned `Update` message, we delegate to `Table::update` to apply it
to our application state. Importantly, we set this method up to return an
optional [`Version`] if the update overwrote or removed a key-value mapping
which had previously been added. This allows us to then call [`Peer::redact`] to
erase the corresponding superseded `Update` message which created the evicted
mapping, meaning we don't need to spend memory or bandwidth on it in the future
-- and neither will any of our peers.

*/
use futures::StreamExt;

impl Replica {
    pub async fn keep_updated(self) {
        let mut updates = self.peer.causal_messages();
        while let Some(Some((version, update))) =
            self.stop.run_until_cancelled(updates.next()).await
        {
            self.table.send_modify(|table| {
                if let Some(obsolete) = table.update(version, &update) {
                    self.peer.redact(&obsolete);
                }
            });
        }
    }
}

/// ### Sending local updates

/**

If every peer can subscribe to updates, but none can send them, nothing
interesting happens! So let's fix that.

When we send a batch of `&[Update]` into a `Replica`, we want a few things to be
true:

1. The batch of updates is applied atomically, so that no peer (including
   our own) can observe only some of them.

2. We don't return success until we've observed that the updates have been
   applied to our application state, so that a client of our key-value store
   will always read its own writes.

We accomplish (1) by using [`Peer::send_all`], which submits an atomic batch of
messages to a [`Peer`], returning the `sent` [`Version`] assigned to the last
message in the batch. With this `sent` version in hand, we can
[`wait_for`](tokio::sync::watch::Receiver::wait_for) `sent <= table.applied`,
which will only become true once `keep_updated` iterates over the batch of
updates and applies them all to the application state. We wait for this to
become true while also awaiting the `stop` [`CancellationToken`] so that we'll
stop if the application is trying to shut down.

*/
use rumors::error::EncodeError;

impl Replica {
    pub async fn update(&self, updates: &[Update]) -> Result<(), EncodeError> {
        if let Some(sent) = self.peer.send_all(updates.iter().cloned())? {
            let mut table = self.table.subscribe();
            let applied = table.wait_for(|table| sent <= table.applied);
            self.stop.run_until_cancelled(applied).await;
        }
        Ok(())
    }
}

/**

You might notice that `update` can return [`EncodeError`], because
[`Peer::send_all`] can do so. This error happens only when a message we are
trying to send cannot be serialized. Our `Update` type will never fail to
serialize, so this error will never happen in practice.

*/

/// ### Reading the current state

/**

The following code we'll write will deal in terms of `Replica`, which means
we'll want to be able to query the contents of the underlying `Table`. Let's set
that up:

*/
use std::collections::BTreeMap;

use crate::table::{Key, Value};

impl Replica {
    pub fn get(&self, key: &Key) -> Option<Value> {
        self.table.borrow().get(key).cloned()
    }

    pub fn entries(&self) -> BTreeMap<Key, Value> {
        self.table
            .borrow()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
}

pub use crate::node as next;
