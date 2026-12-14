//! Bookmark recovery preserves durable write history and identity ownership.
//!
//! The simulator generates sends, redactions, sessions, crashes, and
//! retirement, with wire and storage failures. Wire faults affect ordinary
//! gossip; join and retirement use clean connections but may fail through
//! storage. Each network descends from its own seed; histories from different
//! networks are never compared or reconciled.
//!
//! A local change becomes durable for these checks when its bookmark records it
//! or another replica learns it. Changes lost before either event may disappear
//! with their emitter. The tests check three independent consequences:
//!
//! - Every live identity is disjoint from the other live identities in its
//!   network.
//! - Its replica knows all durable writes made within the region it now owns.
//!   This catches premature recovery before a subsequent send can reuse a
//!   version.
//! - Successful synchronization preserves unredacted messages, and a final
//!   clean heal converges. Version-order checks also reject repeated durable
//!   emissions.
//!
//! The ordinary plans finish each session before taking another step. The
//! `concurrent` suite holds donation forks in flight while generated operations
//! advance the fleet, then completes or cancels the joins and tests recovery.
//! The storage-window suite separately controls pauses inside individual
//! stores.
//!
//! All sessions use the closed-world poller, so a stalled in-memory exchange
//! fails locally. Plans fix message IDs, network IDs, faults, and operation
//! order. Tokio's internal `select!` ordering can still change which frame
//! meets a wire cut; clean schedules replay exactly, while faulted schedules
//! retain that limit.

use rumors_testkit::common;
#[path = "bookmark_causality/concurrent.rs"]
mod concurrent;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use before::Party;
use proptest::prelude::*;
use rand_chacha::ChaChaRng;
use rumors::error::{Mismatch, ProtocolViolation};
use rumors::{
    Connection, Error, MaybeBookmark, Network, Peer, Retire, Snapshot, Version, error::BookmarkIo,
};

use crate::common::fault::{self, FaultPlan};
use crate::common::flaky::{
    DurableStore, FaultFeed, FlakyError, FlakyInMemoryBookmark, persisted_record,
};
use crate::common::sim::arb_fault;
use crate::common::wire::block_on;
use rumors::testing::MEMORY_CAPACITY;
use rumors_testkit::common::seed::{NetworkSeed, network_seed};

/// The message payload: a simulation-unique id that is also the message's
/// emission sequence number, so a single per-[`World`] counter assigns both at
/// once.
type Msg = u64;

/// The network seed of the deterministic scenarios: the seed of their
/// [`World`]'s network RNG.
///
/// Each network a world seeds draws its secret from that stream, and with it
/// its [`Network`] identifier; the identifiers decide the
/// `(min_ticks, network)` tie-break between fresh peers. A scenario pins one
/// path through those tie-breaks, so its seed stays fixed; the properties draw
/// theirs. The stream is ChaCha, whose output for a seed is fixed across
/// platforms and `rand` versions.
const SCENARIO_NETWORK_SEED: NetworkSeed = NetworkSeed::new(0);

/// A hard ceiling on heal-phase full-mesh rounds, per peer. A correct fleet
/// reaches a fixed point in a handful; the cap turns a convergence bug into a
/// loud failure rather than a hang.
const MAX_HEAL_ROUNDS_PER_PEER: usize = 16;

// ---- the emission log: the property's witness -------------------------------

/// An emitted message and the writer's local progress when it was sent.
struct Emission {
    /// The network in which this message was produced.
    network: Network,
    /// Its unique ID and real-time emission order.
    seq: u64,
    /// The complete causal version attached to the message.
    version: Version,
    /// Progress within the writer's identity, excluding remote observations.
    own: Version,
}

/// The durable record of every emission that became **known to the network** —
/// persisted by its emitter's bookmark *or* propagated to another peer —
/// grouped by network and the judge of the causality property.
///
/// Emissions are held *pending* on their node ([`Node::pending`]) until
/// [`secure`] promotes them here; a local send lost to a crash before being
/// secured was never known to the network, so reusing its version is not a
/// recycle.
///
/// [`secure`]: World::secure
#[derive(Default)]
struct EmissionLog {
    /// Durable emissions grouped by their network.
    durable: Mutex<BTreeMap<Network, Vec<Emission>>>,
}

/// Record durable emissions and check that their versions are never reused.
impl EmissionLog {
    /// Admit a now-durable emission, asserting it recycles no other durable
    /// emission in its network.
    ///
    /// A recycle is a *later*-emitted message (by `seq`) whose event version is
    /// dominated by or equal to an *earlier* durable one's — a version the
    /// network already held, handed out a second time.
    ///
    /// Checked as the durable set grows (rather than only in a final sweep) so
    /// the failure lands on the first offending emission — the most-shrunk
    /// witness proptest can reach.
    fn promote(&self, emission: Emission) {
        let mut durable = self.durable.lock().unwrap();
        let peers = durable.entry(emission.network).or_default();
        for other in peers.iter() {
            let (earlier, later) = if other.seq < emission.seq {
                (other, &emission)
            } else {
                (&emission, other)
            };
            // A recycle is `later <= earlier` in the causal (partial) order;
            // genuinely concurrent versions compare `None` and are fine.
            let recycled = later.version <= earlier.version;
            assert!(
                !recycled,
                "causality violation in network {:?}: durable emission #{} \
                 (version {:?}) is dominated by or equal to earlier durable \
                 emission #{} (version {:?}) — a recycled version identifier",
                emission.network, later.seq, later.version, earlier.seq, earlier.version,
            );
        }
        peers.push(emission);
    }

    /// Total number of durable emissions witnessed across all networks.
    fn len(&self) -> usize {
        self.durable.lock().unwrap().values().map(Vec::len).sum()
    }

    /// Whether the exact live leaf emission has been promoted durable.
    fn contains_exact(&self, network: Network, seq: u64, version: &Version) -> bool {
        self.durable
            .lock()
            .unwrap()
            .get(&network)
            .is_some_and(|emissions| {
                emissions
                    .iter()
                    .any(|emission| emission.seq == seq && emission.version == *version)
            })
    }
}

/// Whether storage protects the sender's own progress through this emission.
/// Remote observations do not need to be checkpointed to prevent version reuse.
fn store_covers(record: &BTreeMap<Network, Vec<before::Clock>>, emission: &Emission) -> bool {
    record
        .get(&emission.network)
        .is_some_and(|clocks| clocks.iter().any(|clock| emission.own <= *clock.version()))
}

/// Decode the id-regions a node has durably checkpointed for `network`, via the
/// same encode/decode round trip the bookmark itself makes.
///
/// A region recorded here can still be reclaimed after a crash, so it counts as
/// recoverable rather than lost.
fn store_parties(store: &DurableStore, network: Network) -> Vec<Party> {
    persisted_record(store)
        .into_iter()
        .filter(|(net, _)| *net == network)
        .flat_map(|(_, clocks)| clocks.into_iter().map(|clock| clock.into_parts().0))
        .collect()
}

// ---- the session error classifier -------------------------------------------

/// Admit only failures explained by this harness: transport cuts, injected
/// bookmark I/O, and network mismatches. Protocol and bookmark-format errors
/// indicate bugs, regardless of the types used by their diagnostic sources.
fn assert_not_codec_bug<B>(step: &str, error: &Error<B>)
where
    B: MaybeBookmark,
    B::Failure: InjectedIo,
{
    let transport = |io: &std::io::Error| io.kind() != std::io::ErrorKind::InvalidData;
    let admitted = match error {
        Error::Transport(error) => transport(&error.source),
        Error::Mismatch(Mismatch::Network(_)) => true,
        Error::Bookmark(failure) => failure.injected_io(),
        _ => false,
    };
    assert!(
        admitted,
        "{step}: a protocol, codec, or bookmark-format bug, not an injected disruption: {error:?}",
    );
}

/// Whether a bookmark failure is storage I/O, which this harness injects,
/// rather than a format error, which would be a bug.
trait InjectedIo {
    /// Whether this failure is storage I/O.
    fn injected_io(&self) -> bool;
}

/// A peer without a bookmark has no bookmark failures.
impl InjectedIo for std::convert::Infallible {
    /// Uninhabited.
    fn injected_io(&self) -> bool {
        match *self {}
    }
}

/// A bookmark failure is injected when it is storage I/O.
impl<E> InjectedIo for BookmarkIo<E> {
    /// Whether this is the storage's own I/O failure.
    fn injected_io(&self) -> bool {
        matches!(self, BookmarkIo::Io(_))
    }
}

/// Why a joiner came up without a live peer.
#[derive(Debug)]
enum JoinFailure {
    /// The join session failed before any peer existed.
    Join(Error),
    /// The join ended without a peer, which only a server that was itself
    /// joining could cause.
    NoPeer,
    /// The bookmark load before the session failed, so nothing was donated.
    Load(BookmarkIo<FlakyError>),
    /// The eager attach persist failed; the handed-back peer is dropped.
    Attach(BookmarkIo<FlakyError>),
}

// ---- the fleet --------------------------------------------------------------

/// One participant across all its incarnations: its live handle (or `Dormant`
/// after a crash or retirement), plus the durable state — store and fault
/// schedule — that outlives any single incarnation.
struct Node {
    /// Current incarnation, if this participant is running.
    state: NodeState,
    /// The durable identity bytes (the "disk"), shared with every incarnation.
    store: DurableStore,
    /// The bookmark fail schedule, shared for the same reason.
    faults: Arc<Mutex<FaultFeed>>,
    /// The network this node currently belongs to (its last-known one while
    /// dormant), so a revival rejoins the right network.
    network: Network,
    /// Emissions made by this incarnation that are not yet known to the
    /// network: neither persisted nor seen by another peer, so still erasable
    /// by a crash. Promoted to the durable [`EmissionLog`] once persisted or
    /// propagated.
    pending: Vec<Emission>,
    /// Redactions made by this incarnation that no other peer has seen.
    ///
    /// A crash discards them with the incarnation, and the message they deleted
    /// stays owed to the fleet. Promoted to the network's ledger
    /// ([`World::redacted`]) once another live peer's frontier dominates the
    /// redacter's.
    pending_redactions: Vec<Redacted>,
    /// Stable participant index, retained across restarts.
    label: usize,
}

