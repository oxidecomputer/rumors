//! Bookmark attachment preserves ownership and reports storage failures.
//!
//! Every peer reads its record at attachment. Pristine seeds write nothing
//! until their first session; other peers also checkpoint at attachment. A
//! failure returns the unbookmarked peer for retry without reclaiming rights.
//! These tests distinguish storage errors from invalid records and check that
//! failed reads leave the stored bytes and the peer's state intact.

use rumors_testkit::common;

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use proptest::prelude::*;
use rumors::error::{BookmarkIo, FormatError};
use rumors::{Bookmark, MaybeBookmark, OnBadFormat, Peer, Unbookmarked};

use crate::common::flaky::{
    DurableStore, FaultFeed, FlakyInMemoryBookmark, RecordThenFail, persisted_record,
};
use crate::common::wire::block_on;
use rumors::testing::MEMORY_CAPACITY;
use rumors_testkit::common::property::SESSION_DIVISOR;
use rumors_testkit::common::seed::network_seed;
use rumors_testkit::divided_proptest;

/// Join the server's network with `bookmark` selected, returning the joined
/// peer, or the unbookmarked peer if attaching the bookmark failed after the
/// session.
async fn join_bookmarked<S: MaybeBookmark, B: Bookmark>(
    server: &Peer<String, S>,
    bookmark: B,
) -> Result<Peer<String, B>, Unbookmarked<String, B>> {
    let server = server.clone();
    let (joiner_end, serve_end) = rumors::testing::memory_connection(MEMORY_CAPACITY);
    let (join_out, serve_out) = tokio::join!(
        async move {
            let end = joiner_end;
            Peer::<String>::builder()
                .sync_memory_budget(0)
                .bookmark(bookmark)
                .join(end.read, end.write)
                .await
        },
        async move {
            let end = serve_end;
            server.gossip_once(end.read, end.write).await
        },
    );
    serve_out.expect("serve the join");
    match join_out {
        rumors::Join::Connected {
            peer,
            connection: rumors::Connection::Reusable { .. },
        } => Ok(peer),
        rumors::Join::Unbookmarked { unbookmarked, .. } => Err(unbookmarked),
        _ => panic!("got a peer"),
    }
}

