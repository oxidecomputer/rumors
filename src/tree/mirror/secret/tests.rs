//! The join's secret item: its framing, its round trip, and the typed defect or
//! transport error each failure maps to.

use proptest::prelude::*;

use super::{ITEM_LEN, PREFIX_LEN, SecretDefect, decode, encode, receive, send};
use crate::{
    Error,
    counter::widen,
    error::{Phase, TransportOperation as Op},
    network::{NETWORK_BYTES, NetworkSecret},
    observe::SessionHandle,
    tags::NETWORK_SECRET_TAG,
    tree::mirror::cbor::{self, MAJOR_BSTR, MAJOR_TAG},
};

/// The secret the fixed-input tests send.
fn fixed_secret() -> NetworkSecret {
    NetworkSecret::from_bytes([0x5e; NETWORK_BYTES])
}

/// Unwrap the typed defect of a rejected item, which belongs to the
/// identity-transfer phase.
fn defect<T>(result: Result<T, Error>) -> SecretDefect {
    match result {
        Err(Error::Protocol(error)) => {
            assert_eq!(error.context.phase, Phase::IdentityTransfer);
            *error
                .source
                .downcast::<SecretDefect>()
                .expect("secret item diagnostic")
        }
        Ok(_) => panic!("a rejected item must not decode"),
        Err(other) => panic!("a rejected item is a protocol violation, got {other:?}"),
    }
}

proptest! {
    /// A secret sent is received whole through the wire path both sides run
    /// (`send`, then `receive`), and `send` writes exactly one CBOR item: the
    /// secret-item tag wrapping a byte string that holds the secret's bytes.
    ///
    /// The shared head reader parses the item, so the check of its framing does
    /// not depend on the writer that built it.
    #[test]
    fn a_secret_round_trips_as_one_tagged_byte_string(bytes in any::<[u8; NETWORK_BYTES]>()) {
        let secret = NetworkSecret::from_bytes(bytes);
        let mut wire = Vec::new();
        pollster::block_on(send(&secret, &mut wire, &SessionHandle::default()))
            .expect("writing to memory succeeds");

        let mut rest = wire.as_slice();
        let tag = cbor::read_head(&mut rest).expect("the item opens with a head");
        prop_assert_eq!((tag.major, tag.value), (MAJOR_TAG, NETWORK_SECRET_TAG));
        let string = cbor::read_head(&mut rest).expect("the tag wraps a head");
        prop_assert_eq!((string.major, string.value), (MAJOR_BSTR, widen(NETWORK_BYTES)));
        prop_assert_eq!(rest, &bytes[..]);

        let received = pollster::block_on(receive(
            &mut wire.as_slice(),
            secret.network(),
            &SessionHandle::default(),
        ))
        .expect("the item is received");
        prop_assert!(received == secret);
    }
}

/// An item whose opening has any one byte altered, by any nonzero difference,
/// is a malformed item.
#[test]
fn an_altered_opening_is_a_malformed_item() {
    let secret = fixed_secret();
    let item = encode(&secret);
    for at in 0..PREFIX_LEN {
        for difference in 1..=u8::MAX {
            let mut altered = *item;
            altered[at] ^= difference;
            let rejected = defect(decode(&altered, secret.network()));
            assert!(
                matches!(rejected, SecretDefect::Malformed),
                "byte {at} altered by {difference:#04x}: {rejected:?}"
            );
        }
    }
}

/// A provider that sends one network's secret while declaring another fails the
/// identifier check as `WrongNetwork`, naming both identifiers.
#[test]
fn a_secret_of_another_network_fails_the_identifier_check() {
    let sent = NetworkSecret::from_bytes([1; NETWORK_BYTES]);
    let declared = NetworkSecret::from_bytes([2; NETWORK_BYTES]).network();
    let SecretDefect::WrongNetwork {
        declared: named,
        received,
    } = defect(decode(&encode(&sent), declared))
    else {
        panic!("expected a wrong-network rejection");
    };
    assert_eq!(named, declared);
    assert_eq!(received, sent.network());
}

/// A stream that ends anywhere inside the item is a transport truncation of the
/// read in the identity-transfer phase, never a decode or a hang.
#[test]
fn a_truncated_item_is_a_transport_truncation() {
    let secret = fixed_secret();
    let item = encode(&secret);
    for cut in 0..ITEM_LEN {
        let result = pollster::block_on(receive(
            &mut &item[..cut],
            secret.network(),
            &SessionHandle::default(),
        ));
        assert!(
            matches!(result, Err(Error::Transport(ref error))
                if error.source.kind() == std::io::ErrorKind::UnexpectedEof
                    && error.operation == Op::Read
                    && error.context.phase == Phase::IdentityTransfer),
            "an item cut after {cut} bytes: {:?}",
            result.map(|_| ()),
        );
    }
}

/// A write that fails while the provider sends the item is a transport error of
/// the write in the identity-transfer phase, carrying the writer's error.
#[test]
fn a_failed_send_is_a_transport_write_error() {
    // The writer has room for all of the item but its last byte, so the write
    // fails partway through, with `WriteZero`.
    let mut room = [0u8; ITEM_LEN - 1];
    let result = pollster::block_on(send(
        &fixed_secret(),
        &mut std::io::Cursor::new(&mut room[..]),
        &SessionHandle::default(),
    ));
    assert!(
        matches!(result, Err(Error::Transport(ref error))
            if error.source.kind() == std::io::ErrorKind::WriteZero
                && error.operation == Op::Write
                && error.context.phase == Phase::IdentityTransfer),
        "{result:?}"
    );
}