/// Whether the participant currently owns a live replica.
enum NodeState {
    /// The running replica; boxed to keep dormant participants small.
    Live(Box<Peer<Msg, FlakyInMemoryBookmark>>),
    /// No live replica remains after a crash or retirement.
    Dormant,
}

/// Access the current replica and recreate its persistent storage handle.
impl Node {
    /// Whether an incarnation is running.
    fn is_live(&self) -> bool {
        matches!(self.state, NodeState::Live(_))
    }

    /// Borrow the running replica, if any.
    fn live(&self) -> Option<&Peer<Msg, FlakyInMemoryBookmark>> {
        match &self.state {
            NodeState::Live(peer) => Some(peer),
            NodeState::Dormant => None,
        }
    }

    /// Reattach the same store and failure schedule after restart.
    fn bookmark(&self) -> FlakyInMemoryBookmark {
        FlakyInMemoryBookmark::new(self.store.clone(), self.faults.clone(), self.label)
    }
}

/// The whole simulated world: the fleet, the shared emission log, and the
/// per-world sources of every input the plan does not carry.
struct World {
    /// Participants and their persistent state.
    nodes: Vec<Node>,
    /// Emissions whose versions are protected from reuse.
    emissions: EmissionLog,
    /// Unique payload for the next send.
    next_seq: u64,
    /// Durable own-write progress, including records that a later store
    /// removes.
    protected: BTreeMap<Network, Version>,
    /// The source of every network's [`Network`] identifier, seeded from the
    /// world's network seed, so a run replays its tie-breaks between fresh
    /// peers.
    rng: ChaChaRng,
    /// Every network this world has seeded, to assert they are pairwise
    /// distinct: two independently seeded peers sharing an identifier would
    /// gossip as one network while holding incomparable histories.
    networks: BTreeSet<Network>,
    /// The path this world took through every place a network identifier
    /// decides the outcome, which a reconstructed counterexample pins.
    path: Vec<PathEvent>,
    /// Every redaction the network has learned of, by network: the messages a
    /// session or the heal may legitimately end without.
    ///
    /// A redaction is modeled like an emission: it waits in its redacter's
    /// [`pending_redactions`](Node::pending_redactions) until some other live
    /// peer's frontier dominates the redacter's (the deletion propagated), and
    /// a crash before then discards it, so a message whose only redaction died
    /// with its redacter stays owed to the fleet.
    redacted: BTreeMap<Network, Vec<Redacted>>,
    /// The winning network's live content when the heal began, and the network
    /// itself: what [`assert_healed`](World::assert_healed) holds the converged
    /// fleet to, less the ledger. `None` until a heal has run.
    heal_start: Option<(Network, BTreeSet<u64>)>,
}

/// One redaction as the harness performed it.
///
/// The network, the message's id, the version the application handed to
/// `redact`, and the redacter's frontier afterwards, which another peer must
/// dominate to have learned of the deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Redacted {
    network: Network,
    seq: u64,
    version: Version,
    frontier: Version,
    /// The redacter's local write progress, excluding remote observations.
    own: Version,
}

/// One step of the path a plan takes through the places where a network's
/// identifier decides what happens; the reconstructed counterexamples pin the
/// whole path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PathEvent {
    /// A cross-network session resolved: `loser` rejoins into `winner`.
    Mismatch { winner: usize, loser: usize },
    /// `newcomer` joined from `server`, or stayed dormant on failure.
    Join {
        newcomer: usize,
        server: usize,
        joined: bool,
    },
    /// `who` seeded a fresh network: no live member of its old one remained.
    Reseeded(usize),
}

impl World {
    /// A world with no nodes yet, whose network RNG starts from `network_seed`.
    fn empty(network_seed: NetworkSeed) -> Self {
        World {
            nodes: Vec::new(),
            emissions: EmissionLog::default(),
            next_seq: 0,
            protected: BTreeMap::new(),
            rng: network_seed.rng(),
            networks: BTreeSet::new(),
            path: Vec::new(),
            redacted: BTreeMap::new(),
            heal_start: None,
        }
    }

    /// Seed a fresh network for the node whose storage `bookmark` opens,
    /// drawing its identifier from the world's RNG and asserting the
    /// identifier is new to this world.
    ///
    /// A pristine seed reads its record at attachment, so attaching fails on
    /// a scheduled read fault. Each failure spends its fault, and this retries
    /// attaching the same storage until a read succeeds; a finite schedule
    /// bounds the retries. The retry goes through `retry_bookmark`, which
    /// keeps the same replica, rather than seeding again, which would draw
    /// another network from the world's RNG. So each seed takes one draw, and
    /// the network identifiers stay deterministic.
    fn seed_network(
        &mut self,
        bookmark: impl Fn() -> FlakyInMemoryBookmark,
    ) -> Peer<Msg, FlakyInMemoryBookmark> {
        let mut attached = block_on(
            Peer::<Msg>::builder()
                .dangerously_override_rng(&mut self.rng)
                .sync_memory_budget(0)
                .bookmark(bookmark())
                .seed(),
        );
        let peer = loop {
            match attached {
                Ok(peer) => break peer,
                Err(unbookmarked) => {
                    // Only a scheduled read fault, which this attempt spent,
                    // may fail the attachment; any other failure would recur
                    // on every retry.
                    assert!(
                        matches!(unbookmarked.error, BookmarkIo::Io(_)),
                        "a seed's attachment failed on something other than a scheduled read fault: {:?}",
                        unbookmarked.error,
                    );
                    attached = block_on(unbookmarked.retry_bookmark(bookmark()));
                }
            }
        };
        assert!(
            self.networks.insert(peer.network()),
            "the network RNG handed out {:?} twice: two networks would share an identifier",
            peer.network(),
        );
        peer
    }

    /// Build `n` nodes, each seeding its own network, with identifiers from
    /// `network_seed`'s stream.
    fn seed(
        n: usize,
        read_faults: Vec<Vec<bool>>,
        write_faults: Vec<Vec<bool>>,
        network_seed: NetworkSeed,
    ) -> Self {
        let mut world = World::empty(network_seed);
        for label in 0..n {
            let store = Arc::new(Mutex::new(None));
            let faults = Arc::new(Mutex::new(FaultFeed::new(
                read_faults[label].clone(),
                write_faults[label].clone(),
            )));
            let bookmark = || FlakyInMemoryBookmark::new(store.clone(), faults.clone(), label);
            let peer = world.seed_network(bookmark);
            let network = peer.network();
            world.nodes.push(Node {
                state: NodeState::Live(Box::new(peer)),
                store,
                faults,
                network,
                pending: Vec::new(),
                pending_redactions: Vec::new(),
                label,
            });
        }
        world
    }

