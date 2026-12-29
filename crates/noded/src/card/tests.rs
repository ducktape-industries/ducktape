use commonware_cryptography::Signer as _;
use commonware_runtime::{Runner as _, tokio as runtime};
use header_fixture::proved;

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
