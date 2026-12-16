//! The [`rumors::Network`] guard: combining operations must refuse peers from a
//! different seed, even when their parties happen to look disjoint.
//!
//! Covers handle inheritance, join propagation, gossip, and retirement.

use rumors_testkit::common;

use std::sync::{Arc, Mutex};

use rumors::error::Mismatch;
use rumors::testing::{IoPlan, IoSide, MEMORY_CAPACITY, wrap_io};
use rumors::{Error, MaybeBookmark, Peer, Retire};

use crate::common::flaky::{DurableStore, FaultFeed, FlakyInMemoryBookmark};
use crate::common::wire::{assert_connection_drained, block_on};
use rumors_testkit::common::property::{LOCAL_DIVISOR, SESSION_DIVISOR};
use rumors_testkit::common::seed::{NetworkSeed, distinct_network_seeds, network_seed};
use rumors_testkit::divided_proptest;

/// A peer founding the network `network` names. The seed's stream supplies the
/// network's secret, and with it its identifier: distinct seeds give distinct
/// networks, and the tests rely on nothing else about the identifiers.
fn seeded<T: serde::Serialize + serde::de::DeserializeOwned + Eq + Send + Sync + 'static>(
    network: NetworkSeed,
) -> Peer<T> {
    network.builder().sync_memory_budget(0).seed()
}

divided_proptest! {
    #![divisor(LOCAL_DIVISOR)]

    /// Every handle on one set of messages belongs to the same network.
    ///
    /// A [`Peer`]'s clones and snapshots carry its
    /// [`Network`](rumors::Network) unchanged.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn clones_preserve_network(network in network_seed()) {
        let peer = network.builder::<u64>().sync_memory_budget(0).seed();
        let network = peer.network();
        assert_eq!(peer.clone().network(), network);
        assert_eq!(
            peer.snapshot().network(),
            network,
            "a snapshot carries its set's network"
        );
    }

    /// Independent [`seed`](Peer::seed)s create distinct networks — the positive
    /// signal that they share no causal history.
    ///
    /// The claim holds for every pair of distinct network seeds.
    #[test]
    fn independent_seeds_differ(
        (network, other_network) in distinct_network_seeds(),
    ) {
        let a = seeded::<u64>(network);
        let b = seeded::<u64>(other_network);
        assert_ne!(a.network(), b.network());
    }
}

/// Items each end flushes before its first frame: the preamble and the
/// greeting, one flush each.
const HANDSHAKE_FLUSHES: usize = 2;