    /// Build `n` nodes that all share *one* network: node 0 seeds it, and nodes
    /// `1..n` join into it over clean wires.
    ///
    /// Every bookmark is reliable (an empty fault schedule never fails), the
    /// precondition the leakage property rests on.
    ///
    /// Unlike [`seed`](World::seed), which starts the fleet fragmented into
    /// per-peer networks and lets [`heal`](World::heal) force-collapse them, a
    /// single shared seed means the id-space is partitioned *once* and then
    /// only moves between peers by donation and reclaim. That is what makes
    /// coverage (`fold` of all live and checkpointed regions equals
    /// [`Party::seed`]) meaningful: a region a recovery drops shows up as a
    /// genuine gap rather than being re-created by a fresh fork.
    fn single_network(n: usize, network_seed: NetworkSeed) -> Self {
        assert!(n >= 1, "a fleet needs at least one node");
        let reliable = || Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));

        let mut world = World::empty(network_seed);
        let store = Arc::new(Mutex::new(None));
        let faults = reliable();
        let bookmark = || FlakyInMemoryBookmark::new(store.clone(), faults.clone(), 0);
        let peer = world.seed_network(bookmark);
        let network = peer.network();
        world.nodes.push(Node {
            state: NodeState::Live(Box::new(peer)),
            store,
            faults,
            network,
            pending: Vec::new(),
            pending_redactions: Vec::new(),
            label: 0,
        });
        // The rest start dormant in node 0's network; the joins below make
        // them live forks of its identity.
        world.nodes.extend((1..n).map(|label| Node {
            state: NodeState::Dormant,
            store: Arc::new(Mutex::new(None)),
            faults: reliable(),
            network,
            pending: Vec::new(),
            pending_redactions: Vec::new(),
            label,
        }));

        for who in 1..n {
            assert!(
                world.join_into(who, 0),
                "single-network setup: reliable join of node {who} into the seed must succeed",
            );
        }
        world
    }

    /// Number of participants, including dormant ones.
    fn n(&self) -> usize {
        self.nodes.len()
    }

    /// Whether live node `who` holds the message `seq`.
    fn holds(&self, who: usize, seq: u64) -> bool {
        self.nodes[who]
            .live()
            .is_some_and(|peer| peer.snapshot().iter().any(|(_, value)| *value == seq))
    }

    /// The version stamped on message `seq` at live node `who`.
    fn leaf_version(&self, who: usize, seq: u64) -> Version {
        self.nodes[who]
            .live()
            .expect("a live node")
            .snapshot()
            .iter()
            .find(|(_, value)| **value == seq)
            .map(|(version, _)| version.clone())
            .expect("the node holds the message")
    }

    /// Whether some peer *other than* `who` is live in `who`'s network: a peer
    /// `who` could reboot from.
    ///
    /// The leakage simulation refuses any crash that would leave this false, so
    /// a restarted party always has a live member to reclaim its identity from
    /// — the precondition that "every party which restarted eventually restores
    /// itself" demands.
    fn other_live_in_network(&self, who: usize) -> bool {
        let network = self.nodes[who].network;
        (0..self.n())
            .any(|k| k != who && self.nodes[k].is_live() && self.nodes[k].network == network)
    }

    /// The ids of every message live at `who`, or none while dormant.
    fn live_ids(&self, who: usize) -> BTreeSet<u64> {
        self.nodes[who]
            .live()
            .map(|peer| peer.snapshot().iter().map(|(_, value)| *value).collect())
            .unwrap_or_default()
    }

    /// The ids of every message redacted in `network`.
    fn ledger(&self, network: Network) -> BTreeSet<u64> {
        self.redacted
            .get(&network)
            .map(|entries| entries.iter().map(|entry| entry.seq).collect())
            .unwrap_or_default()
    }

    /// After a session both sides completed, every message `expected` (what the
    /// sides held before it, less the network's ledger) is live at each of
    /// `sides`.
    ///
    /// The recycle check by consequence at session granularity: a reclaimed
    /// region's re-issued versions make the causal sieve delete the message
    /// they collide with at whichever session first meets them, which may be
    /// long before the heal. Sound because a correct bookmark's frontier
    /// dominates a durable emission only by having merged it or a redacter's
    /// frontier, so the ledger's entries are the only legitimate losses.
    /// Complete because the session contract commits whole or not at all: on
    /// `Err` the replica's content is unchanged, and the exceptions
    /// (`Epilogue`, and a `Bookmark` error after absorbing a retiree) commit
    /// the session whole, so a destruction cannot hide inside an unchecked
    /// failed session; `expected` is recomputed from live content before every
    /// session, so a partial commit could never have produced a false positive
    /// either way.
    fn assert_session_preserved(
        &self,
        step: &str,
        network: Network,
        expected: &BTreeSet<u64>,
        sides: &[usize],
    ) {
        for &k in sides {
            let held = self.live_ids(k);
            let destroyed: Vec<u64> = expected.difference(&held).copied().collect();
            assert!(
                destroyed.is_empty(),
                "messages {destroyed:?} were live in network {network:?} before {step} and never \
                 redacted there, but node {k} does not hold them after it: a rebooted peer \
                 re-issued versions below a frontier the fleet durably held, and the causal \
                 sieve read them as deletions",
            );
        }
    }

    /// Whether `who`'s bookmark still has an injected failure scheduled.
    fn bookmark_may_fail(&self, who: usize) -> bool {
        self.nodes[who].faults.lock().unwrap().may_fail()
    }

    /// Whether a session between `a` and `b` can fail for a reason other than a
    /// crate bug or a network mismatch: a wire cut scheduled on either side, or
    /// a bookmark fault still queued on either side's feed.
    ///
    /// Decided before the session, since the session consumes the schedule.
    fn session_may_fail(&self, a: usize, b: usize, fault_a: FaultPlan, fault_b: FaultPlan) -> bool {
        fault_a != FaultPlan::NONE
            || fault_b != FaultPlan::NONE
            || self.bookmark_may_fail(a)
            || self.bookmark_may_fail(b)
    }

    /// Emit a fresh unique message from `who`, capturing its full causal
    /// coordinate and holding it *pending* until it is persisted or propagated.
    fn send(&mut self, who: usize) {
        self.revive(who);
        let id = self.next_seq;
        self.next_seq += 1;
        let Some(peer) = self.nodes[who].live() else {
            return;
        };
        let network = peer.network();
        peer.send(id).unwrap(); // one commit per send
        // Read back the leaf's version. Nothing else runs between the commit
        // and here (every session is its own single-threaded `block_on`), so
        // the lookup is race-free and the just-sent unique id is present
        // exactly once.
        let snapshot = peer.snapshot();
        let mut version = None;
        for (leaf_version, value) in snapshot.iter() {
            if *value == id {
                version = Some(leaf_version.clone());
                break;
            }
        }
        let version = version.expect("a just-sent message is live on its sender");
        let own = (snapshot.latest() / &peer.dangerously_alias_party()).to_version();
        self.nodes[who].pending.push(Emission {
            network,
            seq: id,
            own,
            version,
        });
    }

    /// Redact one of `who`'s live messages, indexed mod the live count, and
    /// hold it pending until another peer learns of it.
    ///
    /// Adversarial pressure on the version order (a clock advance with no
    /// tracked emission), and the one legitimate way a message leaves the
    /// fleet.
    fn redact(&mut self, who: usize, which: usize) {
        self.revive(who);
        let Some(peer) = self.nodes[who].live() else {
            return;
        };
        let network = peer.network();
        let snapshot = peer.snapshot();
        let leaves: Vec<(Version, u64)> = snapshot
            .iter()
            .map(|(version, value)| (version.clone(), *value))
            .collect();
        if leaves.is_empty() {
            return;
        }
        let (version, seq) = leaves[which % leaves.len()].clone();
        peer.redact(&version);
        let frontier = peer.snapshot().latest().clone();
        let own = (&frontier / &peer.dangerously_alias_party()).to_version();
        self.nodes[who].pending_redactions.push(Redacted {
            network,
            seq,
            version,
            own,
            frontier,
        });
    }

    /// Promote every pending emission of `who` that has become **known to the
    /// network** into the checked [`EmissionLog`], leaving the rest pending.
    /// Called after any session, the only thing that secures an identity.
    ///
    /// An emission is known once *either*:
    ///
    /// - `who`'s own store persists a frontier that dominates it (it will
    ///   survive `who`'s crash), *or*
    /// - some *other* live peer in its network holds a frontier that dominates
    ///   it (the message reached that peer, which now knows the version — even
    ///   if `who` never persisted it).
    ///
    /// Either way the network can no longer forget the version, so reusing it
    /// would be a recycle. Only an emission that is *neither* persisted *nor*
    /// propagated remains pending, erasable by a crash with no recycle.
    ///
    /// A pending redaction is promoted to the network's ledger by the second
    /// route only: a persisted frontier carries no deletion to anyone, so only
    /// propagation makes a redaction one the fleet has learned of.
    fn secure(&mut self, who: usize) {
        let record = persisted_record(&self.nodes[who].store);
        for (network, clocks) in &record {
            let own: Version = clocks
                .iter()
                .map(|clock| clock.own_version().to_version())
                .sum();
            *self.protected.entry(*network).or_default() |= &own;
        }
        // Every other live peer's `(network, frontier)`: a peer knows `who`'s
        // emission iff its frontier in the same network dominates it.
        let observers: Vec<(Network, Version)> = (0..self.n())
            .filter(|&k| k != who)
            .filter_map(|k| {
                self.nodes[k]
                    .live()
                    .map(|peer| (peer.network(), peer.snapshot().latest().clone()))
            })
            .collect();

        let pending = std::mem::take(&mut self.nodes[who].pending);
        let mut still_pending = Vec::new();
        for emission in pending {
            let persisted = store_covers(&record, &emission);
            let propagated = observers.iter().any(|(network, frontier)| {
                *network == emission.network && emission.version <= *frontier
            });
            if persisted || propagated {
                *self.protected.entry(emission.network).or_default() |= &emission.own;
                self.emissions.promote(emission);
            } else {
                still_pending.push(emission);
            }
        }
        self.nodes[who].pending = still_pending;

        let pending_redactions = std::mem::take(&mut self.nodes[who].pending_redactions);
        let mut still_pending = Vec::new();
        for redaction in pending_redactions {
            let propagated = observers.iter().any(|(network, frontier)| {
                *network == redaction.network && redaction.frontier <= *frontier
            });
            if propagated {
                *self.protected.entry(redaction.network).or_default() |= &redaction.own;
                self.redacted
                    .entry(redaction.network)
                    .or_default()
                    .push(redaction);
            } else {
                still_pending.push(redaction);
            }
        }
        self.nodes[who].pending_redactions = still_pending;
    }

    /// Secure what is now known to the network, then discard the rest.
    ///
    /// `who`'s in-memory state is about to vanish (a crash or a rejoin), so any
    /// emission that was neither persisted nor seen by another peer is lost —
    /// never known to the network, and so no later reuse of its version is a
    /// recycle.
    fn secure_and_lose(&mut self, who: usize) {
        self.secure(who);
        self.nodes[who].pending.clear();
        self.nodes[who].pending_redactions.clear();
    }

    /// Drop `who`'s in-memory state, keeping its durable store and schedule: a
    /// transient crash. The next operation that targets it revives it.
    fn crash(&mut self, who: usize) {
        self.secure_and_lose(who);
        self.nodes[who].state = NodeState::Dormant;
    }

    /// Run one gossip session between `a` and `b` over a wire faulted per
    /// `fault_a`/`fault_b`.
    ///
    /// A cross-network pair surfaces [`Mismatch::Network`] on at least one
    /// side; the loser of the `(min_ticks, network)` tie-break rejoins into the
    /// winner. Any other error is a disruption, admitted only when the step
    /// scheduled a fault or met a mismatch; a step that cannot fail must
    /// succeed on both sides, and a session both sides complete loses no
    /// unredacted message.
    fn gossip(&mut self, a: usize, b: usize, fault_a: FaultPlan, fault_b: FaultPlan) {
        if a == b {
            return;
        }
        self.revive(a);
        self.revive(b);
        let (Some(ra), Some(rb)) = (self.nodes[a].live(), self.nodes[b].live()) else {
            return;
        };
        let (ra, rb) = (ra.clone(), rb.clone());
        let may_fail = self.session_may_fail(a, b, fault_a, fault_b);
        let same_network = self.nodes[a].network == self.nodes[b].network;
        let network = self.nodes[a].network;
        let held_before: BTreeSet<u64> = &self.live_ids(a) | &self.live_ids(b);
        // Each side owns its faulted end inside its own `async move` block,
        // so when a wire fault kills one side its block completes and
        // `join!` drops the block, end included, surfacing EOF to the
        // counterparty. Ends declared outside the blocks would live until
        // both sides finished, deadlocking the survivor on a read that never
        // completes.
        let (out_a, out_b) = block_on(async {
            let (side_a, side_b) = rumors::testing::memory_connection(MEMORY_CAPACITY);
            tokio::join!(
                async move {
                    let end = fault::faulty(side_a, fault_a);
                    ra.gossip_once(end.read, end.write).await
                },
                async move {
                    let end = fault::faulty(side_b, fault_b);
                    rb.gossip_once(end.read, end.write).await
                },
            )
        });

        // The session ran each side's bookmark update before any mismatch, so
        // secure both: their pre-session emissions are now durable.
        self.secure(a);
        self.secure(b);

        let mismatched = matches!(out_a, Err(Error::Mismatch(Mismatch::Network(_))))
            || matches!(out_b, Err(Error::Mismatch(Mismatch::Network(_))));
        for (side, out) in [(a, &out_a), (b, &out_b)] {
            match out {
                Ok(_) => {}
                Err(Error::Mismatch(Mismatch::Network(_))) => assert!(
                    !same_network,
                    "gossip {a}<->{b}: node {side} reported a network mismatch inside one network",
                ),
                Err(error) => {
                    assert_not_codec_bug(&format!("gossip {a}<->{b}, node {side}"), error);
                    assert!(
                        may_fail || mismatched,
                        "gossip {a}<->{b}: node {side} failed on a clean wire over reliable \
                         bookmarks with no mismatch: {error:?}",
                    );
                }
            }
        }
        assert!(
            same_network || may_fail || mismatched,
            "gossip {a}<->{b}: a cross-network session on a clean wire must surface the mismatch",
        );
        assert!(
            same_network || out_a.is_err() || out_b.is_err(),
            "gossip {a}<->{b}: a cross-network session completed on both sides",
        );
        if same_network && out_a.is_ok() && out_b.is_ok() {
            let expected = &held_before - &self.ledger(network);
            self.assert_session_preserved(
                &format!("gossip {a}<->{b}"),
                network,
                &expected,
                &[a, b],
            );
        }
        if mismatched {
            self.resolve_mismatch(a, b);
        }
    }

    /// Rejoin the lesser of two mismatched live peers into the greater's
    /// network, by the documented metric: greater `(min_ticks, network)` wins.
    fn resolve_mismatch(&mut self, a: usize, b: usize) {
        let ta = self.tuple(a);
        let tb = self.tuple(b);
        let (Some(ta), Some(tb)) = (ta, tb) else {
            return;
        };
        let (winner, loser) = if ta >= tb { (a, b) } else { (b, a) };
        self.path.push(PathEvent::Mismatch { winner, loser });
        self.join_into(loser, winner);
    }

    /// This live peer's tie-break key: its frontier's minimum event count, then
    /// its network identifier. `None` while dormant.
    fn tuple(&self, who: usize) -> Option<(rumors::Count, Network)> {
        let peer = self.nodes[who].live()?;
        Some((peer.snapshot().latest().min_ticks(), peer.network()))
    }

    /// (Re)create `who` as a fresh replica in `server`'s network by joining
    /// from it over a clean wire.
    ///
    /// Reuses `who`'s durable store (so it reclaims any of its own identity the
    /// pulled frontier now dominates) and its still- active fault schedule.
    /// Returns whether `who` is live afterwards.
    ///
    /// The join's wire is clean so the fleet can make progress, but the
    /// bookmarks on both sides stay flaky: the server's donating
    /// `slice`/`write` and `who`'s eager identity persist can each fail, which
    /// is precisely the adversarial persistence path. On any failure `who` is
    /// left dormant for a later attempt. Over reliable bookmarks nothing can
    /// fail, and the step asserts that both sides succeed.
    fn join_into(&mut self, who: usize, server: usize) -> bool {
        let Some(serving) = self.nodes[server].live() else {
            return false;
        };
        let serving = serving.clone();
        let may_fail = self.bookmark_may_fail(who) || self.bookmark_may_fail(server);
        let network = self.nodes[server].network;
        let served: BTreeSet<u64> = self.live_ids(server);
        // The prior incarnation's memory is about to vanish: secure what its
        // store persisted, lose the rest.
        self.secure_and_lose(who);
        let bookmark = self.nodes[who].bookmark();
        // Drop any prior incarnation before creating the new one.
        self.nodes[who].state = NodeState::Dormant;

        let (join_out, serve_out) = block_on(async {
            let (joiner_side, serve_side) = rumors::testing::memory_connection(MEMORY_CAPACITY);
            // Each side owns its end inside its block so a failing one drops
            // it (see `gossip`).
            tokio::join!(
                async move {
                    let mut end = joiner_side;
                    let joined = Peer::<Msg>::builder()
                        .sync_memory_budget(0)
                        .bookmark(bookmark)
                        .join(&mut end.read, &mut end.write)
                        .await;
                    match joined {
                        // A joiner that received its whole party keeps it,
                        // whether or not its connection survived to confirm
                        // completion.
                        rumors::Join::Connected { peer, .. } => Ok(peer),
                        rumors::Join::Bounced { .. } => Err(JoinFailure::NoPeer),
                        rumors::Join::Failed { error, .. } => Err(JoinFailure::Join(error)),
                        rumors::Join::BookmarkFailed { unbookmarked, .. } => {
                            Err(JoinFailure::Load(unbookmarked.error))
                        }
                        rumors::Join::Unbookmarked { unbookmarked, .. } => {
                            Err(JoinFailure::Attach(unbookmarked.error))
                        }
                    }
                },
                async move {
                    let end = serve_side;
                    serving.gossip_once(end.read, end.write).await
                },
            )
        });

        // The wire is clean, so each side fails only through the bookmarks:
        // the server through its own donating persist, whose abort closes
        // the wire on the newcomer (a truncated hand-off), and the newcomer
        // through its bookmark load before the session, whose abort closes the
        // wire on the server before anything is donated, or through its own
        // eager attach persist after the session. Neither can fail over
        // reliable bookmarks.
        let step = format!("join of {who} from {server}");
        if let Err(error) = &serve_out {
            assert_not_codec_bug(&format!("{step}, serving side"), error);
            assert!(
                may_fail,
                "{step}: the serve failed on a clean wire over reliable bookmarks: {error:?}",
            );
        }
        let joined = match join_out {
            Ok(peer) => Some(peer),
            Err(JoinFailure::NoPeer) => {
                panic!("{step}: the server was gossiping, so the join cannot end without a peer")
            }
            Err(JoinFailure::Join(error)) => {
                assert_not_codec_bug(&format!("{step}, joining side"), &error);
                assert!(
                    may_fail,
                    "{step}: the join failed on a clean wire over reliable bookmarks: {error:?}",
                );
                None
            }
            Err(JoinFailure::Load(error)) => {
                assert!(
                    !matches!(error, BookmarkIo::Format(_)),
                    "{step}: the load rejected a bookmark file the crate wrote: {error:?}",
                );
                assert!(
                    may_fail,
                    "{step}: the bookmark load failed over a reliable bookmark: {error:?}",
                );
                None
            }
            Err(JoinFailure::Attach(error)) => {
                assert!(
                    !matches!(error, BookmarkIo::Format(_)),
                    "{step}: the attach rejected a bookmark file the crate wrote: {error:?}",
                );
                assert!(
                    may_fail,
                    "{step}: the attach persist failed over a reliable bookmark: {error:?}",
                );
                None
            }
        };

        self.path.push(PathEvent::Join {
            newcomer: who,
            server,
            joined: joined.is_some(),
        });
        match joined {
            Some(peer) => {
                self.nodes[who].network = peer.network();
                self.nodes[who].state = NodeState::Live(Box::new(peer));
                // The eager join persist secures `who`'s reclaimed identity;
                // the server's donating persist secures its emissions too.
                self.secure(who);
                self.secure(server);
                // A join copies the server's content whole.
                let expected = &served - &self.ledger(network);
                self.assert_session_preserved(&step, network, &expected, &[who]);
                true
            }
            None => false,
        }
    }

    /// Bring `who` back to life if it is dormant: rejoin its last network from
    /// a live member if one remains (reclaiming its stranded identity), else
    /// seed a brand-new network (the degenerate solo recovery).
    fn revive(&mut self, who: usize) {
        if self.nodes[who].is_live() {
            return;
        }
        let network = self.nodes[who].network;
        let server = (0..self.n())
            .find(|&k| k != who && self.nodes[k].is_live() && self.nodes[k].network == network);
        if let Some(server) = server
            && (self.join_into(who, server) || self.networks.len() == 1)
        {
            // A failed join in a single-network plan leaves this node
            // dormant for a later retry; it does not seed another network.
            return;
        }
        // No reachable member of its old network (or the rejoin's persistence
        // failed): start fresh. Its old network's identity is left stranded --
        // a harmless leak, never a corruption. The old incarnation's memory
        // vanishes, so secure what was persisted and lose the rest. A
        // single-network world never gets here: its crash guard keeps a live
        // member, and its reliable bookmarks cannot fail the rejoin.
        assert!(
            self.networks.len() > 1,
            "node {who} of a single-network world found no live member to reboot from",
        );
        self.secure_and_lose(who);
        self.path.push(PathEvent::Reseeded(who));
        let node = &self.nodes[who];
        let store = node.store.clone();
        let faults = node.faults.clone();
        let label = node.label;
        let peer =
            self.seed_network(|| FlakyInMemoryBookmark::new(store.clone(), faults.clone(), label));
        self.nodes[who].network = peer.network();
        self.nodes[who].state = NodeState::Live(Box::new(peer));
    }

    /// Retire `retiree` into `absorber`, donating its identity.
    ///
    /// Same-network only: a cross-network retire cannot be absorbed, so it is
    /// skipped. The retiree's durable store may later resurrect it
    /// -- exercising party reuse across a donation, where a failed `slice`
    /// would let the donated region live twice. Over reliable bookmarks the
    /// clean-wire retirement cannot fail: the absorber must succeed and the
    /// retiree must report `Retired`.
    fn retire(&mut self, retiree: usize, absorber: usize) {
        if retiree == absorber {
            return;
        }
        self.revive(retiree);
        self.revive(absorber);
        if self.nodes[retiree].network != self.nodes[absorber].network {
            return;
        }
        let Some(absorbing) = self.nodes[absorber].live() else {
            return;
        };
        let absorbing = absorbing.clone();
        let may_fail = self.session_may_fail(retiree, absorber, FaultPlan::NONE, FaultPlan::NONE);
        let network = self.nodes[absorber].network;
        let held_before: BTreeSet<u64> = &self.live_ids(retiree) | &self.live_ids(absorber);
        // Take the retiree's sole handle, so its retirement waits on no other handle.
        let NodeState::Live(retiring) =
            std::mem::replace(&mut self.nodes[retiree].state, NodeState::Dormant)
        else {
            return;
        };

        let (outcome, absorbed) = block_on(async {
            let (ret_side, abs_side) = rumors::testing::memory_connection(MEMORY_CAPACITY);
            // Each side owns its end inside its block so a failing one drops
            // it (see `gossip`). The retiree holds the sole handle to its set,
            // so its retirement waits on no other handle.
            tokio::join!(
                async move {
                    let end = ret_side;
                    retiring.retire(end.read, end.write).await
                },
                async move {
                    let end = abs_side;
                    absorbing.gossip_once(end.read, end.write).await
                },
            )
        });
        // Never swallow the absorber's result: a retirement's whole point is
        // the hand-off, and a silently dropped failed absorption is what hid
        // the codec leak this test was written to catch. The wire is clean,
        // so the absorber fails only by an injected bookmark fault
        // (`Error::Bookmark`) or by the retiree aborting on its own bookmark
        // fault and closing the wire (`HandOffTruncated`, or `UnexpectedEof`
        // elsewhere in the session); over reliable bookmarks it cannot fail.
        let step = format!("retire of {retiree} into {absorber}");
        if let Err(error) = &absorbed {
            assert_not_codec_bug(&format!("{step}, absorber"), error);
            assert!(
                may_fail,
                "{step}: the absorber failed on a clean wire over reliable bookmarks: {error:?}",
            );
        }
        if let Retire::Recovered { error, .. }
        | Retire::Retired {
            connection: Connection::Lost { error },
        } = &outcome
        {
            assert_not_codec_bug(&format!("{step}, retiree"), error);
        }
        assert!(
            may_fail
                || matches!(
                    outcome,
                    Retire::Retired {
                        connection: Connection::Reusable { .. }
                    }
                ),
            "{step}: a clean-wire retirement over reliable bookmarks must land as \
             `Retired`, not {outcome:?}",
        );

        let retired = matches!(
            outcome,
            Retire::Retired {
                connection: Connection::Reusable { .. }
            }
        ) && absorbed.is_ok();
        match outcome {
            // Donated: the retiree's memory is consumed, so secure what it
            // persisted and lose the rest.
            Retire::Retired { .. } => self.secure_and_lose(retiree),
            // Unchanged: hand the intact peer back to life; its persisted
            // emissions are durable, its unpersisted ones remain pending.
            Retire::Recovered { peer, .. } => {
                self.nodes[retiree].state = NodeState::Live(Box::new(peer));
                self.secure(retiree);
            }
            // The absorber gossips; only a retiring counterparty declines.
            Retire::Declined { .. } => {
                panic!("{step}: the absorber was gossiping, so the retirement cannot be declined")
            }
        }
        self.secure(absorber);
        if retired {
            // The retiree reconciled with the absorber before donating and
            // then vanished, so every redaction the absorber held pending
            // reached a peer that is no longer live to witness it: promote
            // them all, since `secure`'s observer rule cannot see them.
            let learned = std::mem::take(&mut self.nodes[absorber].pending_redactions);
            for redaction in learned {
                self.redacted
                    .entry(redaction.network)
                    .or_default()
                    .push(redaction);
            }
            let expected = &held_before - &self.ledger(network);
            self.assert_session_preserved(&step, network, &expected, &[absorber]);
        }
    }

    /// Drive the fleet to a single network and a content fixed point over clean
    /// wires with all bookmark faults disabled, so the final invariants are
    /// reachable. Mirrors `sim::quiesce`, plus the network-convergence step.
    fn heal(&mut self) {
        for node in &self.nodes {
            node.faults.lock().unwrap().disable();
        }
        for who in 0..self.n() {
            self.revive(who);
        }

        // Collapse onto one network: the peer with the greatest tie-break key
        // wins, and every other peer rejoins into it.
        let winner = (0..self.n())
            .max_by_key(|&k| self.tuple(k))
            .expect("a non-empty fleet");
        let winning_network = self.nodes[winner].network;
        // What the winning network holds as the heal begins: every message
        // live at any of its live members. The other networks' content is
        // discarded by the collapse below, so only the winner's is held to
        // survive.
        let live_at_start: BTreeSet<u64> = (0..self.n())
            .filter(|&k| self.nodes[k].network == winning_network)
            .filter_map(|k| self.nodes[k].live())
            .flat_map(|peer| {
                peer.snapshot()
                    .iter()
                    .map(|(_, value)| *value)
                    .collect::<Vec<_>>()
            })
            .collect();
        self.heal_start = Some((winning_network, live_at_start));
        for who in 0..self.n() {
            if who != winner && self.nodes[who].network != winning_network {
                assert!(
                    self.join_into(who, winner),
                    "fault-free heal join of node {who} into {winner} must succeed",
                );
            }
        }

        // Full-mesh gossip to a fixed point. All peers now share a network, so
        // no session mismatches; clean wires and disabled faults mean none fail.
        let rounds = MAX_HEAL_ROUNDS_PER_PEER * self.n();
        for _ in 0..rounds {
            let before = self.fingerprints();
            for a in 0..self.n() {
                for b in (a + 1)..self.n() {
                    self.clean_gossip(a, b);
                }
            }
            if self.fingerprints() == before {
                // Secure every emission the converged, fully-persisted fleet
                // now holds, so the final durable set is complete.
                for who in 0..self.n() {
                    self.secure(who);
                }
                return;
            }
        }
        panic!("fleet did not converge within {rounds} heal rounds");
    }

    /// One clean, fault-free gossip session between two live peers.
    fn clean_gossip(&mut self, a: usize, b: usize) {
        let (Some(ra), Some(rb)) = (self.nodes[a].live(), self.nodes[b].live()) else {
            return;
        };
        let (ra, rb) = (ra.clone(), rb.clone());
        let network = self.nodes[a].network;
        let held_before: BTreeSet<u64> = &self.live_ids(a) | &self.live_ids(b);
        let (out_a, out_b) = block_on(async {
            let (side_a, side_b) = rumors::testing::memory_connection(MEMORY_CAPACITY);
            tokio::join!(
                async move {
                    let end = side_a;
                    ra.gossip_once(end.read, end.write).await
                },
                async move {
                    let end = side_b;
                    rb.gossip_once(end.read, end.write).await
                },
            )
        });
        out_a.expect("clean heal gossip A");
        out_b.expect("clean heal gossip B");
        self.secure(a);
        self.secure(b);
        let expected = &held_before - &self.ledger(network);
        self.assert_session_preserved(
            &format!("heal gossip {a}<->{b}"),
            network,
            &expected,
            &[a, b],
        );
    }

    /// Each live peer's state, for fixed-point detection.
    fn fingerprints(&self) -> Vec<Option<Snapshot<u64>>> {
        (0..self.n())
            .map(|k| self.nodes[k].live().map(Peer::snapshot))
            .collect()
    }

    /// Live identities are exclusive, and their replicas know their durable
    /// writes.
    fn assert_ownership(&self) {
        let live: Vec<_> = self.nodes.iter().filter_map(Node::live).collect();
        for (index, peer) in live.iter().enumerate() {
            let party = peer.dangerously_alias_party();
            if let Some(required) = self.protected.get(&peer.network()) {
                assert!(
                    required / &party <= *peer.snapshot().latest(),
                    "a live identity was recovered ahead of its durable writes"
                );
            }
            for other in &live[index + 1..] {
                if peer.network() == other.network() {
                    assert!(
                        party.is_disjoint(&other.dangerously_alias_party()),
                        "two live peers own overlapping identities"
                    );
                }
            }
        }
    }

    /// Give every live peer one checkpoint taken after it has caught up and
    /// with no fork reserved: a local change, then a clean session to carry it.
    /// Run this after a heal, so that each checkpoint sees the converged
    /// frontier.
    fn settle(&mut self) {
        let live: Vec<usize> = (0..self.n()).filter(|&k| self.nodes[k].is_live()).collect();
        for &who in &live {
            self.send(who);
            if let Some(other) = live.iter().copied().find(|&k| k != who) {
                self.clean_gossip(who, other);
            }
        }
    }

    /// After a checkpoint taken once a peer has caught up, its bookmark records
    /// no identity other than the live party that its frontier has caught up
    /// with: reclaiming is total.
    ///
    /// Identities may legitimately remain when no live peer holds the writes
    /// they recorded: writes a checkpoint recorded before a session that then
    /// failed, or writes absorbed from a retiree and lost with the absorber's
    /// crash. Those regions are unreclaimable by design, never reused, and
    /// leave the record only through the size limit.
    fn assert_reclaimed(&self) {
        for node in &self.nodes {
            let Some(peer) = node.live() else { continue };
            let party = peer.dangerously_alias_party();
            let frontier = peer.snapshot().latest().clone();
            let record = persisted_record(&node.store);
            let Some(clocks) = record.get(&peer.network()) else {
                continue;
            };
            for clock in clocks {
                let caught_up = clock.own_version() <= frontier;
                assert!(
                    *clock.party() == party || !caught_up,
                    "node {} still records identity {:?}, which its frontier has caught up \
                     with: reclamation left a reclaimable identity behind",
                    node.label,
                    clock.party(),
                );
            }
        }
    }

    /// After a clean heal: every live peer holds identical content, their live
    /// parties are pairwise disjoint, and every unredacted message the winning
    /// network held at heal start is live at every peer.
    fn assert_healed(&self) {
        let live: Vec<usize> = (0..self.n()).filter(|&k| self.nodes[k].is_live()).collect();

        // Convergence.
        let mut reference: Option<Snapshot<u64>> = None;
        for &k in &live {
            let snapshot = self.nodes[k].live().unwrap().snapshot();
            match &reference {
                None => reference = Some(snapshot),
                Some(expected) => assert_eq!(
                    &snapshot, expected,
                    "node {k} diverged from the fleet after the heal",
                ),
            }
        }

        self.assert_ownership();

        self.assert_live_content_is_durable(&live);
        self.assert_durable_content_survived(&live);
    }

    /// Every message live in the winning network when the heal began, and never
    /// redacted there, is live at every peer after it.
    ///
    /// The heal-window half of the recycle check by consequence
    /// ([`assert_session_preserved`](World::assert_session_preserved) is the
    /// per-session half): a reclaimed region's re-issued versions compare
    /// `Greater` or incomparable to the message they destroy, so
    /// [`EmissionLog::promote`] cannot see the destruction and these checks
    /// can.
    fn assert_durable_content_survived(&self, live: &[usize]) {
        let (network, live_at_start) = self
            .heal_start
            .as_ref()
            .expect("assert_healed runs after a heal");
        let redacted: BTreeSet<u64> = self
            .redacted
            .get(network)
            .map(|entries| entries.iter().map(|entry| entry.seq).collect())
            .unwrap_or_default();
        for &k in live {
            let held: BTreeSet<u64> = self.nodes[k]
                .live()
                .unwrap()
                .snapshot()
                .iter()
                .map(|(_, value)| *value)
                .collect();
            let destroyed: Vec<u64> = live_at_start
                .iter()
                .filter(|seq| !redacted.contains(seq) && !held.contains(seq))
                .copied()
                .collect();
            assert!(
                destroyed.is_empty(),
                "messages {destroyed:?} were live in network {network:?} when the heal began \
                 and never redacted there, but node {k} does not hold them after it: a \
                 rebooted peer re-issued versions below a frontier the fleet durably held, \
                 and the causal sieve read them as deletions",
            );
        }
    }

    /// Verify the recycle assertion is not passing vacuously: after the
    /// fault-free heal, every surviving live message must have an exact durable
    /// emission witness.
    ///
    /// The witness must exist because the converged fleet has now persisted and
    /// propagated all surviving content.
    fn assert_live_content_is_durable(&self, live: &[usize]) {
        let mut live_leaves = 0;
        for &k in live {
            let peer = self.nodes[k].live().unwrap();
            let network = peer.network();
            let snapshot = peer.snapshot();
            for (leaf_version, value) in snapshot.iter() {
                live_leaves += 1;
                let seq = *value;
                assert!(
                    self.emissions.contains_exact(network, seq, leaf_version),
                    "live message #{seq} at version {leaf_version:?} in network {network:?} \
                     survived the heal without an exact durable emission witness",
                );
            }
        }

        if self.next_seq > 0 && live_leaves > 0 {
            assert!(
                self.emissions.len() > 0,
                "{live_leaves} live message leaves survived after {} sends, but the durable \
                 emission log is empty",
                self.next_seq,
            );
        }
    }

    /// After a clean heal of a single-network fleet: no id-region has leaked.
    ///
    /// Every region of the seed identity must be *accounted for* — held by a
    /// live peer, or checkpointed in some peer's bookmark store, where a
    /// crashed peer can still reclaim it. Folding all such regions out of
    /// [`Party::seed`] must leave nothing: a region held nowhere and recorded
    /// nowhere has been lost forever, the leak this property forbids.
    ///
    /// This is the dual of [`assert_healed`](World::assert_healed)'s live-party
    /// disjointness. Disjointness catches a region claimed *twice* (a recovery
    /// that re-owned a donated region the absorber still holds); coverage
    /// catches a region claimed *zero* times (a recovery that dropped a
    /// fragment). A correct retire/reboot leaves the donated region live in its
    /// absorber and every other fragment live or checkpointed, so both hold.
    ///
    /// Counting checkpointed-but-not-live regions is essential, not lenient: a
    /// reboot reclaims a stored region only once the live frontier dominates
    /// its recorded version, so a just-rebooted peer may legitimately hold a
    /// region only in its store, awaiting a later reclaim. That region is
    /// recoverable, hence not leaked.
    fn assert_no_leak(&self) {
        // A single-network fleet converges to one network; any live peer names
        // it. The heal guarantees at least one live peer.
        let network = (0..self.n())
            .find_map(|k| self.nodes[k].live().map(Peer::network))
            .expect("a healed fleet has at least one live peer");

        // Gather every region the fleet can still account for: each live peer's
        // party, plus every region any peer (live or dormant) has checkpointed
        // in this network.
        let mut held: Vec<Party> = Vec::new();
        for k in 0..self.n() {
            if let Some(live) = self.nodes[k].live() {
                held.push(live.dangerously_alias_party());
            }
            held.extend(store_parties(&self.nodes[k].store, network));
        }

        // Carve each accounted-for region out of the whole identity space. What
        // remains, if anything, is held and recorded nowhere: a leak. Regions
        // overlap freely here (a peer's own store records its live party), and
        // `without` carves an already-carved region to a harmless no-op.
        let mut remaining = Some(Party::seed());
        for region in &held {
            let Some(rest) = remaining.take() else { break };
            remaining = rest.without(region);
        }
        assert!(
            remaining.is_none(),
            "identity space leaked in network {network:?}: region {remaining:?} is held by no \
             live peer and checkpointed in no bookmark store",
        );
    }
}

