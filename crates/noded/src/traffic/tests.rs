use super::*;
use commonware_cryptography::Signer as _;

fn encoded_counts(value: &impl borsh::BorshSerialize, fields: &[u64]) {
    let expected: Vec<u8> = fields
        .iter()
        .flat_map(|field| field.to_le_bytes())
        .collect();
    assert_eq!(abi::encode(value), expected);
}

#[test]
fn cursor_validation_preserves_the_lane_and_key_and_refuses_invalid_key_bytes() {
    let key = commonware_cryptography::ed25519::PrivateKey::from_seed(7).public_key();
    let parsed = cursor(Some(HaloKey {
        lane: "lane".to_owned(),
        peer: key.as_ref().to_vec(),
    }))
    .unwrap()
    .unwrap();
    assert_eq!(parsed.lane, "lane");
    assert_eq!(parsed.peer, key);
    assert_eq!(cursor(None).unwrap(), None);
    let refusal = cursor(Some(HaloKey {
        lane: "lane".to_owned(),
        peer: Vec::new(),
    }))
    .unwrap_err();
    assert_eq!(refusal.reason, reason::INVALID_INPUT);
}

#[test]
fn halo_counter_wire_order_and_translation_are_explicit() {
    let counts = HaloCounts::from(halo::Traffic {
        bytes_received: 1,
        bytes_sent: 2,
        streams_opened: 3,
        streams_active: 4,
        datagrams_received: 5,
        datagrams_sent: 6,
        open_failures: 7,
        read_failures: 8,
        write_failures: 9,
        datagram_failures: 10,
        datagrams_dropped: 11,
    });
    encoded_counts(&counts, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
}

#[test]
fn blob_http_and_egress_counter_wire_order_and_translation_are_explicit() {
    encoded_counts(
        &TransferCounts::from(blob::service::TransferCounts {
            started: 1,
            in_flight: 2,
            completed: 3,
            unserved: 4,
            failed: 5,
            superseded: 6,
            cancelled: 7,
        }),
        &[1, 2, 3, 4, 5, 6, 7],
    );
    encoded_counts(
        &HttpCounts::from(crate::HttpTraffic {
            requests: 1,
            in_flight: 2,
            response_heads: 3,
            client_errors: 4,
            server_errors: 5,
            completed: 6,
            body_errors: 7,
            cancelled: 8,
        }),
        &[1, 2, 3, 4, 5, 6, 7, 8],
    );
    encoded_counts(
        &EgressCounts::from(crate::EgressTraffic {
            requests: 1,
            in_flight: 2,
            response_heads: 3,
            completed: 4,
            failed: 5,
            cancelled: 6,
            client_errors: 7,
            server_errors: 8,
            bytes_sent: 9,
            bytes_received: 10,
        }),
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
    );
}

#[test]
fn a_default_wire_request_is_totals_only_with_independent_empty_cursors() {
    let request = Ask::default();
    assert_eq!(abi::encode(&request), [0; 15]);
    assert_eq!(abi::decode::<Ask>(&abi::encode(&request)).unwrap(), request);
    let request = Ask {
        halo_after: Some(HaloKey {
            lane: "lane".to_owned(),
            peer: vec![1, 2],
        }),
        peer_after: Some(vec![3, 4]),
        egress_after: Some("service".to_owned()),
        halo_limit: 9,
        peer_limit: 10,
        egress_limit: 11,
    };
    assert_eq!(abi::decode::<Ask>(&abi::encode(&request)).unwrap(), request);
}