divided_proptest! {
    #![divisor(SESSION_DIVISOR)]

    /// A pristine seed reads its record at attachment, so `seed` fails on a
    /// storage read fault with the storage's error and returns the peer, which
    /// records nothing even once a retry attaches the same storage.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn pristine_seed_reports_a_read_fault(network in network_seed()) {
        block_on(async {
            let store = Arc::new(Mutex::new(None));
            let faults = Arc::new(Mutex::new(FaultFeed::new(vec![true], Vec::new())));
            let bookmark = || FlakyInMemoryBookmark::new(store.clone(), faults.clone(), 0);

            let unbookmarked = network.builder::<String>()
                .sync_memory_budget(0)
                .bookmark(bookmark()).seed()
                .await
                .expect_err("a pristine seed must report the read fault");
            assert!(
                matches!(unbookmarked.error, BookmarkIo::Io(_)),
                "{:?}",
                unbookmarked.error,
            );

            // The scheduled fault is spent, so the retry reads the same
            // storage cleanly.
            let _peer = unbookmarked
                .retry_bookmark(bookmark())
                .await
                .expect("a pristine seed attaches readable storage");
            assert!(
                store.lock().unwrap().is_none(),
                "a pristine seed must record nothing at attachment",
            );
        });
    }

    /// A pristine seed caches the record it reads at attachment without
    /// writing, and its first session checkpoints from that cache without
    /// reading storage again.
    ///
    /// The first read after attachment is scheduled to fail, so a second
    /// read would fail the session.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn pristine_seed_caches_its_record_for_the_first_session(network in network_seed()) {
        block_on(async {
            // A peer joined into another network leaves a valid record.
            let store = Arc::new(Mutex::new(None));
            let reliable = || Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
            let other = Peer::<String>::builder().sync_memory_budget(0).seed();
            let recorder = FlakyInMemoryBookmark::new(store.clone(), reliable(), 0);
            drop(
                join_bookmarked(&other, recorder)
                    .await
                    .expect("healthy storage records the joined identity"),
            );
            let recorded = store.lock().unwrap().clone();
            assert!(recorded.is_some(), "the joined peer must leave a record");

            let faults = reliable();
            let seed = network.builder::<String>()
                .sync_memory_budget(0)
                .bookmark(FlakyInMemoryBookmark::new(store.clone(), faults.clone(), 0))
                .seed()
                .await
                .expect("a pristine seed attaches a valid record");
            assert_eq!(
                *store.lock().unwrap(),
                recorded,
                "a pristine seed must not write at attachment",
            );

            // Schedule the next read, the first after attachment, to fail.
            *faults.lock().unwrap() = FaultFeed::new(vec![true], Vec::new());
            seed.send("first".into()).unwrap();
            // Each side owns its end, so a failing side hangs up on the other.
            let (serve_end, join_end) = rumors::testing::memory_connection(MEMORY_CAPACITY);
            let (served, joined) = tokio::join!(
                async {
                    let end = serve_end;
                    seed.gossip_once(end.read, end.write).await
                },
                async move {
                    let end = join_end;
                    Peer::<String>::builder()
                        .sync_memory_budget(0)
                        .join(end.read, end.write)
                        .await
                },
            );
            served.expect("the first session checkpoints from the cached record");
            assert!(
                matches!(joined, rumors::Join::Connected { .. }),
                "the seed serves the join",
            );
            assert!(
                faults.lock().unwrap().may_fail(),
                "the first session must not read storage again",
            );
            assert!(
                persisted_record(&store).contains_key(&seed.network()),
                "the first session must store the seed's identity",
            );
        });
    }

    /// Failure before replacement returns the peer for retry and leaves storage absent.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn failed_persist_returns_peer_for_retry(network in network_seed()) {
        block_on(async {
            let server = network.builder::<String>().sync_memory_budget(0).seed();
            server.send("the meeting is at noon".to_string()).unwrap();
            let network = server.network();

            // Join with a store whose first write is scheduled to fail.
            let store = Arc::new(Mutex::new(None));
            let failing = FlakyInMemoryBookmark::new(
                store.clone(),
                Arc::new(Mutex::new(FaultFeed::new(vec![], vec![true]))),
                0,
            );
            let unbookmarked = join_bookmarked(&server, failing)
                .await
                .expect_err("the injected write failure must surface");
            let error = &unbookmarked.error;
            assert!(matches!(error, BookmarkIo::Io(_)));
            assert_eq!(
                error.to_string(),
                "flaky bookmark: injected write failure",
                "the surfaced error must be the bookmark's own",
            );
            assert!(
                store.lock().unwrap().is_none(),
                "this failure occurs before replacement",
            );

            // The handed-back peer retries cleanly over healthy storage.
            let healthy = FlakyInMemoryBookmark::new(
                store.clone(),
                Arc::new(Mutex::new(FaultFeed::new(vec![], vec![]))),
                0,
            );
            let _peer = unbookmarked
                .retry_bookmark(healthy)
                .await
                .expect("the retry over healthy storage persists");
            assert!(
                persisted_record(&store).contains_key(&network),
                "the retry must record this peer's identity",
            );
        });
    }

    /// A load failure returns the original peer and storage error, without writing.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn failed_load_returns_peer_for_retry(network in network_seed()) {
        block_on(async {
            let server = network.builder::<String>().sync_memory_budget(0).seed();
            server.send("keep this message".into()).unwrap();
            let hash = server.snapshot().hash();
            let network = server.network();
            // The first attachment records the joined peer's identity and then
            // fails, so the record names the peer each failure hands back.
            let recorded = Arc::new(Mutex::new(None));
            let unbookmarked = join_bookmarked(&server, RecordThenFail::new(recorded.clone()))
                .await
                .expect_err("the recording store fails");
            let record = persisted_record(&recorded);
            let party = record[&network][0].party();

            let store = Arc::new(Mutex::new(None));
            let failing = FlakyInMemoryBookmark::new(
                store.clone(),
                Arc::new(Mutex::new(FaultFeed::new(vec![true], vec![]))),
                0,
            );
            let unbookmarked = unbookmarked.retry_bookmark(failing).await.unwrap_err();
            assert!(matches!(unbookmarked.error, BookmarkIo::Io(_)));
            assert_eq!(unbookmarked.error.to_string(), "flaky bookmark: injected read failure");
            assert!(store.lock().unwrap().is_none());

            let healthy = FlakyInMemoryBookmark::new(
                store.clone(),
                Arc::new(Mutex::new(FaultFeed::new(vec![], vec![]))),
                0,
            );
            let peer = unbookmarked.retry_bookmark(healthy).await.unwrap();
            assert_eq!(&peer.dangerously_alias_party(), party);
            assert_eq!(peer.network(), network);
            assert_eq!(peer.snapshot().hash(), hash);
            assert!(persisted_record(&store).contains_key(&network));
        });
    }
}

