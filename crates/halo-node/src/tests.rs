//! The halo's own HTTP address as the base another process on its computer dials, what it answers at
//! /v1/listed, and the folders its halo-node.toml opens to confined runs.
use std::path::PathBuf;

use axum::extract::State;
use axum::http::StatusCode;

use crate::{Listing, Registration, TAKEN_OFF, answered_listed, opened, reachable_base};

#[tokio::test]
async fn listed_waits_until_the_halo_is_listed_and_names_it_or_says_why_it_is_not() {
    let registration = tokio::sync::watch::Sender::new(Registration::Unasked);
    let halo = node_client::wire::listed_as(&[7; 32]);
    let answer = || {
        answered_listed(State(Listing {
            registration: registration.subscribe(),
            halo: halo.clone(),
        }))
    };
    let waiting = answer();
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    for listed in [Registration::Asked, Registration::Held] {
        registration.send_replace(listed);
        assert_eq!(answer().await, (StatusCode::OK, halo.clone()));
    }
    assert_eq!(waiting.await, (StatusCode::OK, halo.clone()));
    registration.send_replace(Registration::TakenOff);
    let taken_off = (StatusCode::SERVICE_UNAVAILABLE, TAKEN_OFF.to_owned());
    assert_eq!(answer().await, taken_off);
}

#[test]
fn the_folders_a_halo_opens_to_confined_runs_are_the_absolute_paths_its_file_names() {
    let folder = "/private/var/folders/ab/cdef".to_owned();
    assert_eq!(opened(&[]).unwrap(), Vec::<PathBuf>::new());
    assert_eq!(
        opened(std::slice::from_ref(&folder)).unwrap(),
        [PathBuf::from(&folder)]
    );
    let refused = opened(&[folder, "Library/Caches".to_owned()]).unwrap_err();
    assert!(refused.to_string().contains("opens Library/Caches"));
}

#[test]
fn an_unspecified_bind_is_dialed_on_loopback_and_a_named_one_as_bound() {
    let base = |bound: &str| reachable_base(bound.parse().unwrap());
    assert_eq!(base("0.0.0.0:38879"), "http://127.0.0.1:38879");
    assert_eq!(base("127.0.0.1:38901"), "http://127.0.0.1:38901");
    assert_eq!(base("[::]:9180"), "http://[::1]:9180");
    assert_eq!(base("192.168.75.48:9180"), "http://192.168.75.48:9180");
}
