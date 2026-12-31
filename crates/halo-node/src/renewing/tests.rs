use axum::Router;
use axum::routing::get;
use ed25519_dalek::{Signer as _, SigningKey};
use finding::Registry;
use finding::testkit::{FIRST, computer, founded_by, signed};
use halo::introducer::today;
use node_home::adopted::moves::{Moves, Step};
use node_home::release::signed::RELEASE_NS;
use sha2::{Digest as _, Sha256};

use super::*;

const CARRIES: Carries = Carries {
    at_once: 1,
    bytes_each: 1,
    bytes_a_day: 1,
};

/// A coordinator's workspace that knows one network, none of whose computers is here.
fn coordinator(dir: &Path) -> Workspace {
    let workspace = Workspace::at(dir);
    std::fs::write(workspace.identity_path(), hex::encode([7; 32])).unwrap();
    let mut registry = Registry::restored([], 1);
    registry.dawns(today().0);
    let card = signed(&founded_by(FIRST), 1, FIRST, 2);
    let (_, taken) = registry.register(1, &computer(2), card, Vec::new());
    introducing::kept(&workspace, &taken).unwrap();
    workspace
}

/// A publisher whose newest release has this number and this `halo`.
fn published(number: u64, halo: &'static str) -> Channel {
    let key = SigningKey::from_bytes(&[7; 32]);
    let sha256 = hex::encode(Sha256::digest(halo));
    let named = serde_json::json!({ "url": "http://publisher/halo", "sha256": sha256 });
    let manifest = serde_json::json!({
        "commit": "c0",
        "time": number,
        "halo": { (adopted::platform()): named },
    });
    let manifest = manifest.to_string();
    let signature = key.sign(&[RELEASE_NS, manifest.as_bytes()].concat());
    let signature = hex::encode(signature.to_bytes());
    let file = serde_json::json!({ "manifest": manifest, "signature": signature }).to_string();
    let routes = Router::new()
        .route("/release.signed.json", get(move || async move { file }))
        .route("/halo", get(move || async move { halo }));
    let key = hex::encode(key.verifying_key().as_bytes());
    Channel::new("http://publisher", &key).by(node_client::sim::way(routes))
}

/// A release that answers for each network of the copy it is given, as `tries` does.
const RUNS: &str = "#!/bin/sh\nls \"$3/remembered\"\n";

#[tokio::test]
async fn a_later_release_is_taken_and_tried_and_none_that_is_not_later_or_went_back() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let first = published(20, RUNS);
    assert_eq!(next(&first, &workspace, Some(20)).await, Ok(None));
    let core = BlobId::Sha256(Sha256::digest(RUNS).into());
    let tried = Next {
        number: 20,
        core,
        commit: "c0".to_owned(),
    };
    assert_eq!(next(&first, &workspace, Some(19)).await, Ok(Some(tried)));
    let taken = |number| adopted::taken(dir.path(), Role::Halo, number).unwrap();
    assert_eq!(taken(20), Some(core));
    let went_back = Moves {
        worked: None,
        tries: Some(Try {
            core,
            decision: Some(20),
            executes_before: 1,
            step: Step::Failed { why: "no".into() },
        }),
    };
    let record = dir.path().join("core/halo.moves");
    std::fs::write(record, stored::encode(&went_back)).unwrap();
    assert_eq!(next(&first, &workspace, Some(19)).await, Ok(None));
    let later = next(
        &published(21, "#!/bin/sh\nls \"$3/remembered\" # later\n"),
        &workspace,
        Some(19),
    )
    .await;
    assert_eq!(later.unwrap().unwrap().number, 21);
    assert_eq!(taken(20), None, "a release it left takes no room");
}

#[tokio::test]
async fn a_release_that_fails_or_skips_a_network_or_writes_what_this_one_cannot_read_is_not_next() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let refuses = published(20, "#!/bin/sh\necho no such line >&2\nexit 2\n");
    let why = next(&refuses, &workspace, None).await.unwrap_err();
    assert!(why.contains("no such line"), "{why}");
    let skips = published(21, "#!/bin/sh\nexit 0\n");
    let why = next(&skips, &workspace, None).await.unwrap_err();
    assert!(why.contains("does not answer for"), "{why}");
    let writes = published(
        22,
        "#!/bin/sh\nls \"$3/remembered\"\nfor kept in \"$3\"/remembered/*; do echo new > \"$kept\"; done\n",
    );
    let why = next(&writes, &workspace, None).await.unwrap_err();
    assert!(why.contains("does not read"), "{why}");
    let own = workspace.remembered::<Entry>().unwrap();
    assert_eq!(own.len(), 1, "it was tried on a copy");
}

