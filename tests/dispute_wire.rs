//! Check the sizing model's wire-cost estimate against complete sessions.
//!
//! Count every byte both endpoints write to their connection, divide by the
//! messages transferred, and subtract their encoded payload sizes. The
//! remainder includes hashes, versions, framing, and session setup, but no
//! underlying transport overhead. Seeded corpora make this reproducible.
//!
//! The smaller fixtures pin rounded-down means at several payload sizes. The
//! larger fixture checks the approximation after fixed and structural costs
//! have been spread across enough messages. These are measurements of
//! particular workloads, not a universal per-message cost: shared history, tree
//! shape, versions, and batching all affect how much metadata accompanies each
//! message.

use rumors_testkit::common;

use bytes::Bytes;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaChaRng;
use rumors::Peer;
use rumors::testing::{dispute_overhead_bytes, reference_wire_bytes};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::common::budget::BudgetChoice;
use rumors_testkit::common::seed::{NetworkSeed, network_seed};
use rumors_testkit::divided_proptest;

/// Shared history in the smaller calibration fixtures.
const COMMON: usize = 2_048;

/// New messages per side in the smaller calibration fixtures.
const DIVERGENT: usize = 8_192;

/// Messages a calibration session transfers: each side's new messages cross
/// once.
const TRANSFERRED: usize = 2 * DIVERGENT;

/// A byte-string payload that encodes to the 100-byte reference size.
const REFERENCE_PAYLOAD_LEN: usize = 98;

/// A byte-string payload that encodes to 64 bytes.
const MID_PAYLOAD_LEN: usize = 62;

/// CBOR's byte-string header width for lengths in `24..=255`: the major type
/// byte plus one length byte.
const CBOR_BSTR_HEADER_BYTES: usize = 2;

/// The reference record's encoded payload: [`REFERENCE_PAYLOAD_LEN`] bytes
/// behind CBOR's byte-string header.
const REFERENCE_ENCODED_PAYLOAD_BYTES: usize = CBOR_BSTR_HEADER_BYTES + REFERENCE_PAYLOAD_LEN;

/// A random `u64`'s CBOR encoding: the one-byte major-type header plus eight
/// value bytes (every seeded draw exceeds 2³², so the width is deterministic
/// for the minimal cell's corpus).
const U64_ENCODED_BYTES: usize = 9;

/// The small-record fixture's rounded mean falls two bytes below the estimate.
/// Smaller records amortize their shared frame headers over more messages.
const MINIMAL_CELL_RESIDUAL: usize = 2;

/// How far, in bytes per message, the large corpus's overhead may sit from the
/// reference fixture's estimate.
const TABLE_CORPUS_TOLERANCE: f64 = 4.0;

/// The network every pinned calibration fixture forks: a pinned mean holds for
/// one tree shape, and so for one network secret.
const CALIBRATION_NETWORK_SEED: NetworkSeed = NetworkSeed::new(0xd15b_0a1e_c0a5_0001);

/// The divisor of the case count of a property that builds a calibration
/// fixture: one case builds and gossips tens of thousands of messages, seconds
/// of work in a debug build, so the default count runs one case.
const CALIBRATION_FIXTURE_DIVISOR: u32 = 256;

/// Fork the network `network` names after shared history, then add distinct
/// messages on each side.
fn diverged<T>(
    network: NetworkSeed,
    common: usize,
    divergent: usize,
    budget: BudgetChoice,
    mut make: impl FnMut(&mut ChaChaRng) -> T,
) -> (Peer<T>, Peer<T>)
where
    T: Serialize + DeserializeOwned + Eq + Send + Sync + Clone + 'static,
{
    let left = budget.seed(network.builder());
    // Fixed, so the pinned byte counts are measured on the same corpus every
    // run.
    let mut rng = ChaChaRng::seed_from_u64(0x0b05_2026_d15b_073e);
    let mut send = |peer: &Peer<T>, n: usize, rng: &mut ChaChaRng| {
        peer.send_all((0..n).map(|_| make(rng))).unwrap();
    };
    send(&left, common, &mut rng);
    let right = common::wire::join_fork_with_budget(&left, budget);
    send(&left, divergent, &mut rng);
    send(&right, divergent, &mut rng);
    (left, right)
}

/// The end-to-end wire bytes of one session between `a` and `b`: every item,
/// control and frame alike, both directions, counted at the write side of each
/// end.
fn session_wire_bytes<T>(a: &Peer<T>, b: &Peer<T>) -> usize
where
    T: Serialize + DeserializeOwned + Eq + Send + Sync + 'static,
{
    let (a_to_b, b_to_a) = common::count::session_wire_bytes(a, b);
    a_to_b + b_to_a
}

/// The smaller fixture's mean bytes per differing message, rounded down, on the
/// network [`CALIBRATION_NETWORK_SEED`] names. Both directions contribute
/// writes; each new message crosses once.
fn implied_bytes_per_message<T>(make: impl FnMut(&mut ChaChaRng) -> T) -> usize
where
    T: Serialize + DeserializeOwned + Eq + Send + Sync + Clone + 'static,
{
    let (left, right) = diverged(
        CALIBRATION_NETWORK_SEED,
        COMMON,
        DIVERGENT,
        BudgetChoice::Serial,
        make,
    );
    let total = session_wire_bytes(&left, &right);
    assert_eq!(
        left.snapshot().hash(),
        right.snapshot().hash(),
        "the calibration session must actually converge",
    );
    assert_eq!(left.snapshot().len(), COMMON + 2 * DIVERGENT);
    eprintln!(
        "unrounded mean: {:.3} B/message",
        total as f64 / (2 * DIVERGENT) as f64
    );
    total / (2 * DIVERGENT)
}

