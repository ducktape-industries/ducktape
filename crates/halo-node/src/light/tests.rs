use light::StateProof;

use super::*;

fn written(value: &[u8]) -> Found {
    Found::Written {
        value: value.to_vec(),
        proof: StateProof {
            location: 3,
            proof: Vec::new(),
        },
    }
}

#[test]
fn a_proven_write_is_found_whenever_its_close_was() {
    assert_eq!(
        step(Some(&written(b"row")), false),
        Step::Found(b"row".to_vec())
    );
    assert_eq!(
        step(Some(&written(b"row")), true),
        Step::Found(b"row".to_vec())
    );
}

#[test]
fn a_spent_page_goes_on_where_it_stopped() {
    assert_eq!(step(Some(&Found::Before(9)), true), Step::Page(9));
    assert_eq!(step(Some(&Found::Before(9)), false), Step::Page(9));
}

#[test]
fn a_close_before_the_height_that_holds_no_such_write_waits_for_the_next() {
    for found in [None, Some(Found::Absent), Some(Found::Unheld)] {
        assert_eq!(step(found.as_ref(), false), Step::Wait);
    }
}

#[test]
fn a_close_at_or_after_the_height_that_holds_no_such_write_misses_it() {
    for found in [None, Some(Found::Absent)] {
        assert_eq!(step(found.as_ref(), true), Step::Missing);
    }
}

#[test]
fn a_close_the_source_does_not_hold_waits_for_the_next_and_never_misses() {
    assert_eq!(step(Some(&Found::Unheld), true), Step::Wait);
}

#[test]
fn a_page_goes_on_under_a_newer_close_once_its_own_reached_the_height() {
    assert!(paged_on(None, 1173823, 0));
    assert!(paged_on(Some(1173759), 1173759, 1173800));
    assert!(paged_on(Some(1173759), 1173823, 1173759));
    assert!(!paged_on(Some(1173759), 1173823, 1173800));
}

#[test]
fn a_page_goes_on_only_when_it_goes_back() {
    assert!(goes_back(None, 40));
    assert!(goes_back(Some(40), 12));
    assert!(!goes_back(Some(40), 40));
    assert!(!goes_back(Some(40), 41));
}

#[test]
fn the_next_epoch_opens_after_the_trusted_one() {
    assert_eq!(opening(20293, 64), 20294 * 64);
    assert_eq!(opening(0, 64), 64);
    assert_eq!(opening(1298816 / 64, 64), 1298816 + 64);
}

fn trust(network: &str, epoch_length: u64, epoch: u64) -> Trust {
    Trust {
        network: network.to_owned(),
        epoch_length,
        epoch,
        validators: vec![vec![7; 32]],
    }
}

#[test]
fn a_later_kept_trust_of_the_same_network_outlives_the_configured_one() {
    let configured = trust("duckpond", 64, 5);
    let later = trust("duckpond", 64, 9);
    assert_eq!(kept_trust(configured.clone(), Some(later.clone())), later);
    for kept in [
        None,
        Some(trust("duckpond", 64, 5)),
        Some(trust("duckpond", 64, 4)),
        Some(trust("other", 64, 9)),
        Some(trust("duckpond", 32, 9)),
    ] {
        assert_eq!(kept_trust(configured.clone(), kept), configured);
    }
}

fn settings(sources: Vec<String>) -> LightSettings {
    LightSettings {
        network: "duckpond".to_owned(),
        epoch_length: 64,
        epoch: 5,
        validators: vec![hex::encode([7; 32])],
        sources,
    }
}

#[test]
fn a_moved_trust_is_kept_in_the_workspace_for_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(Vec::new()), &first).unwrap();
    assert_eq!(light.trusted().unwrap(), trust("duckpond", 64, 5));
    light.moved(trust("duckpond", 64, 9)).unwrap();
    light.moved(trust("duckpond", 64, 7)).unwrap();
    let restarted = LightNode::open(&workspace, &settings(Vec::new()), &first).unwrap();
    assert_eq!(restarted.trusted().unwrap(), trust("duckpond", 64, 9));
    assert!(dir.path().join("light.trust").is_file());
}

#[test]
fn a_light_node_reads_only_through_the_node_it_was_opened_with() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let more = vec!["http://127.0.0.1:10".to_owned()];
    let light = LightNode::open(&workspace, &settings(more), &first).unwrap();
    let bases: Vec<&str> = light.sources().iter().map(Client::base).collect();
    assert_eq!(bases, ["http://127.0.0.1:9"]);
    let unhexed = LightSettings {
        validators: vec!["75bg".to_owned()],
        ..settings(Vec::new())
    };
    assert!(LightNode::open(&workspace, &unhexed, &first).is_err());
}

#[test]
fn a_stamped_close_waits_for_the_next_block_and_an_opening_for_the_next_epoch() {
    let at = |block: u64| Accepted {
        epoch: 2,
        height: block - 1,
        block,
        roots: Vec::new(),
    };
    assert!(!stamped(&at(8), 4));
    assert_eq!(next_close(&at(8), 4, 9), 12);
    assert!(stamped(&at(10), 4));
    assert_eq!(next_close(&at(10), 4, 9), 10);
    assert_eq!(next_close(&at(10), 4, 11), 11);
}

#[tokio::test(start_paused = true)]
async fn heads_no_source_told_are_asked_again_after_a_links_idle_timeout_and_following_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(Vec::new()), &first).unwrap();
    let (asked, mut heard) = tokio::sync::watch::channel(Vec::new());
    let past = |_: u64| {
        asked.send_modify(|at| at.push(tokio::time::Instant::now()));
        let refused = asked.borrow().len() < 3;
        async move {
            match refused {
                true => Err("no source told its heads: HTTP error: 500".to_owned()),
                false => std::future::pending::<Result<u64, String>>().await,
            }
        }
    };
    tokio::select! {
        ended = light.following(past) => panic!("following ended: {ended:?}"),
        thrice = heard.wait_for(|at| at.len() == 3) => {
            let at = thrice.unwrap().clone();
            assert!(at[1] - at[0] >= halo::quic::IDLE);
            assert!(at[2] - at[1] >= halo::quic::IDLE);
        }
    }
}
