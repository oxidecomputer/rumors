use std::fmt::{self, Debug};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256, digest::Output};

/// Width in bytes of the Merkle digests exchanged during gossip.
///
/// This is a separate constant from [`PATH_LEN`] because in principle it could
/// differ (and in fact, *did* differ in past versions of `rumors`).
/// [`MERKLE_HASH_LEN`] is the width of hashes used for summarizing roots of
/// subtrees (which could in principle be truncated), whereas [`PATH_LEN`] is
/// the width of hashes used for computing the path from the root to a leaf
/// (which could not be truncated, because the structure is fixed).
pub(crate) const MERKLE_HASH_LEN: usize = 32;

/// Bytes in a full path to a leaf: one byte per 256-ary tree level.
pub(crate) const PATH_LEN: usize = 32;

/// The Merkle digest of a subtree.
///
/// This is the SHA-256 digest of the subtree's canonical layout
/// ([`leaf`](Self::leaf), [`branch`](Self::branch)), at full width. Gossip
/// stops comparing two subtrees when their digests match.
///
/// Digests are unkeyed: a subtree's digest depends only on the paths of the
/// leaves beneath it, not on the key that placed them, so the same leaves
/// digest alike whichever network placed them, and anyone can compute a digest.
/// Leaf paths, unlike digests, are keyed by the network's secret ([`PathKey`]);
/// [`NetworkSecret`](crate::network::NetworkSecret) says why.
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

/// The most bytes [`Hash::branch`] allocates for one preimage in the typed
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

/// Bytes of the path key the network's key schedule derives: one SHA-256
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

/// Hash canonical node layouts.
impl Hash {
    /// The SHA-256 digest of a contiguous byte slice.
    ///
    /// [`leaf`](Self::leaf) and [`branch`](Self::branch) are this function over
    /// their layouts; tests use it to check those layouts byte for byte.
    pub fn of(bytes: &[u8]) -> Hash {
        Hash(Sha256::digest(bytes).into())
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
    pub fn leaf(height: usize, suffix: &[u8]) -> Hash {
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
        let mut hasher = Sha256::new();
        hasher.update([LEAF_TAG, height, suffix_len]);
        hasher.update(suffix);
        Hash(hasher.finalize().into())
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
        height: usize,
        prefix: &[u8],
        children: impl IntoIterator<Item = (u8, Hash)>,
    ) -> Hash {
        // A contiguous input lets SHA-256 compress complete blocks directly
        // from it, rather than copying each field into its block buffer. The
        // tree's child iterators have exact size hints, so one allocation holds
        // the prefix and every child record.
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
        Self::of(&buf)
    }

    /// The hash of the empty tree: a prefixless branch with no children at the
    /// root's height, `BRANCH_TAG ‖ 32 ‖ 0 ‖ 0u16`.
    #[cfg(any(test, feature = "test-internals"))]
    pub fn empty_root() -> Hash {
        use super::height::{Height, Root};
        Self::branch(Root::HEIGHT, &[], [])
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
