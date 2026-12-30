use super::*;

fn key(seed: u64) -> PrivateKey {
    PrivateKey::from_seed(seed)
}

fn offer(sdp: &str) -> Open<Offer> {
    Open::of(&Offer {
        network: "home-1234abcd".into(),
        sdp: sdp.into(),
    })
}

#[test]
fn an_answer_counts_by_the_computer_that_gave_it_for_that_offer_alone() {
    let met = Met::signed(&key(1), &offer("offer"), "answer".into());
    let (home, other) = (key(1).public_key(), key(2).public_key());
    assert!(met.is_by(&home, &offer("offer")));
    assert!(!met.is_by(&other, &offer("offer")));
    assert!(!met.is_by(&home, &offer("another offer")));
    let changed = Met {
        answer: "another answer".into(),
        ..met.clone()
    };
    assert!(!changed.is_by(&home, &offer("offer")));
    let moved = Met {
        answer: "ranswer".into(),
        ..met.clone()
    };
    assert!(!moved.is_by(&home, &offer("offe")));
    let unsigned = Met {
        signature: Vec::new(),
        ..met
    };
    assert!(!unsigned.is_by(&home, &offer("offer")));
}

/// A page writes these bytes in JavaScript, so they stay as they are.
#[test]
fn an_offer_reads_as_a_page_writes_it() {
    let offered = Offered {
        scheme: Scheme::Ed25519,
        key: vec![7; 32],
        offer: offer("v=0"),
        signature: vec![9; 64],
    };
    let mut written = vec![0];
    written.extend([32, 0, 0, 0]);
    written.extend([7; 32]);
    written.extend([24, 0, 0, 0]);
    written.extend([13, 0, 0, 0]);
    written.extend(b"home-1234abcd");
    written.extend([3, 0, 0, 0]);
    written.extend(b"v=0");
    written.extend([64, 0, 0, 0]);
    written.extend([9; 64]);
    assert_eq!(abi::encode(&offered), written);
}
