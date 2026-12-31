//! The halo's own HTTP address as the base another process on its computer dials, what it answers at
//! /v1/listed and /v1/halo/stands, and the folders its halo-node.toml opens to confined runs.
use std::path::PathBuf;

use axum::extract::State;
use axum::http::StatusCode;

use abi::role::halo::Capability;

use crate::{
    HOSTS_NOTHING, Listing, Registration, TAKEN_OFF, accepted, answered_listed, answered_stands,
    opened, reachable_base,
};

#[test]
fn a_computer_whose_settings_name_any_grant_can_tell_its_counts_too_and_does_the_grants_parts() {
    let accepts = |named: &[&str]| {
        let named: Vec<String> = named.iter().map(|name| (*name).to_owned()).collect();
        accepted(Some(&named)).unwrap()
    };
    let written_before = accepts(&["submit", "http"]);
    let and_more = [
        Capability::Http,
        Capability::Submit,
        Capability::Upload,
        Capability::Counts,
    ];
    assert_eq!(written_before, and_more);
    assert_eq!(accepts(&["counts"]), [Capability::Counts]);
    assert_eq!(accepts(&[]), Vec::new());
    assert_eq!(accepted(None).unwrap(), Capability::BY_DEFAULT);
}

#[tokio::test]
async fn listed_names_a_listed_halo_and_says_why_one_that_stands_on_is_not_where_an_ending_run_says_it()
 {
    let registration = tokio::sync::watch::Sender::new(Registration::Unasked);
    let halo = node_client::wire::listed_as(&[7; 32]);
    let answer_of = |ends_once_off_the_list| {
        answered_listed(State(Listing {
            registration: registration.subscribe(),
            key: vec![7; 32],
            ends_once_off_the_list,
            hosts: true,
            lacks: tokio::sync::watch::Sender::new(None),
        }))
    };
    let answer = || answer_of(false);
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
    let ending = answer_of(true);
    tokio::pin!(ending);
    assert!(futures::poll!(&mut ending).is_pending());
}

#[tokio::test]
async fn a_run_that_is_over_answers_nobody_and_one_that_hosts_nothing_says_so() {
    let registration = tokio::sync::watch::Sender::new(Registration::Unasked);
    let listing = |hosts| {
        State(Listing {
            registration: registration.subscribe(),
            key: vec![7; 32],
            ends_once_off_the_list: true,
            hosts,
            lacks: tokio::sync::watch::Sender::new(Some(Vec::new())),
        })
    };
    let (hosts, hosts_nothing) = (listing(true), listing(false));
    let (listed, stands) = (answered_listed(hosts.clone()), answered_stands(hosts));
    tokio::pin!(listed, stands);
    assert!(futures::poll!(&mut listed).is_pending());
    assert!(futures::poll!(&mut stands).is_pending());
    drop(registration);
    assert!(futures::poll!(&mut listed).is_pending());
    assert!(futures::poll!(&mut stands).is_pending());
    let (status, why) = answered_listed(hosts_nothing.clone()).await;
    assert_eq!(
        (status, why.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, HOSTS_NOTHING)
    );
    let stands_nowhere = answered_stands(hosts_nothing).await;
    assert_eq!(stands_nowhere, (status, why.into_bytes()));
}

#[tokio::test]
async fn stands_waits_for_the_list_and_the_tried_computer_and_says_its_key_its_owner_and_its_lacks()
{
    let tried = tokio::sync::watch::Sender::new(None);
    let registration = tokio::sync::watch::Sender::new(Registration::Unasked);
    let answer = || {
        answered_stands(State(Listing {
            registration: registration.subscribe(),
            key: vec![7; 32],
            ends_once_off_the_list: false,
            hosts: true,
            lacks: tried.clone(),
        }))
    };
    let waiting = answer();
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    let lacks = vec![(
        "process".to_owned(),
        "bubblewrap is not installed".to_owned(),
    )];
    tried.send_replace(Some(lacks.clone()));
    assert!(futures::poll!(&mut waiting).is_pending());
    let stands = |owned| {
        abi::encode(&crate::HaloStands {
            key: vec![7; 32],
            owned,
            lacks: lacks.clone(),
        })
    };
    registration.send_replace(Registration::Asked);
    assert_eq!(waiting.await, (StatusCode::OK, stands(false)));
    registration.send_replace(Registration::Held);
    assert_eq!(answer().await, (StatusCode::OK, stands(true)));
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
