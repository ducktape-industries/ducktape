use std::collections::HashMap;

use abi::role::halo::Class;

use super::*;

fn lane(name: &str, id: halo::LaneId, cap: Class, enabled: bool) -> halo::Lane {
    halo::Lane {
        name: name.into(),
        id,
        cap,
        enabled,
        pinned: false,
        since: 1,
    }
}

fn told(lanes: &[(&str, halo::LaneId)]) -> HashMap<String, halo::LaneId> {
    lanes
        .iter()
        .map(|(name, id)| ((*name).to_owned(), *id))
        .collect()
}

#[test]
fn the_chains_rows_are_served_while_the_relay_tells_the_same_enabled_lanes() {
    let chain = vec![
        lane("ducktape/blobs", 1, Class::Critical, true),
        lane("ducktape/halo", 2, Class::Member, true),
        lane("paused", 3, Class::Member, false),
    ];
    let relay = told(&[("ducktape/blobs", 1), ("ducktape/halo", 2)]);
    assert_eq!(serving(&relay, Some(chain.as_slice())), chain);
}

#[test]
fn a_chain_table_the_relay_disagrees_with_gives_way_to_the_relays_every_time() {
    let chain = vec![
        lane("ducktape/blobs", 1, Class::Critical, true),
        lane("ducktape/halo", 2, Class::Member, true),
    ];
    let relay = told(&[("ducktape/blobs", 1), ("ducktape/halo", 5)]);
    let first = serving(&relay, Some(chain.as_slice()));
    assert_eq!(first, lanes_of(&relay));
    assert_eq!(serving(&relay, Some(chain.as_slice())), first);
    assert_eq!(serving(&relay, Some(first.as_slice())), first);
}

#[test]
fn with_no_chain_table_the_relays_is_served() {
    let relay = told(&[("ducktape/halo", 2)]);
    assert_eq!(serving(&relay, None), lanes_of(&relay));
}
