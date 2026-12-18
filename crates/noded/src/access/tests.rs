use abi::role::halo::{Coordinator, Coordinators};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::reach::Pass;
use tokio::sync::watch;

use super::{after, answered, written};

fn listed(sequence: u64) -> Coordinators {
    Coordinators {
        sequence,
        list: vec![
            Coordinator {
                key: vec![7; 32],
                at: "coordinator.example:9100".into(),
            },
            Coordinator {
                key: vec![7; 31],
                at: "short.example:9100".into(),
            },
        ],
    }
}

#[test]
fn the_access_info_is_signed_by_the_node_and_carries_only_the_coordinators_an_app_can_dial() {
    let node = PrivateKey::from_seed(3);
    let pass = Pass::read(&written(&node, "pond", &listed(4))).unwrap();
    assert!(pass.signed.holds());
    assert_eq!(
        pass.signed.access.node.as_slice(),
        node.public_key().as_ref()
    );
    assert_eq!(pass.signed.access.chain, "pond");
    assert_eq!(pass.signed.access.sequence, 4);
    let dialable: Vec<_> = pass
        .signed
        .access
        .coordinators
        .iter()
        .map(|c| c.at.as_str())
        .collect();
    assert_eq!(dialable, ["coordinator.example:9100"]);
    assert_eq!(pass.invite, None);
}

#[test]
fn after_names_the_sequence_the_app_already_holds() {
    assert_eq!(after(None), None);
    assert_eq!(after(Some("after=9")), Some(9));
    assert_eq!(after(Some("x=1&after=12")), Some(12));
    assert_eq!(after(Some("after=nine")), None);
}

#[tokio::test]
async fn asked_after_a_sequence_it_answers_once_the_list_is_newer() {
    let node = PrivateKey::from_seed(5);
    let (held, _) = watch::channel(listed(2));
    let waiting = tokio::spawn({
        let (node, held) = (node.clone(), held.subscribe());
        async move { answered(&node, "pond", held, Some(2)).await }
    });
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished());
    held.send_replace(listed(3));
    let pass = Pass::read(&waiting.await.unwrap()).unwrap();
    assert_eq!(pass.signed.access.sequence, 3);
    let at_once = answered(&node, "pond", held.subscribe(), None).await;
    assert_eq!(Pass::read(&at_once).unwrap().signed.access.sequence, 3);
}
