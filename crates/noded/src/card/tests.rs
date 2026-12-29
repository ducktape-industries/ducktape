use commonware_cryptography::Signer as _;
use commonware_runtime::{Runner as _, tokio as runtime};
use finding::testkit::{FIRST, SECOND, THIRD, card, founded_by, seated, step};
use finding::{GoesBy, Sought, Strange};
use header_fixture::{key, proved};

use super::*;
use crate::view::tests::{TIME, found_at};

#[test]
fn a_node_tells_from_its_state_how_its_network_began() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
    runtime::Runner::new(config).start(|context| async move {
        let context = node::Steady::new(context);
        let (node, _, key) = found_at(&context, &path).await;
        let descriptor = Descriptor {
            network: "net".into(),
            time: TIME,
            block_time_ms: 1_000,
        };
        let founding = began(&node, &descriptor).unwrap().unwrap();
        assert_eq!(founding.genesis(), node.host().genesis());
        let first = founding.first_seated().unwrap();
        assert_eq!(first.validators, [key.public_key().as_ref().to_vec()]);
        let another = Descriptor {
            time: TIME + 1,
            ..descriptor
        };
        assert_eq!(began(&node, &another).unwrap(), None);
    });
}

#[test]
fn a_device_that_knows_an_earlier_set_follows_the_changes_since_to_the_card() {
    let founding = founded_by(FIRST);
    let change = |epoch, set| {
        let header = step(epoch, set);
        Ok(Change { epoch, header })
    };
    for (set, read) in [(FIRST, 2), (SECOND, 2), (THIRD, 1)] {
        let set = seated(0, set).set();
        let mut asked_for = 0;
        let newest_first = [change(2, THIRD), change(1, SECOND)].into_iter();
        let since = Since::read(
            newest_first.inspect(|_| asked_for += 1),
            |change| Trust {
                epoch: change.epoch,
                validators: change.header.validators.clone(),
                ..seated(0, FIRST)
            },
            founding.first_seated(),
            set,
        );
        assert_eq!(asked_for, read);
        let found = since.unwrap().found(card(&founding, 3, THIRD, 1), &key(1));
        let genesis = founding.genesis();
        let opened = Sought::Known(GoesBy { genesis, set }).opened(&found);
        assert_eq!(opened.unwrap().seated.set(), seated(0, THIRD).set());
    }
}

#[test]
fn a_network_whose_first_block_names_no_computers_is_known_by_the_set_its_card_names() {
    let founding = Founding {
        beginning: None,
        ..founded_by(FIRST)
    };
    let opened = |set| {
        let found = Since::default().found(card(&founding, 1, FIRST, 1), &key(1));
        let genesis = founding.genesis();
        Sought::Known(GoesBy { genesis, set }).opened(&found)
    };
    assert!(opened(seated(0, FIRST).set()).is_ok());
    let another = opened(seated(0, SECOND).set());
    assert_eq!(another, Err(Strange::Unfollowed));
}

#[test]
fn a_request_names_the_set_it_knows_in_hex_or_none() {
    assert_eq!(since(None), Ok(None));
    assert_eq!(since(Some("zstd")), Ok(None));
    let named = format!("since={}", abi::hex(&[7; 16]));
    assert_eq!(since(Some(&named)), Ok(Some([7; 16])));
    for cut in ["since=", "since=07", "since=no digest"] {
        assert_eq!(since(Some(cut)).unwrap_err().reason, reason::INVALID_INPUT);
    }
}

#[test]
fn steps_past_what_one_ask_carries_wait_for_the_next() {
    let mut step = proved(header_fixture::Signed::by(1, &[1, 2, 3, 4])).header;
    step.block = vec![0; MOST_IN_ONE_ASK / 2];
    let told = in_one_ask(vec![step.clone(); 4]);
    assert_eq!(
        told.len(),
        1,
        "two and what is beside their blocks are past it"
    );
    step.block = vec![0; MOST_IN_ONE_ASK + 1];
    assert_eq!(in_one_ask(vec![step; 2]).len(), 1);
}