proptest! {
    /// A pristine seed reads its record at attachment, so `seed` fails on an
    /// undecodable record with a format error and leaves the stored bytes
    /// untouched.
    ///
    /// The claim holds for every network seed and any stored record that
    /// cannot begin a bookmark envelope.
    #[test]
    fn pristine_seed_reports_an_undecodable_record(
        suffix in any::<Vec<u8>>(),
        network in network_seed(),
    ) {
        // A CBOR break cannot begin the bookmark envelope, whatever follows.
        let stored = Some([&[0xff][..], &suffix].concat());
        let store = Arc::new(Mutex::new(stored.clone()));
        let reliable = Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
        let bookmark = FlakyInMemoryBookmark::new(store.clone(), reliable, 0);

        let unbookmarked = block_on(
            network.builder::<String>().sync_memory_budget(0).bookmark(bookmark).seed(),
        )
        .expect_err("a pristine seed must report an undecodable record");
        prop_assert!(
            matches!(unbookmarked.error, BookmarkIo::Format(_)),
            "{:?}",
            unbookmarked.error,
        );
        prop_assert_eq!(&*store.lock().unwrap(), &stored, "a failed load must not write");
    }

    /// Malformed records report a format error without changing storage or the peer.
    #[test]
    fn corrupt_record_preserves_storage_and_peer(
        suffix in any::<Vec<u8>>(),
        network in network_seed(),
    ) {
        block_on(async {
            let server = network.builder::<String>().sync_memory_budget(0).seed();
            server.send("keep this message".into()).unwrap();
            let hash = server.snapshot().hash();
            let network = server.network();
            // The first attachment records the joined peer's identity and then
            // fails, so the record names the peer the format failure hands back.
            let recorded = Arc::new(Mutex::new(None));
            let unbookmarked = join_bookmarked(&server, RecordThenFail::new(recorded.clone()))
                .await
                .expect_err("the recording store fails");
            let record = persisted_record(&recorded);
            let party = record[&network][0].party();
            // A CBOR break cannot begin the bookmark envelope, regardless of
            // the suffix. No payload can accidentally turn this into a valid record.
            let mut bytes = vec![0xff];
            bytes.extend(suffix);
            let store = Arc::new(Mutex::new(Some(bytes.clone())));
            let bookmark = FlakyInMemoryBookmark::new(
                store.clone(),
                Arc::new(Mutex::new(FaultFeed::new(vec![], vec![]))),
                0,
            );
            let unbookmarked = unbookmarked.retry_bookmark(bookmark).await.unwrap_err();
            assert!(matches!(unbookmarked.error, BookmarkIo::Format(_)));
            let peer = unbookmarked.continue_unbookmarked();
            assert_eq!(&peer.dangerously_alias_party(), party);
            assert_eq!(peer.network(), network);
            assert_eq!(*store.lock().unwrap(), Some(bytes));
            assert_eq!(peer.snapshot().hash(), hash);
        });
    }
}