// ---- plan and strategy ------------------------------------------------------

/// One step of a deterministic simulation, replayed in order.
#[derive(Debug, Clone)]
enum Step {
    /// Emit a fresh unique message from a node.
    Send(usize),
    /// Redact one of a node's live messages (index mod live count).
    Redact(usize, usize),
    /// Gossip between two distinct nodes, each side wire-faulted.
    Gossip(usize, usize, FaultPlan, FaultPlan),
    /// Crash a node: drop its memory, keep its durable store.
    Crash(usize),
    /// Retire one node into another.
    Retire(usize, usize),
}

/// A whole simulation: fleet size, the ordered steps, and per-node bookmark
/// read/write fault schedules.
#[derive(Debug, Clone)]
struct Plan {
    /// Number of participants, including those currently offline.
    n: usize,
    /// Operations to apply before the final reliable heal.
    steps: Vec<Step>,
    /// Per-participant failures indexed by bookmark load call.
    read_faults: Vec<Vec<bool>>,
    /// Per-participant failures indexed by bookmark store call.
    write_faults: Vec<Vec<bool>>,
    /// The seed of the world's network RNG, whose identifiers decide every
    /// tie-break between fresh peers.
    network_seed: NetworkSeed,
}

/// Sample sparse failures across a peer's storage calls, or disable failures.
///
/// Successful prefixes let a peer build up checkpoints before a failure. Sparse
/// positions shrink toward fewer, earlier faults without requiring every
/// intervening successful call to be an independent generated choice.
fn arb_fault_bits(faults: bool) -> BoxedStrategy<Vec<bool>> {
    if !faults {
        return Just(Vec::new()).boxed();
    }
    prop::collection::vec(0usize..128, 0..8)
        .prop_map(BTreeSet::from_iter)
        .prop_map(|failures| {
            let mut schedule = vec![false; failures.last().map_or(0, |last| last + 1)];
            for call in failures {
                schedule[call] = true;
            }
            schedule
        })
        .boxed()
}

