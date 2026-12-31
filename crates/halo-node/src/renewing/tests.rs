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

/// Enters a network whose first block names no computers, as the operator does with its card.
fn entered(workspace: &Workspace) -> Entry {
    let mut registry = Registry::restored(workspace.remembered::<Entry>().unwrap(), 1);
    registry.dawns(today().0);
    let seated = founded_by(FIRST).first_seated().unwrap();
    let taken = registry.enter([8; 32], seated).unwrap();
    introducing::kept(workspace, &taken).unwrap();
    taken.keep.into_iter().next().unwrap()
}

/// A publisher whose newest release has this number and this `halo`.
fn published(number: u64, halo: impl Into<String>) -> Channel {
    let halo = halo.into();
    let key = SigningKey::from_bytes(&[7; 32]);
    let sha256 = hex::encode(Sha256::digest(&halo));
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
        .route("/halo", get(move || async move { halo.clone() }));
    let key = hex::encode(key.verifying_key().as_bytes());
    Channel::new("http://publisher", &key).by(node_client::sim::way(routes))
}

/// A release built from the commit c0 that does this as it is tried.
fn release(tries: &str) -> String {
    format!("#!/bin/sh\n[ $1 = --version ] && exec echo 'halo 0.1.0 (c0)'\n{tries}\n")
}

/// Answers for each network of the copy it is given, as `tries` does.
const ANSWERS_FOR_ALL: &str = "ls \"$3/remembered\"";

/// Leaves word that a release of this number was moved to and did not work.
fn goes_back(dir: &Path, core: BlobId, number: u64) {
    let went_back = Moves {
        worked: None,
        tries: Some(Try {
            core,
            decision: Some(number),
            executes_before: 1,
            step: Step::Failed { why: "no".into() },
        }),
    };
    std::fs::create_dir_all(dir.join("core")).unwrap();
    std::fs::write(dir.join("core/halo.moves"), stored::encode(&went_back)).unwrap();
}

#[tokio::test]
async fn a_later_release_is_taken_and_tried_and_none_that_is_not_later_or_went_back() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let runs = release(ANSWERS_FOR_ALL);
    let first = published(20, runs.as_str());
    assert_eq!(next(&first, &workspace, Some(20)).await, Ok(None));
    let core = BlobId::Sha256(Sha256::digest(&runs).into());
    let tried = Next {
        number: 20,
        core,
        commit: "c0".to_owned(),
    };
    assert_eq!(next(&first, &workspace, Some(19)).await, Ok(Some(tried)));
    let taken = |number| adopted::taken(dir.path(), Role::Halo, number).unwrap();
    assert_eq!(taken(20), Some(core));
    goes_back(dir.path(), core, 20);
    assert_eq!(next(&first, &workspace, Some(19)).await, Ok(None));
    let later = published(21, release(&format!("{ANSWERS_FOR_ALL} # later")));
    let later = next(&later, &workspace, Some(19)).await;
    assert_eq!(later.unwrap().unwrap().number, 21);
    assert_eq!(taken(20), None, "a release it left takes no room");
}

#[tokio::test]
async fn a_release_that_fails_or_skips_a_network_or_writes_what_this_one_cannot_read_is_not_next() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let refuses = published(20, release("echo no such line >&2\nexit 2"));
    let why = next(&refuses, &workspace, None).await.unwrap_err();
    assert!(why.contains("no such line"), "{why}");
    let skips = published(21, release("exit 0"));
    let why = next(&skips, &workspace, None).await.unwrap_err();
    assert!(why.contains("does not answer for"), "{why}");
    let writes = "for kept in \"$3\"/remembered/*; do echo new > \"$kept\"; done";
    let writes = published(22, release(&format!("{ANSWERS_FOR_ALL}\n{writes}")));
    let why = next(&writes, &workspace, None).await.unwrap_err();
    assert!(why.contains("does not read"), "{why}");
    let own = workspace.remembered::<Entry>().unwrap();
    assert_eq!(own.len(), 1, "it was tried on a copy");
}