divided_proptest! {
    #![divisor(SESSION_DIVISOR)]

    /// Failed attachment must not acquire rights still recorded for another incarnation.
    ///
    /// The returned peer has no bookmark, so subsequent gossip would have no storage
    /// check to catch an unsafe acquisition. Its identity must remain exactly the
    /// fresh fork it held before attachment.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn failed_attach_does_not_reclaim_into_an_unbookmarked_peer(network in network_seed()) {
        let reliable = || Arc::new(Mutex::new(FaultFeed::new(vec![], vec![])));
        block_on(async {
            // A seeds network N over a reliable store and gossips it onward.
            let store_a = Arc::new(Mutex::new(None));
            let a = network.builder::<String>()
                .sync_memory_budget(0)
                .bookmark(FlakyInMemoryBookmark::new(store_a, reliable(), 0)).seed()
                .await
                .expect("the seed attaches");

            // B joins a fork from A and records it durably, then "crashes":
            // its region survives only as a stranded entry in B's store.
            let store_b = Arc::new(Mutex::new(None));
            let b = join_bookmarked(&a, FlakyInMemoryBookmark::new(store_b.clone(), reliable(), 1))
                .await
                .expect("B records its fork");
            let stranded = b.dangerously_alias_party();
            drop(b);

            // Advance the network so a recovering peer's frontier strictly
            // dominates the stranded region's recorded version (the precondition
            // for `reclaim` to fold it in).
            a.send("tick".to_string()).unwrap();

            // B' recovers: a *fresh* fork from A, disjoint from the stranded
            // region. Its first attachment records that fork and then fails, so
            // the record names it.
            let store_c = Arc::new(Mutex::new(None));
            let b_prime = join_bookmarked(&a, RecordThenFail::new(store_c.clone()))
                .await
                .expect_err("the recording store fails");
            let record_c = persisted_record(&store_c);
            let fresh = record_c[&a.network()][0].party();
            assert!(
                fresh.is_disjoint(&stranded),
                "the fresh fork must be disjoint from the stranded region",
            );

            // Attach B's old store — which still holds the stranded region — over a
            // write scheduled to fail.
            let failing = FlakyInMemoryBookmark::new(
                store_b.clone(),
                Arc::new(Mutex::new(FaultFeed::new(vec![], vec![true]))),
                1,
            );
            let peer = b_prime
                .retry_bookmark(failing)
                .await
                .expect_err("the injected write must fail the attach")
                .continue_unbookmarked();

            // These rights remain available to a future incarnation. Acquiring
            // them here would allow two peers to generate versions in the same region.
            let after = peer.dangerously_alias_party();
            assert!(
                after.is_disjoint(&stranded),
                "a failed attach must not reclaim the stranded region into the peer",
            );
            assert_eq!(
                &after, fresh,
                "a failed attach must leave the live party untouched",
            );
            assert!(
                persisted_record(&store_b)
                    .get(&peer.network())
                    .is_some_and(|clocks| clocks
                        .iter()
                        .any(|clock| !clock.party().is_disjoint(&stranded))),
                "the stranded region must remain recorded on disk, unreclaimed",
            );
        });
    }
}

/// Storage that overwrites any stored record `rumors` cannot decode.
///
/// It delegates reads and writes to `inner`, and counts how often `rumors`
/// asks it what to do with an undecodable record.
struct Overwriting<B> {
    /// The storage that holds the bytes.
    inner: B,
    /// How many times `rumors` has called `on_bad_format`.
    bad_formats: Arc<AtomicUsize>,
}

/// Wrap storage and share the count of undecodable records.
impl<B> Overwriting<B> {
    /// Overwrite undecodable records in `inner`.
    fn new(inner: B) -> Self {
        Self {
            inner,
            bad_formats: Arc::default(),
        }
    }
}

/// Delegate storage and choose `Overwrite` for every decode failure.
impl<B: Bookmark + Sync> Bookmark for Overwriting<B> {
    /// The wrapped storage's error.
    type Error = B::Error;
    /// The wrapped storage's reader.
    type Reader = B::Reader;

    /// Read the wrapped storage.
    async fn load(&self) -> Result<Option<Self::Reader>, Self::Error> {
        self.inner.load().await
    }

    /// Replace the wrapped storage's record.
    async fn store(&self, bytes: Vec<u8>) -> Result<(), Self::Error> {
        self.inner.store(bytes).await
    }