/// One simulation step over a fleet of `n`. Gossip and retire pick a second,
/// distinct node by a `1..n` offset so the shrinker can never collapse a pair
/// onto one node.
fn arb_step(n: usize, faults: bool) -> BoxedStrategy<Step> {
    prop_oneof![
        3 => (0..n).prop_map(Step::Send),
        1 => (0..n, 0usize..8).prop_map(|(i, k)| Step::Redact(i, k)),
        4 => (0..n, 1..n, arb_fault(faults), arb_fault(faults))
            .prop_map(move |(i, off, fa, fb)| Step::Gossip(i, (i + off) % n, fa, fb)),
        1 => (0..n).prop_map(Step::Crash),
        1 => (0..n, 1..n).prop_map(move |(i, off)| Step::Retire(i, (i + off) % n)),
    ]
    .boxed()
}

/// A whole plan. The top-level `faults` boolean is the first thing proptest
/// shrinks: clearing it disables every wire and bookmark fault, so the
/// loss-free convergence path is exercised often and shrinks toward cleanly.
fn arb_plan() -> impl Strategy<Value = Plan> {
    (any::<bool>(), 2usize..=4).prop_flat_map(|(faults, n)| {
        (
            Just(n),
            prop::collection::vec(arb_step(n, faults), 0..40),
            prop::collection::vec(arb_fault_bits(faults), n),
            prop::collection::vec(arb_fault_bits(faults), n),
            network_seed(),
        )
            .prop_map(|(n, steps, read_faults, write_faults, network_seed)| Plan {
                n,
                steps,
                read_faults,
                write_faults,
                network_seed,
            })
    })
}

