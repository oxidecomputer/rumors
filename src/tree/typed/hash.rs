use std::fmt::{self, Debug};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Sha256, digest::Output};

/// Width in bytes of the Merkle digests exchanged during gossip.
pub(crate) const MERKLE_HASH_LEN: usize = 16;

/// Bytes in a full path to a leaf: one byte per 256-ary tree level.
pub const PATH_LEN: usize = 32;

/// The Merkle digest of a subtree.
///
/// This is the result of HMAC-SHA-256 under the network's [`HashKey`] over the
/// subtree's canonical layout, truncated to the leading 16 bytes of the hash.
///
/// The key is derived from the network's secret
/// ([`NetworkKeys`](crate::network::NetworkKeys)), which prevents anyone who
/// hasn't ever joined the network from precomputing digests. Since all peers
/// joining the network are assumed to be authenticated, this prevents any party
/// who is not already entirely trusted from using indirect influence over peer
/// behavior (e.g. sending out-of-band messages to peers, or manipulating
/// network topology) from grinding hashes to engineer a non-accidental
/// collision.
///
/// There's a deliberate tradeoff being made here: the network keys are
/// *non-rotatable*, since they key every path in the tree, which means that any
/// *former* peer (even if application logic would reject them authenticating as
/// a peer directly) could still hold the network keys and thereby perform such
/// a precomputation attack. If a peer's authorization to join the network could
/// be revoked by the application *and* it is in-model to assume that an
/// adversary could have captured the network secret of the revoked peer (but
/// not controlled the peer's protocol behavior prior to revocation -- that's
/// always off-model, since peers are always fully trusted!), *and* if the
/// adversary has perfect control over all messages sent anywhere in the network
/// either via control of topology or global application message ordering, *and*
/// if the adversary has access to enough hashing power to grind a 128-bit
/// collision during such a period of total control or quiescence... *only then*
/// does this represent an opportunity for the adversary to engineer a hash
/// collision. Such a collision could only be used to redact existing messages
/// prematurely (i.e. without legitimate peers issuing such redaction), and not
/// to insert new messages of any kind. It's hard to imagine how this scenario
/// could possibly come to pass without the adversary also having direct control
/// of the peer *while the peer is un-revoked* in which case they could do
/// anything, so we permit this potentiality in exchange for halving our digests.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Default)]
#[repr(transparent)]
pub struct Hash([u8; MERKLE_HASH_LEN]);

/// Format a subtree digest as hexadecimal.
impl Debug for Hash {
    /// Display the raw digest bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex::encode(self.0).fmt(f)
    }
}

/// Domain tag distinguishing a leaf's hash input from a branch's.
const LEAF_TAG: u8 = 0;

/// Domain tag distinguishing a branch's hash input from a leaf's.
const BRANCH_TAG: u8 = 1;

/// Bytes a single child contributes to a branch preimage: its radix byte
/// followed by its [`MERKLE_HASH_LEN`]-byte hash.
const CHILD_RECORD_LEN: usize = 1 + MERKLE_HASH_LEN;

/// Bytes a branch preimage holds before its prefix and child records: the
/// domain tag, the height, the prefix's length byte, and the child count, a
/// big-endian `u16`.
const BRANCH_HEADER_LEN: usize = 3 * size_of::<u8>() + size_of::<u16>();

/// The most bytes [`HashKey::branch`] allocates for one preimage in the typed
/// tree: the header, a compressed prefix of at most [`PATH_LEN`] bytes, and a
/// record for each child of a full fan.
pub(crate) const MAX_BRANCH_PREIMAGE_LEN: usize =
    BRANCH_HEADER_LEN + PATH_LEN + CHILD_RECORD_LEN * (u8::MAX as usize + 1);

/// The maximum bytes allocated transiently while computing a hash.
///
/// This is used when computing synchronization budget quotas to ensure that we
/// account for all the memory that could be used.
///
/// Computing a branch's hash allocates its preimage, a record per child, and
/// frees it before the hash returns; the node keeps only the hash. Hashing
/// never yields, so a thread holds the preimages of one hashing descent at a
/// time, which nests one preimage per branch whose hash it computes along a
/// path: at most one per path byte, since each branch below another sits at
/// least one byte deeper. Each preimage holds at most
/// [`MAX_BRANCH_PREIMAGE_LEN`] bytes.
pub(crate) const HASHING_SCRATCH_BYTES: usize = PATH_LEN * MAX_BRANCH_PREIMAGE_LEN;

/// Expose a digest's comparison bytes.
impl Hash {
    /// Reference to the raw [`MERKLE_HASH_LEN`] bytes.
    pub fn as_bytes(&self) -> &[u8; MERKLE_HASH_LEN] {
        &self.0
    }
}

/// Wrap digest bytes read off a listing, without hashing them again.
impl From<[u8; MERKLE_HASH_LEN]> for Hash {
    /// Construct a digest from its raw bytes.
    fn from(bytes: [u8; MERKLE_HASH_LEN]) -> Self {
        Hash(bytes)
    }
}