    /// Count the call and overwrite, panicking if `rumors` offers a failure
    /// to read the bytes, which is not a decode failure.
    fn on_bad_format(&self, error: &FormatError) -> OnBadFormat {
        assert!(
            !matches!(error, FormatError::Read(_)),
            "a reader failure must not be offered for overwriting: {error:?}",
        );
        self.bad_formats.fetch_add(1, Ordering::Relaxed);
        OnBadFormat::Overwrite
    }
}

/// Storage that holds a record whose reader fails before yielding any byte.
#[derive(Default)]
struct UnreadableRecord {
    /// The bytes of each store, in order.
    stores: Arc<Mutex<Vec<Vec<u8>>>>,
}

/// Open a reader that fails, and record each store.
impl Bookmark for UnreadableRecord {
    /// Never returned: opening the record succeeds.
    type Error = std::io::Error;
    /// A reader that fails on its first read.
    type Reader = FailingReader;

    /// Report a stored record, read through a failing reader.
    async fn load(&self) -> Result<Option<Self::Reader>, Self::Error> {
        Ok(Some(FailingReader))
    }

    /// Record the bytes.
    async fn store(&self, bytes: Vec<u8>) -> Result<(), Self::Error> {
        self.stores.lock().unwrap().push(bytes);
        Ok(())
    }
}

/// A reader whose every read fails.
struct FailingReader;

/// Fail every read.
impl tokio::io::AsyncRead for FailingReader {
    /// Report an I/O error.
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::other("injected reader failure")))
    }
}

/// Storage holding `0xff` followed by `suffix`, which no bookmark decodes
/// because a CBOR break cannot begin the bookmark envelope.
fn undecodable_store(suffix: &[u8]) -> DurableStore {
    Arc::new(Mutex::new(Some([&[0xff][..], suffix].concat())))
}

/// Storage over `store` that never fails.
fn reliable_bookmark(store: DurableStore, label: usize) -> FlakyInMemoryBookmark {
    let reliable = Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
    FlakyInMemoryBookmark::new(store, reliable, label)
}