/// Execute a plan to its post-heal end state.
fn run_plan(plan: Plan) -> World {
    let mut world = World::seed(
        plan.n,
        plan.read_faults,
        plan.write_faults,
        plan.network_seed,
    );
    for step in plan.steps {
        match step {
            Step::Send(i) => world.send(i),
            Step::Redact(i, k) => world.redact(i, k),
            Step::Gossip(i, j, fa, fb) => world.gossip(i, j, fa, fb),
            Step::Crash(i) => world.crash(i),
            Step::Retire(i, j) => world.retire(i, j),
        }
        world.assert_ownership();
    }
    world.assert_ownership();
    world.heal();
    world.assert_ownership();
    world
}

// ---- the reliable-recovery (no-leakage) variant -----------------------------

/// One step over a fleet of `n` for the *reliable-recovery* simulation: every
/// wire is clean ([`FaultPlan::NONE`]) and every bookmark reliable, so the only
/// adversity is crash/restart and retirement.
///
/// Crash and retire weigh heavier than in [`arb_step`] because recovery — not
/// fault injection — is the property under test.
fn arb_reliable_step(n: usize) -> BoxedStrategy<Step> {
    prop_oneof![
        3 => (0..n).prop_map(Step::Send),
        1 => (0..n, 0usize..8).prop_map(|(i, k)| Step::Redact(i, k)),
        3 => (0..n, 1..n).prop_map(move |(i, off)| Step::Gossip(i, (i + off) % n, FaultPlan::NONE, FaultPlan::NONE)),
        2 => (0..n).prop_map(Step::Crash),
        2 => (0..n, 1..n).prop_map(move |(i, off)| Step::Retire(i, (i + off) % n)),
    ]
    .boxed()
}

/// A whole reliable-recovery plan. No fault schedules at all — the bookmarks
/// never fail and the wires never sever — so the only thing that ever removes a
/// peer is an explicit [`Step::Crash`] or [`Step::Retire`].
fn arb_reliable_plan() -> impl Strategy<Value = Plan> {
    (2usize..=4).prop_flat_map(|n| {
        (
            prop::collection::vec(arb_reliable_step(n), 0..40),
            network_seed(),
        )
            .prop_map(move |(steps, network_seed)| Plan {
                n,
                steps,
                read_faults: vec![Vec::new(); n],
                write_faults: vec![Vec::new(); n],
                network_seed,
            })
    })
}

