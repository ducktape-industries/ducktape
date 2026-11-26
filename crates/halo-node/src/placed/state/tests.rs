use abi::role::HALO;
use abi::{Roles, Root};
use node_client::wire::Pushed;

use super::{Entries, ROLES, held, moved_at, roles_told};

fn roles(halo: &str) -> Roles {
    Roles::declared([(HALO, halo)]).unwrap()
}

fn block(height: u64, writes: Vec<(Vec<u8>, Option<Vec<u8>>)>) -> Pushed {
    Pushed::Block {
        height,
        root: Root([0; 32]),
        writes,
        answers: Vec::new(),
    }
}

#[test]
fn the_roles_are_told_by_the_seed_and_then_by_each_block_that_writes_them() {
    let mut seed: Entries = Vec::new();
    let page = Pushed::Seed {
        height: 3,
        entries: vec![(ROLES.to_vec(), abi::encode(&roles("halo")))],
    };
    assert_eq!(roles_told(page, &mut seed), Ok(None));
    let seeded = roles_told(Pushed::Seeded { height: 3 }, &mut seed);
    assert_eq!(seeded, Ok(Some(roles("halo"))));
    let moved = block(
        4,
        vec![(ROLES.to_vec(), Some(abi::encode(&roles("halo2"))))],
    );
    assert_eq!(roles_told(moved, &mut seed), Ok(Some(roles("halo2"))));
    let other = block(5, vec![(b"rolesX".to_vec(), Some(b"x".to_vec()))]);
    assert_eq!(
        roles_told(other, &mut seed),
        Ok(None),
        "only the roles key is the roles"
    );
}

#[test]
fn roles_that_do_not_read_end_the_follow_with_why() {
    let mut seed: Entries = Vec::new();
    let unreadable = block(6, vec![(ROLES.to_vec(), Some(vec![0xff]))]);
    let told = roles_told(unreadable, &mut seed);
    assert!(told.is_err_and(|why| why.starts_with("the network's roles do not read")));
}

#[test]
fn told_roles_are_held_unverified_or_once_a_close_proves_them_as_told() {
    let told = roles("halo2");
    assert!(held(&told, None));
    assert!(held(&told, Some(&Ok(roles("halo2")))));
    assert!(!held(&told, Some(&Ok(roles("halo")))));
    assert!(!held(&told, Some(&Err("no close".to_owned()))));
}

#[test]
fn placements_move_at_their_seed_and_at_each_block_that_writes_under_them_only() {
    assert_eq!(moved_at(&Pushed::Seeded { height: 7 }), Some(7));
    assert_eq!(moved_at(&block(8, vec![(b"p/k".to_vec(), None)])), Some(8));
    assert_eq!(moved_at(&block(9, Vec::new())), None);
}