divided_proptest! {
    #![divisor(SESSION_DIVISOR)]

    /// Gossip rejects a foreign network before sending a reconciliation frame.
    ///
    /// Both populated replicas remain unchanged, so the test distinguishes an
    /// early handshake rejection from reconciliation followed by an error.
    ///
    /// The claim holds for every pair of distinct network seeds.
    #[test]
    fn gossip_rejects_foreign_network(
        (network, other_network) in distinct_network_seeds(),
    ) {
        let alice = seeded::<u64>(network);
        let bob = seeded::<u64>(other_network);
        alice.send(1).unwrap();
        bob.send(2).unwrap();
        let alice_hash = alice.snapshot().hash();
        let bob_hash = bob.snapshot().hash();

        let (alice_out, bob_out, alice_report, bob_report) = block_on(async {
            let (a_end, b_end) = rumors::testing::memory_connection(rumors::testing::MEMORY_CAPACITY);
            let (a_read, a_write, alice_report) = wrap_io(
                IoSide::Left,
                IoPlan::default(),
                a_end.read.into_inner(),
                a_end.write,
            );
            let (b_read, b_write, bob_report) = wrap_io(
                IoSide::Right,
                IoPlan::default(),
                b_end.read.into_inner(),
                b_end.write,
            );
            let (alice_out, bob_out) = tokio::join!(
                alice.gossip_once(a_read, a_write),
                bob.gossip_once(b_read, b_write)
            );
            (alice_out, bob_out, alice_report, bob_report)
        });

        for (outcome, ours, theirs) in [
            (alice_out, alice.network(), bob.network()),
            (bob_out, bob.network(), alice.network()),
        ] {
            let Err(Error::Mismatch(Mismatch::Network(mismatch))) = outcome else {
                panic!("expected a network mismatch, got {outcome:?}");
            };
            assert_eq!(mismatch.local.network(), ours);
            assert_eq!(mismatch.remote.network(), theirs);
        }
        assert_eq!(alice.snapshot().hash(), alice_hash);
        assert_eq!(bob.snapshot().hash(), bob_hash);
        for report in [alice_report.snapshot(), bob_report.snapshot()] {
            assert!(
                report.flushes <= HANDSHAKE_FLUSHES,
                "a network mismatch must fail before reconciliation flushes a frame: {} flushes",
                report.flushes,
            );
        }
    }

    /// Foreign-network retirement returns the donor with its content and party intact.
    ///
    /// The claim holds for every pair of distinct network seeds.
    #[test]
    fn retire_rejects_foreign_network_without_consuming_the_peer(
        (network, other_network) in distinct_network_seeds(),
    ) {
        let donor = seeded::<u64>(network);
        donor.send(1).unwrap();
        let donor_hash = donor.snapshot().hash();
        let donor_party = donor.dangerously_alias_party();

        let absorber = seeded::<u64>(other_network);
        absorber.send(2).unwrap();
        let absorber_hash = absorber.snapshot().hash();

        let (retired, served) = block_on(async {
            let (donor_end, absorber_end) =
                rumors::testing::memory_connection(rumors::testing::MEMORY_CAPACITY);
            tokio::join!(
                donor.retire(donor_end.read, donor_end.write),
                absorber.gossip_once(absorber_end.read, absorber_end.write),
            )
        });

        let Retire::Recovered { peer: donor, error } = retired else {
            panic!("a network mismatch must return the donor, got {retired:?}");
        };
        assert!(matches!(error, Error::Mismatch(Mismatch::Network(_))));
        assert!(matches!(
            served,
            Err(Error::Mismatch(Mismatch::Network(_)))
        ));

        assert_eq!(donor.snapshot().hash(), donor_hash);
        assert_eq!(donor.dangerously_alias_party(), donor_party);
        assert_eq!(absorber.snapshot().hash(), absorber_hash);
    }

    /// A joined peer adopts the provider's network, so it lands in exactly
    /// the network it was served from and can subsequently combine with it.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn join_adopts_provider_network(network in network_seed()) {
        let provider = network.builder::<u64>().sync_memory_budget(0).seed();
        provider.send_all([1, 2, 3]).unwrap();
        let provider_network = provider.network();

        let joiner = block_on(async move {
            let (mut a_end, mut b_end) =
                rumors::testing::memory_connection(rumors::testing::MEMORY_CAPACITY);
            let (provider_out, join_out) = tokio::join!(
                provider.gossip_once(&mut a_end.read, &mut a_end.write),
                Peer::<u64>::join(&mut b_end.read, &mut b_end.write),
            );
            provider_out.expect("provider gossip");
            let joined = match join_out {
                rumors::Join::Connected { peer, connection: rumors::Connection::Reusable { .. } } => peer,
                _ => panic!("provider served the join"),
            };
            assert_connection_drained(a_end, b_end);
            joined
        });

        assert_eq!(
            joiner.network(),
            provider_network,
            "joined peer must join the provider's network",
        );
    }
}

/// A peer founding the network `network` names, holding one message, with a
/// bookmark over a fresh store whose faults follow `faults`, and a peer joined
/// from it without a bookmark.
///
/// Serving the join leaves a record in the store and the founder's record
/// cached.
fn bookmarked_with_member(
    network: NetworkSeed,
    faults: &Arc<Mutex<FaultFeed>>,
) -> (DurableStore, Peer<u64, FlakyInMemoryBookmark>, Peer<u64>) {
    let store: DurableStore = Arc::new(Mutex::new(None));
    let bookmark = FlakyInMemoryBookmark::new(store.clone(), faults.clone(), 0);
    block_on(async {
        let founder = network
            .builder::<u64>()
            .sync_memory_budget(0)
            .bookmark(bookmark)
            .seed()
            .await
            .expect("a pristine seed attaches healthy storage");
        founder.send(1).unwrap();
        let (served, joined) = {
            let (serve_end, join_end) = rumors::testing::memory_connection(MEMORY_CAPACITY);
            tokio::join!(
                founder.gossip_once(serve_end.read, serve_end.write),
                Peer::<u64>::builder()
                    .sync_memory_budget(0)
                    .join(join_end.read, join_end.write),
            )
        };
        served.expect("healthy storage serves the join");
        let rumors::Join::Connected { peer: member, .. } = joined else {
            panic!("the founder serves the join");
        };
        (store, founder, member)
    })
}

/// Run one gossip session between `a` and `b` over an in-memory connection.
///
/// Each side owns its end, so a side that fails hangs up on the other instead
/// of leaving it waiting.
async fn gossip_pair<A: MaybeBookmark, B: MaybeBookmark>(
    a: &Peer<u64, A>,
    b: &Peer<u64, B>,
) -> (Result<(), Error<A>>, Result<(), Error<B>>) {
    let (a_end, b_end) = rumors::testing::memory_connection(MEMORY_CAPACITY);
    tokio::join!(
        async move { a.gossip_once(a_end.read, a_end.write).await.map(drop) },
        async move { b.gossip_once(b_end.read, b_end.write).await.map(drop) },
    )
}

