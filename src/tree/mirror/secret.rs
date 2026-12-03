//! The item by which a provider hands a joining peer its network's secret.
//!
//! A peer that joins a network must come away holding the network's secret
//! (`NetworkSecret`), from which it derives the keys that place leaves and
//! digest subtrees. Once the preambles show that its counterparty is joining,
//! the provider sends the *secret item*, `NETWORK_SECRET_TAG(bstr(secret))`,
//! right after the preambles and ahead of its greeting. The joiner reads the
//! item before it sends its own greeting, and accepts the secret only if its
//! identifier is the network the provider's preamble declared.
//!
//! # What protects the secret
//!
//! The item carries the secret's bytes as they are, so the secret is exactly
//! as confidential as the transport that carries the session: whoever can read
//! the session's bytes can read the secret, just as they can read every message
//! the provider supplies in the same session.
//!
//! Subtree digests are unkeyed, so the secret lets nobody compute a digest
//! that anyone else could not. What the secret protects is leaf placement:
//! whoever holds it can
//! compute leaf paths, and so could steer versions into long shared path
//! prefixes that make gossip slower and costlier (`NetworkSecret` gives the
//! argument). Where the transport is confidential, an observer of the transport
//! cannot do that.
//!
//! The item is one tagged byte string whose length the reader checks, so a
//! later dialect can extend its contents by changing its declared length and
//! layout here alone.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

use crate::{
    Error, Network,
    counter::widen,
    error::{Phase, TransportOperation as Op},
    network::{NETWORK_BYTES, NetworkSecret},
    observe::SessionHandle,
    tags::NETWORK_SECRET_TAG,
    tree::mirror::cbor::{self, MAJOR_BSTR, MAJOR_TAG},
};

/// Bytes in the head of the item's tag.
const TAG_HEAD_LEN: usize = cbor::head_len(NETWORK_SECRET_TAG);

/// Bytes in the item's opening: the tag's head, then the head of a byte string
/// as wide as the secret.
const PREFIX_LEN: usize = TAG_HEAD_LEN + cbor::head_len(widen(NETWORK_BYTES));

/// Bytes in the complete secret item.
const ITEM_LEN: usize = PREFIX_LEN + NETWORK_BYTES;

/// The item's opening: [`NETWORK_SECRET_TAG`]'s head, then the head of a
/// [`NETWORK_BYTES`]-byte byte string, both as the shared CBOR writer renders
/// them.
fn prefix() -> [u8; PREFIX_LEN] {
    let mut prefix = [0; PREFIX_LEN];
    let (tag, len) = prefix.split_at_mut(TAG_HEAD_LEN);
    tag.copy_from_slice(cbor::render_head(MAJOR_TAG, NETWORK_SECRET_TAG).as_slice());
    len.copy_from_slice(cbor::render_head(MAJOR_BSTR, widen(NETWORK_BYTES)).as_slice());
    prefix
}

/// A defect in a received secret item.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SecretDefect {
    /// The item does not open with its tag wrapping a byte string as wide as
    /// the secret.
    #[error("the network secret item is not its tagged byte string")]
    Malformed,

    /// The secret belongs to a network other than the one the provider's
    /// preamble declared.
    #[error("the network secret's identifier is {received:?}, not the declared {declared:?}")]
    WrongNetwork {
        /// The network the provider's preamble declared.
        declared: Network,
        /// The public identifier of the secret received.
        received: Network,
    },
}

/// Write the network's secret item to a joining counterparty.
///
/// The item is not flushed here: the greeting follows it on the same write half
/// before this side waits for anything from the joiner, and that greeting's
/// flush delivers both. The joiner, which waits for this item before sending
/// its greeting, therefore never waits on bytes held in a buffer.
pub(crate) async fn send<W>(
    secret: &NetworkSecret,
    writer: &mut W,
    observe: &SessionHandle,
) -> Result<(), Error>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let item = encode(secret);
    writer
        .write_all(&*item)
        .await
        .map_err(|source| Error::transport(Phase::IdentityTransfer, Op::Write, source))?;
    observe.control_sent(&redacted());
    Ok(())
}

/// Receive the secret item of the network `declared`, which the provider's
/// preamble named.
pub(crate) async fn receive<R>(
    reader: &mut R,
    declared: Network,
    observe: &SessionHandle,
) -> Result<NetworkSecret, Error>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let mut item = Zeroizing::new([0; ITEM_LEN]);
    reader
        .read_exact(&mut *item)
        .await
        .map_err(|source| Error::transport(Phase::IdentityTransfer, Op::Read, source))?;
    let secret = decode(&item, declared)?;
    observe.control_received(&redacted());
    Ok(secret)
}

/// The complete secret item carrying `secret`.
///
/// The item holds the secret's bytes, so it zeroizes when it drops, as the
/// same best-effort hygiene as [`NetworkSecret`]'s own.
fn encode(secret: &NetworkSecret) -> Zeroizing<[u8; ITEM_LEN]> {
    let mut item = Zeroizing::new([0; ITEM_LEN]);
    let (opening, body) = item.split_at_mut(PREFIX_LEN);
    opening.copy_from_slice(&prefix());
    body.copy_from_slice(secret.as_bytes());
    item
}

/// The secret item as observers see it: the item's opening, with every byte of
/// the secret zeroed.
///
/// Observers receive each control item's bytes, and a session's observations
/// commonly reach logs and traces, which nothing keeps as confidential as the
/// transport. Zeroing the secret keeps it out of every observation while the
/// item keeps its tag, width and place among the session's items.
fn redacted() -> [u8; ITEM_LEN] {
    let mut item = [0; ITEM_LEN];
    item[..PREFIX_LEN].copy_from_slice(&prefix());
    item
}

/// If `wire` opens with a secret item, that item as observers see it
/// ([`redacted`]); otherwise `None`.
///
/// The oracle that holds observed items to the transport's bytes takes the
/// observed form of the secret item from here, so it accounts for the item's
/// every byte without repeating the secret.
#[cfg(any(test, feature = "test-internals"))]
pub(crate) fn as_observed(wire: &[u8]) -> Option<[u8; ITEM_LEN]> {
    (wire.len() >= ITEM_LEN && wire.starts_with(&prefix())).then(redacted)
}

/// Decode a complete secret item, checking its secret against the declared
/// network.
fn decode(item: &[u8; ITEM_LEN], declared: Network) -> Result<NetworkSecret, Error> {
    let violation = |defect| Error::violation(Phase::IdentityTransfer, defect);
    let (opening, body) = item.split_at(PREFIX_LEN);
    if opening != prefix() {
        return Err(violation(SecretDefect::Malformed));
    }
    let body: &[u8; NETWORK_BYTES] = body
        .try_into()
        .expect("the item's body is the secret's width, by `ITEM_LEN`");
    let secret = NetworkSecret::from_bytes(*body);
    let received = secret.network();
    if received != declared {
        return Err(violation(SecretDefect::WrongNetwork { declared, received }));
    }
    Ok(secret)
}

#[cfg(test)]
mod tests;