#[test]
fn a_core_tried_in_a_copy_answers_for_each_network_kept_there() {
    let dir = tempfile::tempdir().unwrap();
    let copy = coordinator(dir.path()).copied_for_a_trial().unwrap();
    tries(&copy, CARRIES, 1).unwrap();
    let left = read(&copy).unwrap();
    assert_eq!(left.networks.len(), 1);
    std::fs::remove_file(copy.identity_path()).unwrap();
    assert!(
        tries(&copy, CARRIES, 1).is_err(),
        "it makes no key of its own"
    );
}

#[test]
fn a_network_stands_while_one_of_its_computers_is_here() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let introducer = introducing::introducer(&workspace, CARRIES, 1).unwrap();
    Runner::default().start(|context| async move {
        let key = PrivateKey::from_seed(99);
        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let started =
            halo::Coordinator::start(&context, key.clone(), udp.into(), introducer).unwrap();
        let here = Here::at(started.udp().unwrap(), key.public_key());
        let network = by_its_link(&workspace.remembered::<Entry>().unwrap()[0]);
        let found = async || here.found(&context, vec![network.clone()]).await.unwrap();
        assert_eq!(found().await, (vec![], vec![network.clone()]));
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let home = PrivateKey::from_seed(2);
        let home = reach::started(&context.child("home"), &home, udp.into(), None).unwrap();
        home.coordinate([Seat {
            key: here.key.clone(),
            halo: Some(here.at.to_string()),
            https: None,
            validator: false,
        }]);
        let mut asking = home.asking(&here.key).await.unwrap();
        let founding = founded_by(FIRST);
        let register = Ask::Register {
            card: signed(&founding, 1, FIRST, 2),
            steps: Vec::new(),
        };
        assert_eq!(asking.ask(&register).await.unwrap(), Answer::Registered);
        assert_eq!(found().await, (vec![network.clone()], vec![]));

        let at = "00:30".parse().unwrap();
        let moved = Renewing::new(context, workspace.clone(), at, here.clone());
        assert!(moved.missing().await.is_err(), "nothing says what stood");
        let unread = Named::Whole([9; 32]);
        for (stood, missing) in [
            (vec![network.clone()], Ok(vec![])),
            (vec![network, unread], Err("0909")),
        ] {
            workspace.keep_stood(&Stood(stood)).unwrap();
            match (moved.missing().await, missing) {
                (Err(why), Err(named)) => assert!(why.contains(named), "{why}"),
                (now, missing) => assert_eq!(now, missing.map_err(str::to_owned)),
            }
        }
        let mute = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let here = Here {
            at: mute.local_addr().unwrap(),
            within: Duration::from_millis(1),
            ..here
        };
        let stuck = Renewing { here, ..moved };
        let why = stuck.missing().await.unwrap_err();
        assert!(why.contains("does not answer"), "{why}");
    });
}

#[test]
fn a_release_is_kept_once_most_networks_came_back() {
    let missing = |count: usize| vec!["tls-65e87242".to_owned(); count];
    assert_eq!(came_back(0, &[]), Ok(()), "nobody was here");
    assert_eq!(came_back(3, &missing(2)), Ok(()));
    let why = came_back(1, &missing(1)).unwrap_err();
    assert!(why.contains("tls-65e87242"), "{why}");
    assert!(came_back(0, &missing(1)).is_err());
}

#[test]
fn a_coordinator_says_an_hour_before_its_time_what_it_moves_to() {
    let at: Daily = "00:30".parse().unwrap();
    assert_eq!(at.notice().to_string(), "23:30");
    let day = 20_000 * DAY;
    let seconds = |at: Daily, now| at.after(now).as_secs();
    assert_eq!(seconds(at, day), 30 * 60);
    assert_eq!(seconds(at, day + 30 * 60), DAY, "it is that time now");
    assert_eq!(seconds(at, day + 30 * 60 + 1), DAY - 1);
    assert_eq!(seconds(at, day + 23 * HOUR + 30 * 60), HOUR);
    for refused in ["24:00", "7:30", "07:60", "0730", "+7:30", ""] {
        assert!(refused.parse::<Daily>().is_err(), "{refused}");
    }
}

#[test]
fn every_later_release_reads_which_networks_stood_as_the_first_one_wrote_it() {
    let id = [&[0, 3, 0, 0, 0][..], b"tls", &[4, 0, 0, 0, 1, 2, 3, 4]].concat();
    let written = [&[2, 0, 0, 0][..], &id, &[1], &[7; 32]].concat();
    let Stood(stood) = stored::decode(&written).unwrap();
    let names: Vec<String> = stood.iter().map(name).collect();
    assert_eq!(names, ["tls-01020304", &"07".repeat(32)]);
}
