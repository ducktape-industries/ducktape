use abi::role::crosspond::{Body, LONGEST_OP_PROOF, PROGRAM_ID, StateProof, max_packet};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;

const NAME: &str = "a-network-whose-name-runs-on-and-on";

fn packet(op: Vec<u8>) -> Packet {
    Packet {
        source: [1; 32],
        destination: [2; 32],
        seq: u64::MAX,
        from: u64::MAX,
        name: "chief".into(),
        body: Body::Op {
            via: None,
            port: "chat".into(),
            op,
        },
        sent: u64::MAX,
        deadline: None,
    }
}

fn packet_of(bytes: usize) -> Packet {
    let bare = abi::encode(&packet(Vec::new())).len();
    packet(vec![7; bytes - bare])
}

fn deliver_frame(name: &str, packet: Packet) -> Vec<u8> {
    let key = PrivateKey::from_seed(1);
    let deliver = Op::DeliverProven {
        from: [1; 32],
        epoch: u64::MAX,
        low: None,
        packets: vec![Proven {
            packet,
            proof: StateProof {
                location: u64::MAX,
                proof: vec![9; LONGEST_OP_PROOF],
            },
        }],
    };
    let anchor = host::Tip {
        height: u64::MAX,
        id: [3; 32],
    };
    let target = "p".repeat(PROGRAM_ID);
    let payload = abi::encode(&deliver);
    Frame::sign(&key, name.as_bytes(), anchor, None, &target, payload).encode()
}

fn row(validators: Vec<Vec<u8>>, closed: bool) -> Link {
    Link {
        name: "sealpond".into(),
        epoch_length: 64,
        trusted: 3,
        header: Some(3),
        next_in: 1,
        next_out: 1,
        refused: None,
        closed,
        validators,
    }
}

#[test]
fn a_deliver_with_no_low_of_one_packet_at_the_bound_with_the_longest_proof_fits_and_no_more() {
    let name = NAME.repeat(1 << 10);
    let bound = max_packet(&name);
    let packet = packet_of(bound);
    assert_eq!(abi::encode(&packet).len(), bound);
    assert!(Block::carries(&deliver_frame(&name, packet)));
    assert!(!Block::carries(&deliver_frame(&name, packet_of(bound + 1))));
    let short = max_packet("b");
    assert_eq!(short - bound, name.len() - 1);
    assert!(Block::carries(&deliver_frame("b", packet_of(short))));
    assert!(!Block::carries(&deliver_frame("b", packet_of(short + 1))));
}

#[test]
fn only_a_key_an_open_link_trusts_is_served() {
    let trusted = PrivateKey::from_seed(1).public_key().as_ref().to_vec();
    let other = PrivateKey::from_seed(2).public_key().as_ref().to_vec();
    let open = row(vec![trusted.clone()], false);
    assert!(admits(Some(&open), &trusted));
    assert!(!admits(Some(&open), &other));
    assert!(!admits(Some(&row(vec![trusted.clone()], true)), &trusted));
    assert!(!admits(None, &trusted));
}

#[test]
fn a_relay_lands_only_headers_deliveries_and_acks_from_its_own_network() {
    let link = [7; 32];
    let deliver = |from| Op::DeliverProven {
        from,
        epoch: 1,
        low: None,
        packets: Vec::new(),
    };
    let acked = |from| Op::Acked {
        from,
        acked: abi::role::crosspond::Acked {
            epoch: 1,
            header: None,
            acks: Vec::new(),
        },
    };
    assert!(landable(&deliver(link), &link));
    assert!(landable(&acked(link), &link));
    assert!(!landable(&deliver([8; 32]), &link));
    assert!(!landable(&acked([8; 32]), &link));
    let send = Op::Send {
        to: link,
        port: "chat".into(),
        op: vec![1],
        deadline: None,
    };
    assert!(!landable(&send, &link));
    assert!(!landable(&Op::Close { network: link }, &link));
}

#[test]
fn only_settled_receipts_at_or_past_what_the_peer_still_owes_are_acked() {
    let receipt = |seq, result: Option<Result<Vec<u8>, Refusal>>| Receipt { seq, result };
    let receipts = [
        receipt(1, Some(Ok(vec![]))),
        receipt(2, None),
        receipt(3, Some(Ok(vec![]))),
        receipt(4, Some(Err(Refusal::new(reason::UNAUTHORIZED, "no port")))),
    ];
    assert_eq!(fresh(&receipts, 0), vec![1, 3, 4]);
    assert_eq!(fresh(&receipts, 3), vec![3, 4]);
    assert_eq!(fresh(&receipts, 5), Vec::<u64>::new());
}

#[test]
fn a_linked_networks_trusted_validators_are_peered_at_its_configured_addresses() {
    let key = PrivateKey::from_seed(1).public_key();
    let peer = Peer {
        network: [7; 32],
        halo: Some("10.0.0.7:9100".into()),
        https: None,
    };
    let peers = BTreeMap::from([("sealpond".to_owned(), peer)]);
    let rows = BTreeMap::from([(
        "sealpond".to_owned(),
        row(vec![key.as_ref().to_vec(), vec![1, 2]], false),
    )]);
    let seated = seats(&peers, &rows);
    assert_eq!(seated.len(), 1);
    assert_eq!(seated[0].key, key);
    assert_eq!(seated[0].halo.as_deref(), Some("10.0.0.7:9100"));
    assert!(!seated[0].validator);
    let closed = BTreeMap::from([(
        "sealpond".to_owned(),
        row(vec![key.as_ref().to_vec()], true),
    )]);
    assert!(seats(&peers, &closed).is_empty());
}

#[tokio::test]
async fn asks_and_answers_read_back_as_written_and_an_oversized_one_is_refused() {
    let mut wire = Vec::new();
    write(&mut wire, &Ask::Outbound).await.unwrap();
    write(&mut wire, &Told::Outbound(vec![1, 2])).await.unwrap();
    let mut reading = wire.as_slice();
    assert_eq!(
        read::<_, Ask>(&mut reading).await.unwrap(),
        Some(Ask::Outbound)
    );
    assert_eq!(
        read::<_, Told>(&mut reading).await.unwrap(),
        Some(Told::Outbound(vec![1, 2]))
    );
    assert_eq!(read::<_, Ask>(&mut reading).await.unwrap(), None);
    let huge = u32::try_from(2 * BLOCK_BYTES + 1).unwrap().to_le_bytes();
    assert!(read::<_, Ask>(&mut huge.as_slice()).await.is_err());
}

#[test]
fn a_link_in_its_round_holds_back_only_itself_and_waits_out_its_next_height() {
    let (stalled, other) = ([1; 32], [2; 32]);
    let mut turns = Turns::default();
    assert!(turns.take(stalled, 5).is_some());
    assert!(turns.take(stalled, 6).is_none());
    let state = turns
        .take(other, 6)
        .expect("another link starts while one is in its round");
    turns.put(other, Owed { after: 64, ..state });
    assert!(turns.take(other, 63).is_none());
    assert!(turns.take(other, 64).is_some());
    turns.put(stalled, Owed::default());
    assert!(turns.take(stalled, 7).is_some());
}
