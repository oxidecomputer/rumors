pub use crate::setup as prev;

/// ## Keys and their values

/**

Before using [`rumors`] at all, we'll build out a model of the core types in our
domain. Since we're building a key-value store, we need a way to represent keys,
values, and updates which change the assigned value of a key (including deleting
keys).

In this application, we'll say that keys and values alike are non-empty UTF-8
strings, using the [`nutype`](https://docs.rs/nutype/latest/nutype/) proc-macro
to concisely declare this invariant and derive all the trait implementations
we'll need for our types.

*/
use nutype::nutype;

#[rustfmt::skip]
#[nutype(
    validate(not_empty),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, TryFrom, Into, Serialize, Deserialize)
)]
pub struct Key(String);

/**

In particular, note that our `Key` type is ordered (we'll use this to store it
in a [`BTreeMap`](std::collections::BTreeMap)) but our `Value` type is not (we
only need to compare it for equality).

*/

#[rustfmt::skip]
#[nutype(
    validate(not_empty),
    derive(Debug, Clone, PartialEq, Eq, TryFrom, Into, Serialize, Deserialize)
)]
pub struct Value(String);

/**

Given our newtypes for keys and values, we can define a type for *updates* to
our key-value mapping. An update describes a key mapped to an optional value,
where `None` is interpreted to mean "delete this key".

*/

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Update {
    pub key: Key,
    pub value: Option<Value>,
}

/**

For convenience, we'll define constructor methods for these two kinds of
`Update`, so we can say, e.g. `Update::insert(key, value)` instead of `Update {
key, value: Some(value) }`.

*/

impl Update {
    pub fn insert(key: Key, value: Value) -> Self {
        let value = Some(value);
        Self { key, value }
    }

    pub fn remove(key: Key) -> Self {
        Self { key, value: None }
    }
}

/**

These `Update` messages will be our *application message type*: these are what
we'll gossip between peers.

*/

/// ## A table is a map from keys to values

/**

Given types for keys, values, and updates, we can begin assembling the semantics
of our whole key-value store. To do this, we'll first need to introduce our
first type from [`rumors`]: [`Version`](rumors::Version).

*/
use rumors::Version;
/**

In [`rumors`], a [`Version`] provides a unique point-in-time to every message.
It's guaranteed that no two messages in the same gossip network will ever share
the same [`Version`], so the [`Version`] alone serves to specify a message.
Unlike sequence numbers or Lamport clocks, [`rumors::Version`]s are *not*
totally ordered: messages sent concurrently will acquire incomparable
[`Version`]s, i.e. for two versions `v` and `w`, `!(v <= w) && !(w <= v)`. This
allows us to distinguish concurrent updates from causally ordered ones in our
application logic.

Taking this into account, we can build a type for our application state.
Naively, you might think that this would be something like the following. We'll
use a [`BTreeMap`](std::collections::BTreeMap) for storing our mapping:

*/
use std::collections::BTreeMap;
/**

And then you'd think it'd be as simple as mapping keys to values, like this:

```rust
# #![allow(dead_code)]
# use std::collections::BTreeMap;
# struct Key;
# struct Value;
struct Table {
    entries: BTreeMap<Key, Value>,
}
```

But this isn't quite enough, though, for three reasons:

1. We need to track the [`Version`] of key-value mappings, so that we can
   [`redact`](rumors::Peer::redact) old messages when they are superseded by
   newer ones. Redacting a message purges it locally, and also instructs peers
   who gossip with us to do the same. This will allow our application to stop
   holding on to (and gossiping about) old updates whose effect has been
   superseded by new ones.

2. We need to track the latest-applied [`Version`] among all updates, so that we
   can wait for our own writes to be applied -- this will allow us to ensure we
   always read our own writes.

3. We need to preserve the versions of removed key-value pairs, to ensure that
   we get a consistent ordering of operations even when keys are removed.

To that end, we'll attach a [`Version`] to every `Value`, and one to the whole
mapping, which we'll call `applied` -- and we'll also make our `Value` optional:

*/

#[derive(Debug, Default)]
pub struct Table {
    entries: BTreeMap<Key, (Version, Option<Value>)>,
    pub applied: Version,
}

/**

Before moving on, we should take a second and consider what this domain model is
giving us. At first blush, it might seem like we're essentially replicating
information which [`rumors`] must already be storing -- couldn't we just
directly query [`rumors`]'s state, rather than building this separate model on
top?

For this simple application, it might be possible to do this. But the general
principle to keep in mind here is that [`rumors`] can be used to distribute
*operations*, whereas we are modeling *state* here. Our application will
function as a state machine which consumes a causally ordered stream of
operations by gossiping with peers, applying them to its state.

This is typically the shape of an application you would build with [`rumors`].
Instead of treating the [`rumors::Peer`] as a *data store*, a more generalizable
and flexible pattern is to consider it as a *communication channel*, and to
architect your application to listen to incoming messages and produce outgoing
messages while operating on local state.

*/

/// ## Updating the table

/**

To update the table, we need a [`Version`] and the `Update` to apply. We'll
return an optional [`Version`] corresponding to the stored mapping which was
evicted by this update, if any was.

*/

impl Table {
    pub fn update(&mut self, version: Version, update: &Update) -> Option<Version> {
        use std::collections::btree_map::Entry;
        use std::cmp::Ordering;

        self.applied |= &version;

        let value = update.value.clone();
        match self.entries.entry(update.key.clone()) {
            Entry::Vacant(entry) => {
                entry.insert((version, value));
                None
            }
            Entry::Occupied(mut entry) => match version.ranked().cmp(&entry.get().0.ranked()) {
                Ordering::Greater => Some(entry.insert((version, value)).0),
                Ordering::Equal => None,
                Ordering::Less => Some(version),
            },
        }
    }
}

/**

Mostly, this `update` function is straightforward, but there are a few points to
notice. Walking through it in order:

1. `self.applied |= &version` sets `applied` to the *join* of itself and
   `version`; that is, the least [`Version`] which is greater than or equal to
   both itself and the incoming [`Version`]. This is the primary operation for
   combining [`Version`]s.

2. When we find the `Entry::Occupied`, we further compare the incoming update's
   version against the extant entry's version. Only when the incoming update's
   version supersedes the extant entry's version do we overwrite it; otherwise,
   we do nothing.

3. In doing the above, we make a *total* comparison using `version.ranked()`:
   this hands us back a [`Ranked`](before::Ranked), which is a view on a
   [`Version`] that extends its partial ordering to a total ordering. Any two
   [`Ranked`](before::Ranked) values order the same as their corresponding
   [`Version`]s whenever those [`Version`]s are ordered with respect to one
   another; when they are concurrent, [`Ranked`](before::Ranked) picks the
   lexicographic comparison of their byte representations as an arbitrary but
   deterministic tie-break.

   Doing this comparison here, in the `update` function, means that we can
   ensure that every peer, no matter what order they observe updates, will
   eventually converge on the same state.

*/

/// ## Reading the table

/**

In addition to updating the table, we can also read its contents, in a very
straightforward manner.

The only thing to note here is that we don't expose the internal versioning of
values from these interfaces; we don't need to, and other callers in the
application don't need that information. The only [`Version`] that can be
queried beyond this module is the `pub applied: Version` field of `Table`, which
will be queried elsewhere.

*/

impl Table {
    pub fn get(&self, key: &Key) -> Option<&Value> {
        self.entries.get(key)?.1.as_ref()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Key, &Value)> {
        self.entries
            .iter()
            .filter_map(|(key, (_, value))| Some((key, value.as_ref()?)))
    }
}

pub use crate::replica as next;