/// The reference fixture's rounded mean equals the calibrated wire cost.
#[test]
fn dispute_wire_bytes_is_the_reference_record_cost() {
    let mut make = |rng: &mut ChaChaRng| {
        let mut payload = vec![0u8; REFERENCE_PAYLOAD_LEN];
        rng.fill_bytes(&mut payload);
        Bytes::from(payload)
    };
    let implied = implied_bytes_per_message::<Bytes>(&mut make);
    let constant = reference_wire_bytes();
    eprintln!(
        "reference-record cell: implied {implied} B/message at {REFERENCE_ENCODED_PAYLOAD_BYTES} B \
         encoded payload (constant {constant})",
    );
    assert_eq!(
        implied, constant,
        "reference wire-cost estimate {constant} differs from the measured mean {implied}",
    );
}

/// Tiny records' rounded mean stays two bytes below payload plus the estimate.
#[test]
fn minimal_records_cost_less_than_the_reference_estimate() {
    let implied = implied_bytes_per_message::<u64>(|rng| rng.next_u64());
    let expected = dispute_overhead_bytes() + U64_ENCODED_BYTES - MINIMAL_CELL_RESIDUAL;
    eprintln!("minimal-record cell: implied {implied} B/message (expected {expected})");
    assert_eq!(
        implied, expected,
        "small-record mean changed: measured {implied} B at \
         {U64_ENCODED_BYTES} B encoded payloads against the pinned {expected} B",
    );
}

/// At 64 encoded bytes, the fixture's rounded mean equals payload plus
/// overhead.
#[test]
fn mid_size_records_match_the_reference_estimate() {
    let mut make = |rng: &mut ChaChaRng| {
        let mut payload = vec![0u8; MID_PAYLOAD_LEN];
        rng.fill_bytes(&mut payload);
        Bytes::from(payload)
    };
    let implied = implied_bytes_per_message::<Bytes>(&mut make);
    let expected = dispute_overhead_bytes() + CBOR_BSTR_HEADER_BYTES + MID_PAYLOAD_LEN;
    eprintln!("mid-record cell: implied {implied} B/message (expected {expected})");
    assert_eq!(
        implied,
        expected,
        "mid-size mean changed: measured {implied} B at \
         {} B encoded payloads against the pinned {expected} B",
        CBOR_BSTR_HEADER_BYTES + MID_PAYLOAD_LEN,
    );
}

/// A large sample stays within four bytes of the table's overhead estimate.
///
/// At 75,000 messages per side, structural costs are sufficiently amortized for
/// this tolerance while the test remains affordable. The estimate comes from
/// the dispute-heavier reference fixture, whose listings, each entry carrying a
/// grandchild count, weigh more per message than this supply-dominated
/// corpus's, so this corpus measures somewhat below it. Like the pinned means,
/// the measurement holds for one tree shape, so the corpus forks the network
/// [`CALIBRATION_NETWORK_SEED`] names. Check the unrounded mean: truncation
/// would hide a material part of this error.
#[test]
fn table_corpus_has_similar_protocol_overhead() {
    let messages = 75_000;
    let (left, right) = diverged(
        CALIBRATION_NETWORK_SEED,
        0,
        messages,
        BudgetChoice::Default,
        |rng| {
            let mut payload = vec![0u8; REFERENCE_PAYLOAD_LEN];
            rng.fill_bytes(&mut payload);
            Bytes::from(payload)
        },
    );
    let total = session_wire_bytes(&left, &right);
    assert_eq!(left.snapshot().hash(), right.snapshot().hash());
    assert_eq!(left.snapshot().len(), 2 * messages);
    let overhead = total as f64 / (2 * messages) as f64 - REFERENCE_ENCODED_PAYLOAD_BYTES as f64;
    let estimate = dispute_overhead_bytes() as f64;
    eprintln!("table corpus: {overhead:.3} B/message overhead (estimate {estimate})");
    assert!(
        (overhead - estimate).abs() < TABLE_CORPUS_TOLERANCE,
        "table overhead estimate {estimate} differs from measured {overhead:.3}",
    );
}

divided_proptest! {
    #![divisor(CALIBRATION_FIXTURE_DIVISOR)]

    /// Even an already converged pair has nonzero session overhead.
    /// This confirms that the counter includes more than transferred payloads.
    ///
    /// The overhead also stays under two bytes per transferred message at
    /// calibration scale, so the pinned means above are dominated by
    /// per-message costs. A converged session exchanges only its two
    /// greetings, each listing the root's children: at this scale a full fan
    /// of 256 entries, each with a 32-byte digest, about 1.2 bytes per
    /// transferred message in all.
    ///
    /// The claim holds for every network seed.
    #[test]
    fn counting_connection_sees_a_converged_sessions_greeting(network in network_seed()) {
        let (left, right) = diverged(network, COMMON, DIVERGENT, BudgetChoice::Serial, |rng| {
            rng.next_u64()
        });
        // Converge first over an uncounted connection, then count a session that
        // disputes nothing.
        common::wire::wire_gossip(&left, &right);
        let total = session_wire_bytes(&left, &right);
        eprintln!("converged-session control: {total} B fixed overhead");
        assert!(
            total > 0,
            "a converged session still exchanges greetings: a zero count is a dead instrument",
        );
        assert!(
            total < 2 * TRANSFERRED,
            "converged-session overhead ({total} bytes) exceeds two bytes per transferred \
             message at calibration scale",
        );
    }
}
