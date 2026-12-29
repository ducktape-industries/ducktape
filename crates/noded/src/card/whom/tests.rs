use std::sync::Arc;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;

const FIRST: u64 = 1;
const OTHER: u64 = 2;

fn key(of: u64) -> PublicKey {
    PrivateKey::from_seed(of).public_key()
}

fn listing(sequence: u64, of: &[u64]) -> Coordinators {
    let list = of.iter().map(|of| Coordinator {
        key: key(*of).as_ref().to_vec(),
        at: format!("203.0.113.{of}:9100"),
    });
    Coordinators {
        sequence,
        list: list.collect(),
    }
}

struct Node {
    introducers: Introducers,
    linked: Arc<Mutex<Vec<PublicKey>>>,
}

impl Node {
    fn starts(dir: &std::path::Path) -> Node {
        let linked = Arc::<Mutex<Vec<PublicKey>>>::default();
        let links = linked.clone();
        let follow = move |seats: Vec<Seat>| {
            *links.lock().unwrap() = seats.into_iter().map(|seat| seat.key).collect();
        };
        Node {
            introducers: Introducers::kept(Workspace::at(dir), follow),
            linked,
        }
    }

    fn lists(&self, sequence: u64, of: &[u64]) {
        self.introducers.lists(listing(sequence, of)).unwrap();
    }

    fn linked(&self) -> Vec<PublicKey> {
        self.linked.lock().unwrap().clone()
    }
}

#[test]
fn a_node_links_to_whom_its_network_lists_and_to_whom_it_told_until_that_one_forgot() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::starts(dir.path());
    assert!(!node.introducers.tells(&key(FIRST)), "it is not listed yet");
    node.lists(1, &[FIRST]);
    assert!(node.introducers.tells(&key(FIRST)));
    assert_eq!(node.linked(), [key(FIRST)]);

    let node = Node::starts(dir.path());
    node.lists(2, &[OTHER]);
    assert_eq!(node.linked(), [key(OTHER), key(FIRST)]);
    assert!(!node.introducers.tells(&key(FIRST)), "it is listed no more");
    node.introducers.forgotten_by(&key(FIRST));
    assert_eq!(node.linked(), [key(OTHER)]);
    assert_eq!(node.introducers.told(), Coordinators::default());

    let node = Node::starts(dir.path());
    node.lists(2, &[OTHER]);
    assert_eq!(node.linked(), [key(OTHER)]);
}

#[test]
fn whom_a_coordinator_that_forgot_leaves_linked_is_whom_the_network_lists_by_then() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::starts(dir.path());
    node.lists(1, &[FIRST]);
    node.introducers.tells(&key(FIRST));
    for round in 0..50 {
        let of = match round % 2 {
            0 => OTHER,
            _ => FIRST,
        };
        std::thread::scope(|both| {
            both.spawn(|| node.lists(round, &[of]));
            both.spawn(|| node.introducers.forgotten_by(&key(FIRST)));
        });
        assert_eq!(node.linked(), [key(of)]);
    }
}