/// Minimal library-level regression for the codec leak this suite found:
/// retiring into an absorber that has itself rebooted (reclaimed its identity
/// from a bookmark) must absorb cleanly.
///
/// The absorber is left holding the whole seed identity.
///
/// Both peers reclaiming once grew the retiree's donated party via
/// [`Party::join`](before::Party), which left stale bits in its `as_bytes`
/// encoding; the absorber's session then aborted decoding it (`before::codec`
/// `TrailingBits`) while the retiree reported [`Retire::Retired`], having
/// already shipped and sliced away its party — so the donated region was held
/// by no one: a leak. With the `join` normalization fixed, the absorption
/// lands.
///
/// No `World` harness, no faults, one network, empty content — raw library
/// calls — so it pins the fix at the library boundary. The trigger is **both**
/// peers having reclaimed: with only one side rebooted the absorption was
/// always clean.
#[test]
fn retire_into_rebooted_absorber_absorbs_cleanly() {
    let store_a = Arc::new(Mutex::new(None));
    let faults_a = Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
    let store_b = Arc::new(Mutex::new(None));
    let faults_b = Arc::new(Mutex::new(FaultFeed::new(Vec::new(), Vec::new())));
    let bm_a = || FlakyInMemoryBookmark::new(store_a.clone(), faults_a.clone(), 0);
    let bm_b = || FlakyInMemoryBookmark::new(store_b.clone(), faults_b.clone(), 1);

    block_on(async move {
        // A seeds, B joins from A. Then each reboots once, reclaiming its
        // region from its bookmark (drop = crash; rejoin = revive).
        let a = SCENARIO_NETWORK_SEED
            .builder::<Msg>()
            .sync_memory_budget(0)
            .bookmark(bm_a())
            .seed()
            .await
            .expect("a pristine seed attaches reliable storage");
        let b = join_from_async(&a, bm_b()).await;
        drop(a);
        let a = join_from_async(&b, bm_a()).await; // A reclaims
        drop(b);
        let b = join_from_async(&a, bm_b()).await; // B reclaims

        // Both parties are well-formed, disjoint, and tile the seed: a valid
        // single-network state.
        let pa = a.dangerously_alias_party();
        let pb = b.dangerously_alias_party();
        assert!(
            pa.is_disjoint(&pb),
            "A {pa:?} and B {pb:?} must be disjoint"
        );

        // B retires into A. A's gossip must absorb B's party so that A ends up
        // holding the whole seed identity.
        let (ret_side, abs_side) = rumors::testing::memory_connection(MEMORY_CAPACITY);
        let absorber = a.clone();
        let (retire_out, absorb_out) = tokio::join!(
            async move {
                let end = ret_side;
                b.retire(end.read, end.write).await
            },
            async move {
                let end = abs_side;
                absorber.gossip_once(end.read, end.write).await
            },
        );

        assert!(
            matches!(
                retire_out,
                Retire::Retired {
                    connection: Connection::Reusable { .. }
                }
            ),
            "the retiree should have retired",
        );
        absorb_out.expect("the absorber's gossip must not fail while taking a retirement");
        assert_eq!(
            a.dangerously_alias_party(),
            Party::seed(),
            "after absorbing the only other peer, A must hold the whole seed identity",
        );
    });
}

/// Join a fresh peer with bookmark `bm` from `server` over a clean in-memory
/// end, returning the joined peer's [`Peer`]. Diagnostic helper.
async fn join_from_async(
    server: &Peer<Msg, FlakyInMemoryBookmark>,
    bm: FlakyInMemoryBookmark,
) -> Peer<Msg, FlakyInMemoryBookmark> {
    let server = server.clone();
    let (joiner_side, serve_side) = rumors::testing::memory_connection(MEMORY_CAPACITY);
    let (join_out, serve_out) = tokio::join!(
        async move {
            let mut end = joiner_side;
            // Clean wires, reliable store: the bookmark load and the eager
            // persist of the reclaimed identity must succeed.
            match Peer::<Msg>::builder()
                .sync_memory_budget(0)
                .bookmark(bm)
                .join(&mut end.read, &mut end.write)
                .await
            {
                rumors::Join::Connected {
                    peer,
                    connection: rumors::Connection::Reusable { .. },
                } => peer,
                _ => panic!("got a bookmarked peer"),
            }
        },
        async move {
            let end = serve_side;
            server.gossip_once(end.read, end.write).await
        },
    );
    serve_out.expect("serve join");
    join_out
}

/// Execute a reliable-recovery plan to its post-heal end state.
///
/// The fleet shares one network from the start, and the only departure from
/// [`run_plan`] is the crash guard: a crash that would extinguish the network —
/// leaving no live member for the victim to later reboot from — is skipped, so
/// that the precondition "every party which restarted eventually restores
/// itself" holds by construction. (Retirement never extinguishes the network:
/// the absorber stays live.)
fn run_reliable_plan(plan: Plan) -> World {
    let mut world = World::single_network(plan.n, plan.network_seed);
    for step in plan.steps {
        match step {
            Step::Send(i) => world.send(i),
            Step::Redact(i, k) => world.redact(i, k),
            Step::Gossip(i, j, fa, fb) => world.gossip(i, j, fa, fb),
            Step::Crash(i) => {
                if world.nodes[i].is_live() && world.other_live_in_network(i) {
                    world.crash(i);
                }
            }
            Step::Retire(i, j) => world.retire(i, j),
        }
        world.assert_ownership();
    }
    world.assert_ownership();
    world.heal();
    world.assert_ownership();
    world
}

/// Negative control for the verifier itself: the log must reject the witness of
/// a recycled coordinate.
///
/// A mutant bookmark that handed out the same causal coordinate twice would
/// surface as two durable emissions in one network with equal versions.
#[test]
#[should_panic(expected = "recycled version identifier")]
fn negative_control_recycled_durable_emission_panics() {
    let log = EmissionLog::default();
    let network = SCENARIO_NETWORK_SEED
        .builder::<Msg>()
        .sync_memory_budget(0)
        .seed()
        .network();
    let mut version = Version::new();
    version.tick(&Party::seed());

    log.promote(Emission {
        network,
        seq: 0,
        own: version.clone(),
        version: version.clone(),
    });
    log.promote(Emission {
        network,
        seq: 1,
        own: version.clone(),
        version,
    });
}

/// Negative control for the session error classifier: each error the harness
/// deems an unconditional crate bug fails the step it is reported on, and an
/// injected disruption does not.
#[test]
fn negative_control_classifier_rejects_codec_bugs() {
    /// Whether the classifier rejects a synthetic outcome.
    fn fires(error: Error<FlakyInMemoryBookmark>) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_not_codec_bug("negative control", &error)
        }))
        .err()
        .and_then(|payload| payload.downcast::<String>().ok())
        .is_some_and(|message| message.contains("a protocol, codec, or bookmark-format bug"))
    }
    let (mut end, remote) = rumors::testing::memory_connection(rumors::testing::MEMORY_CAPACITY);
    drop(remote);
    let replica = SCENARIO_NETWORK_SEED.peer::<u64>();
    let failure =
        rumors::testing::run_to_quiescence(replica.gossip_once(&mut end.read, &mut end.write))
            .expect("a closed connection must not deadlock")
            .expect_err("a closed connection cannot complete a session");
    let Error::Transport(transport) = failure else {
        panic!("a closed connection must report a transport failure: {failure:?}");
    };
    let context = transport.context;
    for kind in [
        std::io::ErrorKind::InvalidData,
        std::io::ErrorKind::UnexpectedEof,
    ] {
        assert!(
            fires(Error::Protocol(ProtocolViolation {
                context,
                source: Box::new(std::io::Error::new(kind, "invalid complete record")),
            })),
            "a diagnostic I/O source cannot turn a violation into a transport cut"
        );
    }
    assert!(
        fires(Error::Bookmark(BookmarkIo::Format(
            rumors::error::FormatError::Truncated { len: 0 }
        ))),
        "an unconditional crate bug must fail the step"
    );
    for disruption in [
        Error::Transport(transport),
        Error::Bookmark(BookmarkIo::Io(FlakyError::injected_write())),
    ] {
        assert!(
            !fires(disruption),
            "an injected disruption must not fail the step"
        );
    }
}

/// A message made durable by propagation survives its emitter's crash, a rejoin
/// from a peer that never saw it, and the emitter's reclaim and later sends.
///
/// A sends `m` and gossips it to B; C sends three times without meeting `m`; A
/// crashes, revives from C (the lowest-index live member), gossips with C so
/// its bookmark update runs, and sends again. A bookmark that re-admits every
/// stored region on reboot has A' re-issue coordinates below `m`'s, compared
/// `Greater` to `m`'s version because A' carries C's ticks, and the heal's
/// sieve deletes `m` fleet-wide: the survival check catches that and the
/// version order cannot.
#[test]
fn reconstructed_reclaim_after_crash_keeps_durable_content() {
    let (a, b, c) = (2, 1, 0);
    let mut world = World::single_network(3, SCENARIO_NETWORK_SEED);
    world.send(a);
    world.gossip(a, b, FaultPlan::NONE, FaultPlan::NONE);
    let network = world.nodes[b].network;
    assert!(
        world
            .emissions
            .contains_exact(network, 0, &world.leaf_version(b, 0)),
        "m is durable: it propagated to B",
    );
    for _ in 0..3 {
        world.send(c);
    }
    world.crash(a);
    world.gossip(a, c, FaultPlan::NONE, FaultPlan::NONE);
    // The shape discriminates only if A' rebooted from a peer that never
    // saw m; a change to how `revive` picks its server would retire it.
    assert!(
        !world.holds(a, 0),
        "A' revived from a peer that never saw m"
    );
    for _ in 0..4 {
        world.send(a);
    }
    world.assert_ownership();
    world.heal();
    world.assert_ownership();
    world.assert_healed();
    for k in [a, b, c] {
        assert!(
            world.holds(k, 0),
            "the never-redacted durable message m must survive the heal at node {k}",
        );
    }
}

/// Known-bad artifact for the survival checks, against unmodified production
/// code: a stale bookmark record makes a correct `reclaim` destroy a durable
/// message, and the checks must catch it.
///
/// The shape of [`reconstructed_reclaim_after_crash_keeps_durable_content`]
/// with one change: A's store is snapshotted right after the fleet forms and
/// put back after A's crash, so A' reboots from a record that predates `m` (the
/// lost-write hazard the bookmark's own docs describe). C's frontier dominates
/// that stale record, so A''s first update reclaims A's old region, its sends
/// re-issue coordinates below `m`'s, and the next session with B sieves `m` out
/// of it. That session is the one the per-session check names, so the pin is on
/// that check alone: without it, `m` is live nowhere when the heal begins and
/// the heal-window check would pass.
#[test]
#[should_panic(expected = "before gossip 2<->1")]
fn known_bad_stale_record_destroys_durable_content() {
    let (a, b, c) = (2, 1, 0);
    let mut world = World::single_network(3, SCENARIO_NETWORK_SEED);
    let stale = world.nodes[a].store.lock().unwrap().clone();
    world.send(a);
    world.gossip(a, b, FaultPlan::NONE, FaultPlan::NONE);
    for _ in 0..3 {
        world.send(c);
    }
    world.crash(a);
    *world.nodes[a].store.lock().unwrap() = stale;
    world.gossip(a, c, FaultPlan::NONE, FaultPlan::NONE);
    assert!(
        !world.holds(a, 0),
        "A' revived from a peer that never saw m"
    );
    for _ in 0..4 {
        world.send(a);
    }
    world.gossip(a, b, FaultPlan::NONE, FaultPlan::NONE);
    world.assert_ownership();
    world.heal();
    world.assert_ownership();
    world.assert_healed();
}