divided_proptest! {
    #![divisor(SESSION_DIVISOR)]

    /// A pristine seed attaches without writing over an undecodable record
    /// that its storage chooses to overwrite.
    ///
    /// The seed's first session replaces the record with one that holds the
    /// seed's identity.
    ///
    /// The claim holds for every network seed and any stored record that
    /// cannot begin a bookmark envelope.
    #[test]
    fn overwrite_seeds_over_an_undecodable_record(
        suffix in any::<Vec<u8>>(),
        network in network_seed(),
    ) {
        block_on(async {
            let store = undecodable_store(&suffix);
            let stored = store.lock().unwrap().clone();
            let bookmark = Overwriting::new(reliable_bookmark(store.clone(), 0));
            let bad_formats = bookmark.bad_formats.clone();
            let seed = network.builder::<String>()
                .sync_memory_budget(0)
                .bookmark(bookmark)
                .seed()
                .await
                .expect("a seed attaches over a record its storage overwrites");
            assert!(bad_formats.load(Ordering::Relaxed) > 0, "the storage chose");
            assert_eq!(*store.lock().unwrap(), stored, "a pristine seed writes nothing at attachment");

            // The seed's first session stores its identity before it shares it.
            join_bookmarked(&seed, reliable_bookmark(Arc::default(), 1))
                .await
                .expect("the seed serves a join");
            let identity = seed.dangerously_alias_party();
            let record = persisted_record(&store);
            assert!(
                record[&seed.network()].iter().any(|clock| !clock.party().is_disjoint(&identity)),
                "the replacement record holds the seed's identity",
            );
        });
    }

    /// A joiner whose storage chooses `Overwrite` joins over an undecodable
    /// record and replaces it with one that holds the joiner's identity.
    ///
    /// A restart that joins over the same storage, rejecting undecodable
    /// records, attaches only if the replacement decodes, and reclaims the
    /// recorded identity in its first session.
    ///
    /// The claim holds for every network seed and any stored record that
    /// cannot begin a bookmark envelope.
    #[test]
    fn overwrite_joins_over_an_undecodable_record(
        suffix in any::<Vec<u8>>(),
        network in network_seed(),
    ) {
        block_on(async {
            let server = network.builder::<String>().sync_memory_budget(0).seed();
            let store = undecodable_store(&suffix);
            let bookmark = Overwriting::new(reliable_bookmark(store.clone(), 0));
            let bad_formats = bookmark.bad_formats.clone();
            let joined = join_bookmarked(&server, bookmark)
                .await
                .expect("a joiner attaches over a record its storage overwrites");
            assert!(bad_formats.load(Ordering::Relaxed) > 0, "the storage chose");
            let identity = joined.dangerously_alias_party();
            let record = persisted_record(&store);
            assert!(
                record[&server.network()].iter().any(|clock| clock.party() == &identity),
                "the replacement record holds the joiner's identity",
            );
            drop(joined);

            // A restart over the same storage rejects undecodable records, so
            // it attaches only if the replacement record decodes. Attachment
            // reclaims nothing; the restart's first session reclaims the
            // recorded identity once its frontier has caught up with it.
            let rebuilt = join_bookmarked(&server, reliable_bookmark(store.clone(), 1))
                .await
                .expect("the replacement record decodes");
            // Each side owns its end, so a failing side hangs up on the other.
            let (rebuilt_end, server_end) = rumors::testing::memory_connection(MEMORY_CAPACITY);
            let (rebuilt_out, server_out) = tokio::join!(
                async {
                    let end = rebuilt_end;
                    rebuilt.gossip_once(end.read, end.write).await
                },
                async {
                    let end = server_end;
                    server.gossip_once(end.read, end.write).await
                },
            );
            rebuilt_out.expect("the restart gossips");
            server_out.expect("the server gossips");
            assert!(
                !rebuilt.dangerously_alias_party().is_disjoint(&identity),
                "the rebuilt peer reclaims the identity the replacement record holds",
            );
        });
    }

    /// A peer retrying attachment over storage that chooses `Overwrite`
    /// attaches over an undecodable record and replaces it with the peer's
    /// own identity.
    ///
    /// The claim holds for every network seed and any stored record that
    /// cannot begin a bookmark envelope.
    #[test]
    fn overwrite_attaches_over_an_undecodable_record(
        suffix in any::<Vec<u8>>(),
        network in network_seed(),
    ) {
        block_on(async {
            let server = network.builder::<String>().sync_memory_budget(0).seed();
            // The first attachment records the joined peer's identity and then
            // fails, so the record names the peer that the failure hands back.
            let recorded = Arc::new(Mutex::new(None));
            let unbookmarked = join_bookmarked(&server, RecordThenFail::new(recorded.clone()))
                .await
                .expect_err("the recording store fails");
            let first_record = persisted_record(&recorded);
            let identity = first_record[&server.network()][0].party();
            let store = undecodable_store(&suffix);
            let peer = unbookmarked
                .retry_bookmark(Overwriting::new(reliable_bookmark(store.clone(), 0)))
                .await
                .expect("the peer attaches over a record its storage overwrites");
            assert_eq!(&peer.dangerously_alias_party(), identity);
            let record = persisted_record(&store);
            assert!(
                record[&server.network()].iter().any(|clock| clock.party() == identity),
                "the replacement record holds the peer's identity",
            );
        });
    }

    /// A failure to read the stored bytes fails a seed's attachment with
    /// [`FormatError::Read`] even when the storage would overwrite an
    /// undecodable record.
    ///
    /// The record may be intact, so the storage is neither asked nor written.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn overwrite_still_reports_an_unreadable_record(network in network_seed()) {
        let bookmark = Overwriting::new(UnreadableRecord::default());
        let bad_formats = bookmark.bad_formats.clone();
        let stores = bookmark.inner.stores.clone();
        let unbookmarked = block_on(
            network.builder::<String>().sync_memory_budget(0).bookmark(bookmark).seed(),
        )
        .expect_err("a reader failure fails attachment");
        prop_assert!(
            matches!(unbookmarked.error, BookmarkIo::Format(FormatError::Read(_))),
            "{:?}",
            unbookmarked.error,
        );
        prop_assert_eq!(bad_formats.load(Ordering::Relaxed), 0, "the storage is not asked");
        prop_assert!(stores.lock().unwrap().is_empty(), "a failed read must not write");
    }
}