/// Recover the comparison bytes.
impl From<Hash> for [u8; MERKLE_HASH_LEN] {
    /// Unwrap the digest.
    fn from(hash: Hash) -> Self {
        hash.0
    }
}

/// A full-width, 32-byte path from the root to a leaf.
///
/// [`Path::for_leaf`](super::Path::for_leaf) hashes a version's encoding at
/// this width, keyed by [`PathKey`].
pub struct PathHash([u8; PATH_LEN]);

/// Format a leaf address digest as hexadecimal.
impl Debug for PathHash {
    /// Display the raw digest bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex::encode(self.0).fmt(f)
    }
}

/// Expose a leaf address's bytes.
impl PathHash {
    /// Reference to the raw 32 bytes.
    pub fn as_bytes(&self) -> &[u8; PATH_LEN] {
        &self.0
    }
}

/// Bytes of each HMAC key the network's key schedule derives: one SHA-256
/// output, HMAC-SHA-256's full-strength key.
pub(crate) const HMAC_KEY_LEN: usize = size_of::<Output<Sha256>>();

/// The keyed hash that derives a network's leaf paths: HMAC-SHA-256 under the
/// path key, which the network's key schedule derives from its secret
/// ([`NetworkKeys`](crate::network::NetworkKeys)).
#[derive(Clone)]
pub struct PathKey(Hmac<Sha256>);

/// Derive leaf paths under one network's secret.
impl PathKey {
    /// Key the path hash with `key`, the path key the network's key schedule
    /// derives.
    ///
    /// [`NetworkKeys`](crate::network::NetworkKeys) derives each network's key
    /// once; everything else borrows it from there.
    pub(crate) fn new(key: &[u8; HMAC_KEY_LEN]) -> Self {
        Self(Hmac::new_from_slice(key).expect("HMAC accepts a key of any length"))
    }

    /// The key of trees tests build directly: the path hash under
    /// [`NetworkSecret::FIXTURE`](crate::network::NetworkSecret::FIXTURE),
    /// which `Tree::default` uses.
    #[cfg(any(test, feature = "test-internals"))]
    pub(crate) fn fixture() -> Self {
        crate::network::NetworkKeys::fixture().path().clone()
    }

    /// The keyed full-width hash of `bytes`.
    pub fn hash(&self, bytes: &[u8]) -> PathHash {
        let mut mac = self.0.clone();
        mac.update(bytes);
        PathHash(mac.finalize().into_bytes().into())
    }
}

/// Redacts the key: its state is a function of the network's secret.
impl Debug for PathKey {
    /// Show only the type's name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PathKey(..)")
    }
}

/// The keyed hash of a network's content tree: HMAC-SHA-256 under the network's
/// hash key, truncated to [`MERKLE_HASH_LEN`] bytes.
///
/// The network's key schedule derives the key from its secret
/// ([`NetworkKeys`](crate::network::NetworkKeys)).
#[derive(Clone)]
pub struct HashKey(Hmac<Sha256>);

/// Hash canonical node layouts under one network's secret.
impl HashKey {
    /// Key the tree hash with `key`, the hash key the network's key schedule
    /// derives.
    ///
    /// [`NetworkKeys`](crate::network::NetworkKeys) derives each network's key
    /// once; everything else borrows it from there.
    pub(crate) fn new(key: &[u8; HMAC_KEY_LEN]) -> Self {
        Self(Hmac::new_from_slice(key).expect("HMAC accepts a key of any length"))
    }