/// Negative control for the survival check: a message that left the fleet fails
/// the check unless the ledger accounts for it.
///
/// One peer redacts a propagated message and the heal carries the redaction
/// everywhere; with the ledger emptied the same converged fleet fails the check
/// naming the message, which is what a destroyed message or an unrecorded
/// redaction looks like.
#[test]
fn negative_control_unledgered_loss_fails_the_survival_check() {
    let mut world = World::single_network(2, SCENARIO_NETWORK_SEED);
    world.send(0);
    world.gossip(0, 1, FaultPlan::NONE, FaultPlan::NONE);
    world.redact(0, 0);
    world.assert_ownership();
    world.heal();
    world.assert_ownership();
    world.assert_healed();
    assert!(
        !world.holds(0, 0) && !world.holds(1, 0),
        "the redaction reached every peer",
    );
    world.redacted.clear();
    let unledgered =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| world.assert_healed()));
    let message = unledgered
        .expect_err("with the ledger emptied, the redacted message reads as destroyed")
        .downcast::<String>()
        .expect("a formatted assertion message");
    assert!(
        message.contains("messages [0] were live"),
        "the survival check must name the missing message: {message}",
    );
}

proptest! {
    /// A failed checkpoint late in a peer's lifetime preserves earlier durable
    /// messages through restart and subsequent writes.
    #[test]
    fn late_checkpoint_failure_preserves_durable_messages(
        who in 0usize..2, successful_checkpoints in 8usize..24, network in network_seed(),
    ) {
        let mut world = World::single_network(2, network);
        let other = 1 - who;
        world.clean_gossip(0, 1);

        // Begin after setup so every success below is a checkpoint of a new
        // local write, and the failure lands at the chosen later checkpoint.
        let mut failures = vec![false; successful_checkpoints];
        failures.push(true);
        *world.nodes[who].faults.lock().unwrap() = FaultFeed::new(Vec::new(), failures);
        for _ in 0..successful_checkpoints {
            world.send(who);
            world.clean_gossip(who, other);
        }
        let durable = world.live_ids(other);
        let previous = world.nodes[who].store.lock().unwrap().clone();

        world.send(who);
        world.gossip(who, other, FaultPlan::NONE, FaultPlan::NONE);
        assert!(
            !world.nodes[who].faults.lock().unwrap().may_fail(),
            "the late checkpoint must reach the scheduled failure",
        );
        assert_eq!(*world.nodes[who].store.lock().unwrap(), previous);

        // The failed store leaves the old record. Recovery must account for
        // its earlier writes before issuing new versions in the same region.
        world.crash(who);
        world.heal();
        world.send(who);
        world.clean_gossip(who, other);
        world.assert_healed();
        for node in 0..world.n() {
            prop_assert!(durable.is_subset(&world.live_ids(node)),
                "node {} lost content checkpointed before the failure", node);
        }
    }

    /// Under arbitrary interleavings of sends, redactions, faulted gossip,
    /// crashes, and retirements, the identity bookmark never recycles a
    /// version identifier:
    ///
    /// 1. within every network, no durable message's version is ever dominated
    ///    by, equal to, or in the causal past of an earlier durable one's
    ///    (checked as the durable set grows in [`EmissionLog::promote`], a
    ///    message becoming durable once it is persisted or reaches another peer);
    /// 2. after a clean heal, all surviving peers converge to identical content
    ///    and their live parties are pairwise disjoint;
    /// 3. no session both sides complete loses a message either side held
    ///    and no one redacted, and every message the winning network held
    ///    when the heal began, and never redacted, survives at every peer:
    ///    the recycle checked by its consequence
    ///    ([`World::assert_session_preserved`] and
    ///    [`World::assert_durable_content_survived`]).
    ///
    /// The fleet starts fragmented into per-peer networks and converges by
    /// the `(min_ticks, network)` tie-break, with each peer's bookmark reads
    /// and writes failing on a shrinkable schedule.
    ///
    /// After the heal, one settling change per peer shows reclamation is
    /// total ([`World::assert_reclaimed`]).
    #[test]
    fn bookmarking_never_recycles_a_version(plan in arb_plan()) {
        let mut world = run_plan(plan);
        world.assert_healed();
        world.settle();
        world.assert_reclaimed();
    }
}

// Historical shrunk counterexamples for the property above, preserved as
// explicit constructions: their committed seeds regenerate gossip fault
// plans through the strategy's cut range, so a range change re-maps the
// offsets and the seed no longer replays the case it pinned. The seed
// files stay committed; these constructions carry the counterexamples.

/// Reconstructed counterexample: both peers crash around a send, then the
/// crashed-and-rebooted peer retires into the sender.
///
/// The bookmark must not recycle a version across the crash/retire pair, and
/// the heal must still converge. The path is pinned: each crash re-seeds its
/// node (neither has a live member to reboot from), the cross-network retire is
/// skipped, and the heal collapses node 1 into node 0, whose one send outranks
/// a fresh network.
#[test]
fn reconstructed_crash_pair_then_retire() {
    let world = run_plan(Plan {
        n: 2,
        steps: vec![
            Step::Crash(0),
            Step::Send(0),
            Step::Crash(1),
            Step::Retire(1, 0),
        ],
        read_faults: vec![vec![], vec![]],
        write_faults: vec![vec![], vec![]],
        network_seed: SCENARIO_NETWORK_SEED,
    });
    assert_eq!(
        world.path,
        vec![
            PathEvent::Reseeded(0),
            PathEvent::Reseeded(1),
            PathEvent::Join {
                newcomer: 1,
                server: 0,
                joined: true,
            },
        ],
        "the plan's path through revival and heal",
    );
    world.assert_healed();
}

/// The network seed of
/// [`reconstructed_cut_gossip_then_retire_under_bookmark_faults`].
///
/// Nodes 1 and 2 meet with equal event counts, so the greater network
/// identifier wins their mismatch. The identifiers derive from the seeded
/// secrets, and this seed gives node 1 the greater one, which the plan's path
/// requires.
const RECONSTRUCTED_NETWORK_SEED: NetworkSeed = NetworkSeed::new(2);

/// A cut gossip followed by failed retirement must preserve durable versions.
///
/// Both cut budgets limit traffic from node 1 to node 2: one at the writer, the
/// other at the reader. The session still detects the network mismatch, after
/// which node 2 joins node 1's network. Storage faults then prevent node 1 from
/// retiring. The final heal brings both into node 0's network, where its
/// earlier send must survive. The path assertion checks that the fixture
/// actually takes these steps.
#[test]
fn reconstructed_cut_gossip_then_retire_under_bookmark_faults() {
    let world = run_plan(Plan {
        n: 3,
        steps: vec![
            Step::Send(0),
            Step::Gossip(
                1,
                2,
                FaultPlan {
                    write_cut: Some(1324),
                    read_cut: None,
                    vanish: None,
                },
                FaultPlan {
                    write_cut: None,
                    read_cut: Some(134),
                    vanish: None,
                },
            ),
            Step::Retire(1, 2),
        ],
        read_faults: vec![
            vec![false, true, false, false, false, false],
            vec![false, true, false, true],
            vec![false],
        ],
        write_faults: vec![
            vec![],
            vec![false, false, false, true],
            vec![false, false, false, false, true, false],
        ],
        network_seed: RECONSTRUCTED_NETWORK_SEED,
    });
    assert_eq!(
        world.path,
        vec![
            PathEvent::Mismatch {
                winner: 1,
                loser: 2
            },
            PathEvent::Join {
                newcomer: 2,
                server: 1,
                joined: true,
            },
            PathEvent::Join {
                newcomer: 1,
                server: 0,
                joined: true,
            },
            PathEvent::Join {
                newcomer: 2,
                server: 0,
                joined: true,
            },
        ],
        "the plan's path through mismatch resolution, revival, and heal",
    );
    world.assert_healed();
}

proptest! {
    /// Under arbitrary crash/restart and retirement of a fleet that shares one
    /// network, bookmarking never leaks identity space:
    ///
    /// 1. **No region claimed twice.** After a clean heal, the live parties are
    ///    pairwise disjoint ([`World::assert_healed`]). A reboot that wrongly
    ///    re-owned a region it had donated — a retirement whose `slice` failed
    ///    to excise the donated party from the bookmark — would surface here as
    ///    the rebooted peer overlapping its absorber.
    /// 2. **No region claimed zero times.** Every region of the seed identity is
    ///    held by a live peer or checkpointed in some bookmark store
    ///    ([`World::assert_no_leak`]). A reboot that dropped a fragment it should
    ///    have reconstituted would surface here as a gap in the coverage of the
    ///    seed.
    ///
    /// Together these witness the retire-then-reboot contract: the donated
    /// region lives on in its absorber, and every fragment the donation did not
    /// excise reconstitutes the rebooted peer's remaining identity.
    ///
    /// Wires and bookmarks are *reliable*, so a party is never lost
    /// in transit nor a checkpoint lost in storage, and every crashed peer can
    /// always reboot from a surviving member.
    ///
    /// After the heal, one settling change per peer shows reclamation is
    /// total ([`World::assert_reclaimed`]): a stored identity is accounted
    /// for by [`World::assert_no_leak`], but only a reclaimed one is back in
    /// use.
    #[test]
    fn bookmarking_prevents_party_leakage(plan in arb_reliable_plan()) {
        let mut world = run_reliable_plan(plan);
        world.assert_healed();
        world.assert_no_leak();
        world.settle();
        world.assert_reclaimed();
    }
}