#[tokio::test]
async fn a_file_listed_under_another_commit_than_it_was_built_from_is_not_next() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let earlier = release(ANSWERS_FOR_ALL).replace("(c0)", "(c00)");
    let why = next(&published(20, earlier), &workspace, None).await;
    let why = why.unwrap_err();
    assert!(why.contains("(c00)"), "{why}");
    let unnamed = release(ANSWERS_FOR_ALL).replace(" (c0)", "");
    assert!(
        next(&published(21, unnamed), &workspace, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn no_release_is_next_while_a_network_kept_here_does_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let publisher = published(20, release(ANSWERS_FOR_ALL));
    let damaged = dir.path().join("remembered/7577");
    std::fs::write(&damaged, "cut").unwrap();
    let why = next(&publisher, &workspace, None).await.unwrap_err();
    assert!(why.contains("remembered/7577"), "{why}");
    std::fs::remove_file(damaged).unwrap();
    assert!(next(&publisher, &workspace, None).await.unwrap().is_some());
}

/// `updates.json` as an operator's script reads it.
fn told(workspace: &Workspace) -> serde_json::Value {
    let updates = workspace.updates().unwrap().unwrap();
    serde_json::from_slice(&updates).unwrap()
}

#[test]
fn an_operator_reads_what_the_last_look_came_to_after_a_start_too() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = coordinator(dir.path());
    let at: Daily = "04:00".parse().unwrap();
    let next = Next {
        number: 20,
        core: BlobId::Sha256([2; 32]),
        commit: "c0".to_owned(),
    };
    let nothing = serde_json::json!({
        "runs": { "number": node_home::build_time(), "commit": node_home::build_commit() },
        "moves_at": "04:00",
        "waits": null,
        "untaken": null,
        "went_back": null,
    });
    let with = |name: &str, said: serde_json::Value| {
        let mut told = nothing.clone();
        told[name] = said;
        told
    };
    let starts = || {
        updates::starts(&workspace, at);
        told(&workspace)
    };
    let looked = |looked: Looked| {
        updates::looked(&workspace, at, looked);
        told(&workspace)
    };
    assert_eq!(starts(), nothing);
    let untaken = with("untaken", "no way there".into());
    assert_eq!(looked(Looked::untaken("no way there")), untaken);
    assert_eq!(starts(), untaken, "a start looked for nothing");
    let waits = with("waits", serde_json::json!({ "number": 20, "commit": "c0" }));
    assert_eq!(looked(Looked::waits(&next)), waits);
    assert_eq!(starts(), waits, "a start looked for nothing");
    goes_back(dir.path(), next.core, 20);
    let went_back = serde_json::json!({ "number": 20, "why": "no" });
    let went_back = with("went_back", went_back);
    assert_eq!(starts(), went_back, "it waits no more");
    assert_eq!(looked(Looked::default()), went_back);
    workspace.write_updates(b"cut").unwrap();
    assert_eq!(starts(), went_back);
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
        let duckpond = by_its_link(&entered(&workspace));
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
        let most = vec![network.clone(), network.clone(), duckpond];
        for (stood, missing) in [
            (vec![network.clone()], Ok(vec![])),
            (vec![network, unread], Err("0909")),
            (most, Err("the operator entered")),
        ] {
            workspace.keep_stood(&Stood(stood)).unwrap();
            match (moved.missing().await, missing) {
                (Err(why), Err(named)) => assert!(why.contains(named), "{why}"),
                (now, missing) => assert_eq!(now, missing.map_err(str::to_owned)),
            }
        }

        std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
        let publisher = published(20, release(ANSWERS_FOR_ALL));
        let an_hour = Instant::now() + Duration::from_secs(NOTICE);
        let next = moved.looks(&publisher, an_hour).await.unwrap().unwrap();
        assert_eq!(moved.chooses(&next).await, Ok(false), "nobody accepted it");
        assert!(accept(&workspace, "c1").unwrap_err().contains("c0"));
        accept(&workspace, "c0").unwrap();
        accept_none(&workspace).unwrap();
        assert_eq!(moved.chooses(&next).await, Ok(false), "it was taken back");
        assert_eq!(accept(&workspace, "c0"), Ok("00:30".to_owned()));
        assert_eq!(moved.chooses(&next).await, Ok(true));
        let chosen = moves::read(workspace.dir(), Role::Halo).unwrap().unwrap();
        assert_eq!(chosen.tries.unwrap().core, next.core);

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