    /// The key of trees tests build directly: the tree hash under
    /// [`NetworkSecret::FIXTURE`](crate::network::NetworkSecret::FIXTURE),
    /// which `Tree::default` uses.
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        crate::network::NetworkKeys::fixture().hash().clone()
    }

    /// The keyed hash of a contiguous byte slice: HMAC-SHA-256 of `bytes` under
    /// this key, truncated to its leading [`MERKLE_HASH_LEN`] bytes.
    ///
    /// [`leaf`](Self::leaf) and [`branch`](Self::branch) are this function over
    /// their layouts; tests use it to check those layouts byte for byte.
    pub fn of(&self, bytes: &[u8]) -> Hash {
        let mut mac = self.0.clone();
        mac.update(bytes);
        Self::truncated(mac)
    }

    /// Finish `mac` and keep its leading [`MERKLE_HASH_LEN`] bytes, the
    /// truncation SP 800-107 approves for HMAC outputs.
    fn truncated(mac: Hmac<Sha256>) -> Hash {
        let full = mac.finalize().into_bytes();
        let mut out = [0u8; MERKLE_HASH_LEN];
        out.copy_from_slice(&full[..MERKLE_HASH_LEN]);
        Hash(out)
    }

    /// Hash `LEAF_TAG ‖ height ‖ suffix_len ‖ suffix`.
    ///
    /// `height` is the height of the trie position the digest describes, one
    /// byte. The suffix runs from shallowest to deepest path byte, with its
    /// length encoded in one byte. A leaf sits at height zero, so the
    /// position's height is the suffix's length: both are committed, so every
    /// preimage carries its height in the same place.
    ///
    /// [`Path::for_leaf`](super::Path::for_leaf) derives the path from the
    /// version. Neither the version's encoding nor the payload is repeated
    /// here. Comparisons at the same trie position share the preceding path, so
    /// the suffix supplies the remaining bytes needed to identify the leaf.
    ///
    /// # Panics
    ///
    /// Panics if `height` or the suffix's length exceeds 255. Unreachable
    /// through the typed tree, whose heights and compressed spans are bounded
    /// by the 32-byte path. Debug builds also panic if `height` differs from
    /// the suffix's length.
    pub fn leaf(&self, height: usize, suffix: &[u8]) -> Hash {
        debug_assert_eq!(
            height,
            suffix.len(),
            "a leaf's position lies one level above it per suffix byte",
        );
        let height = u8::try_from(height).expect("a trie position's height fits in one byte");
        let suffix_len =
            u8::try_from(suffix.len()).expect("a compressed span fits in one length byte");
        // Successive updates hash the concatenated input without allocating
        // a temporary buffer for the header and suffix.
        let mut mac = self.0.clone();
        mac.update(&[LEAF_TAG, height, suffix_len]);
        mac.update(suffix);
        Self::truncated(mac)
    }

    /// Hash `BRANCH_TAG ‖ height ‖ prefix_len ‖ prefix ‖ child_count ‖
    /// (radix ‖ hash)*`.
    ///
    /// `height` is the height of the trie position the digest describes, the
    /// top of the prefix, one byte. The prefix runs from shallowest to deepest
    /// path byte. Its length is one byte; the child count is a big-endian `u16`
    /// so it can represent all 256 children. Each child contributes one radix
    /// byte and its hash. Empty slots contribute nothing. The lengths and fixed
    /// record width keep different node layouts from producing the same hash
    /// input, and with the height they fix the height of the branch beneath the
    /// prefix too.
    ///
    /// # Canonicity
    ///
    /// Children must have distinct, ascending radixes. A branch has at least
    /// two children, except for the [empty root](Self::empty_root). Tree
    /// constructors collapse single-child branches and maximize compression, so
    /// equal version sets have the same layout and hash. Debug assertions catch
    /// single-child branches and unordered radixes here.
    ///
    /// # Panics
    ///
    /// Panics if `height` or `prefix`'s length exceeds 255. Unreachable through
    /// the typed tree, whose heights and compressed spans are bounded by the
    /// 32-byte path.
    pub fn branch(
        &self,
        height: usize,
        prefix: &[u8],
        children: impl IntoIterator<Item = (u8, Hash)>,
    ) -> Hash {
        // A contiguous input lets SHA-256 compress complete blocks directly
        // from it, rather than copying each field into its block buffer.
        // `benches/branch_hash.rs` compares this with updates for each field.
        // The tree's child iterators have exact size hints, so one allocation
        // holds the prefix and every child record.
        let height = u8::try_from(height).expect("a trie position's height fits in one byte");
        let prefix_len =
            u8::try_from(prefix.len()).expect("a compressed span fits in one length byte");
        let children = children.into_iter();
        let mut buf = Vec::with_capacity(
            BRANCH_HEADER_LEN + prefix.len() + CHILD_RECORD_LEN * children.size_hint().0,
        );
        buf.extend_from_slice(&[BRANCH_TAG, height, prefix_len]);
        buf.extend_from_slice(prefix);
        // The count is not known until the iterator is drained: reserve its
        // slot and backfill once the records are in.
        let count_at = buf.len();
        buf.extend_from_slice(&[0, 0]);
        let mut count: u16 = 0;
        let mut previous: Option<u8> = None;
        for (radix, child) in children {
            count = count
                .checked_add(1)
                .expect("branch fan-out is bounded by the 256-way radix");
            // Tree fans preserve this order; catch other callers that would
            // make a node's hash depend on child enumeration order.
            debug_assert!(
                previous.is_none_or(|previous| previous < radix),
                "branch children must arrive in strictly ascending radix order",
            );
            previous = Some(radix);
            buf.push(radix);
            buf.extend_from_slice(child.as_bytes());
        }
        // A singleton must be compressed into its child before hashing.
        debug_assert!(
            count != 1,
            "a one-child branch is unrepresentable under the canonical-shape invariant",
        );
        buf[count_at..count_at + 2].copy_from_slice(&count.to_be_bytes());
        self.of(&buf)
    }

    /// The hash of the empty tree: a prefixless branch with no children at the
    /// root's height, `BRANCH_TAG ‖ 32 ‖ 0 ‖ 0u16`.
    #[cfg(any(test, feature = "test-internals"))]
    pub fn empty_root(&self) -> Hash {
        use super::height::{Height, Root};
        self.branch(Root::HEIGHT, &[], [])
    }
}

/// Redacts the key: its state is a function of the network's secret.
impl Debug for HashKey {
    /// Show only the type's name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HashKey(..)")
    }
}

/// Recover the full-width digest bytes.
impl From<PathHash> for [u8; PATH_LEN] {
    /// Unwrap the digest.
    fn from(hash: PathHash) -> Self {
        hash.0
    }
}

#[cfg(test)]
mod tests;