/// Assert that `outcome` reports a network mismatch between `ours` and
/// `theirs`, each ranked by the event floor of its current frontier.
fn assert_network_mismatch<O: MaybeBookmark, T: MaybeBookmark, E: MaybeBookmark>(
    outcome: Result<(), Error<E>>,
    ours: &Peer<u64, O>,
    theirs: &Peer<u64, T>,
) {
    let Err(Error::Mismatch(Mismatch::Network(mismatch))) = outcome else {
        panic!("expected a network mismatch, got {outcome:?}");
    };
    assert_eq!(mismatch.local.network(), ours.network());
    assert_eq!(
        mismatch.local.min_events(),
        &ours.snapshot().latest().min_ticks()
    );
    assert_eq!(mismatch.remote.network(), theirs.network());
    assert_eq!(
        mismatch.remote.min_events(),
        &theirs.snapshot().latest().min_ticks()
    );
}

divided_proptest! {
    #![divisor(SESSION_DIVISOR)]

    /// A peer gossiping with a peer of another network reports the mismatch,
    /// with both networks' precedence, even when its next bookmark store is
    /// scheduled to fail.
    ///
    /// That peer has a send its checkpoint would store, so a peer that
    /// checkpointed in the session would spend the fault; the unspent fault
    /// and the unchanged record show that it attempted no store.
    ///
    /// The claim holds for every pair of distinct network seeds.
    #[test]
    fn foreign_gossip_reports_the_mismatch_despite_a_failing_store(
        (network, other_network) in distinct_network_seeds(),
    ) {
        let faults = Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
        let (store, alice, _member) = bookmarked_with_member(network, &faults);
        alice.send(2).unwrap();
        let recorded = store.lock().unwrap().clone();
        let bob = seeded::<u64>(other_network);
        bob.send(3).unwrap();
        *faults.lock().unwrap() = FaultFeed::new(Vec::new(), vec![true]);

        let (alice_out, bob_out) = block_on(gossip_pair(&alice, &bob));

        assert_network_mismatch(alice_out, &alice, &bob);
        assert_network_mismatch(bob_out, &bob, &alice);
        assert!(
            faults.lock().unwrap().may_fail(),
            "a foreign session must not attempt a bookmark store",
        );
        assert_eq!(*store.lock().unwrap(), recorded, "a foreign session must store nothing");
    }

    /// A peer gossiping with a peer of another network reports the mismatch,
    /// with both networks' precedence, even when its record is not cached and
    /// its next bookmark load is scheduled to fail.
    ///
    /// The peer drops its cached record when a store within its own network
    /// fails, so a peer that checkpointed in the session would load, spending
    /// the fault; the unspent fault shows that it attempted no load.
    ///
    /// The claim holds for every pair of distinct network seeds.
    #[test]
    fn foreign_gossip_reports_the_mismatch_despite_a_failing_load(
        (network, other_network) in distinct_network_seeds(),
    ) {
        let faults = Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
        let (_store, alice, member) = bookmarked_with_member(network, &faults);
        alice.send(2).unwrap();
        *faults.lock().unwrap() = FaultFeed::new(Vec::new(), vec![true]);
        let (dropped_cache, _) = block_on(gossip_pair(&alice, &member));
        assert!(
            matches!(dropped_cache, Err(Error::Bookmark(_))),
            "the failed store within the network must fail the session: {dropped_cache:?}",
        );
        let bob = seeded::<u64>(other_network);
        bob.send(3).unwrap();
        *faults.lock().unwrap() = FaultFeed::new(vec![true], Vec::new());

        let (alice_out, bob_out) = block_on(gossip_pair(&alice, &bob));

        assert_network_mismatch(alice_out, &alice, &bob);
        assert_network_mismatch(bob_out, &bob, &alice);
        assert!(
            faults.lock().unwrap().may_fail(),
            "a foreign session must not attempt a bookmark load",
        );
    }

    /// A peer gossiping within its own network still stores before sharing,
    /// so its session fails with the storage's error when the store fails.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn gossip_within_the_network_fails_on_a_failing_store(network in network_seed()) {
        let faults = Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
        let (_store, alice, member) = bookmarked_with_member(network, &faults);
        alice.send(2).unwrap();
        *faults.lock().unwrap() = FaultFeed::new(Vec::new(), vec![true]);

        let (alice_out, _) = block_on(gossip_pair(&alice, &member));

        assert!(
            matches!(alice_out, Err(Error::Bookmark(_))),
            "a failed store within the network must fail the session: {alice_out:?}",
        );
        assert!(
            !faults.lock().unwrap().may_fail(),
            "the session must have attempted the scheduled store",
        );
    }
}
