use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use abi::carrier::{self, halo, valset};
use abi::kernel::validators::Member;
use axum::Router;
use axum::body::Bytes;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::response::Response;
use axum::routing::{get, post};
use chain_frame::frame::Frame;
use node_client::sim;
use node_client::wire::{Ask, Head, Query, Status, route};

use super::*;

/// What the network a workspace's node is asked about holds of its computers, by their keys.
#[derive(Clone, Default)]
struct Network {
    height: u64,
    validators: Vec<Vec<u8>>,
    members: Vec<Vec<u8>>,
    listed: Vec<Vec<u8>>,
    /// The validators of each epoch of 64 blocks.
    epochs: BTreeMap<u64, Vec<Vec<u8>>>,
    /// Whether no block comes any more, as where the others are off.
    stands_still: bool,
}

type Shared = Arc<Mutex<Network>>;

const OTHER: [u8; 32] = [9; 32];

impl Network {
    fn status(&self) -> Status {
        Status {
            network: "pond".to_owned(),
            time: 0,
            block_time_ms: 1,
            epoch_length: 64,
            height: self.height,
            tip: [5; 32],
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: 0,
            genesis: [0; 32],
            roles: abi::Roles::default(),
        }
    }

    fn answer(&self, read: carrier::Read) -> carrier::Answer {
        let member = |key: &Vec<u8>| Member {
            key: key.clone(),
            address: None,
            halo: String::new(),
        };
        match read {
            carrier::Read::Valset(valset::Read::Validators) => {
                carrier::Answer::Valset(valset::Answer::Validators(self.validators.clone()))
            }
            carrier::Read::Valset(valset::Read::Members) => {
                let members = self.members.iter().map(member).collect();
                carrier::Answer::Valset(valset::Answer::Members(members))
            }
            carrier::Read::Halo(halo::Read::Node { key }) => {
                let listed = self.listed.contains(&key).then_some(halo::Listed {
                    owner: Some(7),
                    asks: None,
                });
                carrier::Answer::Halo(halo::Answer::Node(listed))
            }
            read => panic!("{read:?} says nothing of whether a computer may go"),
        }
    }

    fn rows(&self, scan: &abi::Scan) -> Vec<(Vec<u8>, Vec<u8>)> {
        let rows = self.epochs.iter().map(|(epoch, validators)| {
            let key = abi::prove::validators_key(*epoch);
            (key, abi::encode(validators))
        });
        rows.filter(|(key, _)| *key == scan.lo).collect()
    }
}

fn asked(body: &[u8]) -> Vec<u8> {
    let query: Query = abi::decode(body).unwrap();
    let Ask::Signed(frame) = query.ask else {
        panic!("a node of a closed network answers its own key alone");
    };
    Frame::decode(&frame).unwrap().body.payload
}

async fn heads(network: Shared, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|mut socket| async move {
        let head = Head {
            height: network.lock().unwrap().height,
            id: [5; 32],
            time: 1,
        };
        let head = Message::Binary(abi::encode(&head).into());
        let comes = !network.lock().unwrap().stands_still;
        if comes {
            socket.send(head).await.unwrap();
        }
        let _ = socket.recv().await;
    })
}

fn serves(network: &Shared) -> Client {
    let [status, query, scan, told] = [(); 4].map(|()| network.clone());
    let answers = move |body: Bytes| async move {
        let read = abi::decode(&asked(&body)).unwrap();
        abi::encode(&abi::encode(&query.lock().unwrap().answer(read)))
    };
    let scanned = move |body: Bytes| async move {
        let scan_of = abi::decode(&asked(&body)).unwrap();
        abi::encode(&scan.lock().unwrap().rows(&scan_of))
    };
    let routes = Router::new()
        .route(
            route::STATUS,
            get(move || async move { abi::encode(&status.lock().unwrap().status()) }),
        )
        .route(route::QUERY, post(answers))
        .route(route::SCAN, post(scanned))
        .route(
            route::HEADS,
            get(move |upgrade: WebSocketUpgrade| heads(told, upgrade)),
        );
    sim::client(routes)
}

struct Home {
    dir: tempfile::TempDir,
    workspace: Workspace,
    node: Vec<u8>,
    halo: Vec<u8>,
    client: Client,
}

fn keyed(workspace: &Workspace, seed: u8) -> Vec<u8> {
    std::fs::create_dir_all(workspace.dir()).unwrap();
    std::fs::write(workspace.identity_path(), hex::encode([seed; 32])).unwrap();
    let key = workspace.identity().unwrap().public_key();
    key.as_ref().to_vec()
}

fn home(client: Client) -> Home {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path().join("node"));
    let node = keyed(&workspace, 3);
    let halo = keyed(&workspace.halo(), 4);
    std::fs::write(workspace.dir().join("network"), b"pond").unwrap();
    std::fs::create_dir(workspace.dir().join("state")).unwrap();
    Home {
        dir,
        workspace,
        node,
        halo,
        client,
    }
}

impl Home {
    async fn let_go(&self, over: Over, awaits: impl FnMut()) -> Result<(), Refused> {
        let node = self.workspace.identity().unwrap();
        let halo = self.workspace.halo().identity().unwrap();
        let client = self.client.clone().asking_as(node.clone());
        let_go_by(&client, &node, &[halo], over, awaits).await
    }

    async fn remove(&self, over: Over) -> Result<Removed, Refused> {
        self.let_go(over, || {}).await?;
        taken_off(&self.workspace)
    }

    fn is_whole(&self) -> bool {
        self.workspace.joined() && self.workspace.dir().join("state").exists()
    }

    fn is_gone(&self) -> bool {
        std::fs::read_dir(self.dir.path()).unwrap().next().is_none()
    }
}

#[tokio::test]
async fn a_computer_the_network_counts_on_is_taken_out_before_its_node_goes() {
    let network = Shared::default();
    let home = home(serves(&network));
    let validators = vec![home.node.clone(), OTHER.to_vec()];
    let seated = Network {
        validators: validators.clone(),
        members: validators,
        ..Network::default()
    };
    let listed = Network {
        validators: vec![OTHER.to_vec()],
        listed: vec![home.halo.clone()],
        ..Network::default()
    };
    for counted in [seated, listed] {
        *network.lock().unwrap() = counted;
        for over in [Over::Nothing, Over::ItsNetwork] {
            assert_eq!(home.remove(over).await, Err(Refused::In));
            assert!(home.is_whole());
        }
    }
}

#[tokio::test]
async fn a_networks_last_validator_goes_only_with_its_network() {
    let network = Shared::default();
    let home = home(serves(&network));
    *network.lock().unwrap() = Network {
        validators: vec![home.node.clone()],
        members: vec![home.node.clone(), OTHER.to_vec()],
        listed: vec![home.halo.clone()],
        ..Network::default()
    };
    assert_eq!(home.remove(Over::Nothing).await, Err(Refused::Last));
    assert!(home.is_whole());
    let removed = home.remove(Over::ItsNetwork).await.unwrap();
    assert!(removed.left.is_empty(), "{removed:?}");
    assert!(home.is_gone());
}

/// A network whose open epoch closes with block 63 and needs the votes of `node`, which left, until then.
fn epoch_waits_for(node: &[u8]) -> Network {
    let others = vec![OTHER.to_vec()];
    Network {
        height: 62,
        validators: others.clone(),
        members: others.clone(),
        epochs: [(0, vec![node.to_vec(), OTHER.to_vec()]), (1, others)].into(),
        ..Network::default()
    }
}

#[tokio::test]
async fn whoever_waits_for_an_epoch_that_may_never_close_is_told_before_any_block() {
    let network = Shared::default();
    let home = home(serves(&network));
    *network.lock().unwrap() = Network {
        stands_still: true,
        ..epoch_waits_for(&home.node)
    };
    let (tells, mut told) = tokio::sync::mpsc::unbounded_channel();
    let waiting = home.let_go(Over::Nothing, || tells.send(()).unwrap());
    tokio::select! {
        ended = waiting => panic!("{ended:?} while the epoch still needs its votes"),
        heard = told.recv() => assert_eq!(heard, Some(())),
    }
    assert!(home.is_whole());
}

#[tokio::test]
async fn a_validator_that_left_stays_until_the_epoch_that_waits_for_its_votes_closes() {
    let network = Shared::default();
    let home = home(serves(&network));
    *network.lock().unwrap() = epoch_waits_for(&home.node);
    let mut told = Vec::new();
    let waiting = home.let_go(Over::Nothing, || {
        told.push(home.is_whole());
        network.lock().unwrap().height = 63;
    });
    waiting.await.unwrap();
    let removed = taken_off(&home.workspace).unwrap();
    assert_eq!(told, [true]);
    assert!(removed.left.is_empty(), "{removed:?}");
    assert!(home.is_gone());
}

#[tokio::test]
async fn a_node_that_does_not_answer_goes_only_whatever_its_network_says() {
    let answers_nobody = tokio::net::TcpSocket::new_v4().unwrap();
    answers_nobody.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let at = answers_nobody.local_addr().unwrap();
    let home = home(Client::new(format!("http://{at}")));
    home.workspace.write_http(at).unwrap();
    for over in [Over::Nothing, Over::ItsNetwork] {
        let refused = remove(&home.workspace, over, || {}).await.unwrap_err();
        assert!(matches!(refused, Refused::Unasked(_)), "{refused}");
        assert!(home.is_whole());
    }
    let removing = remove(&home.workspace, Over::Anything, || {});
    removing.await.unwrap();
    assert!(home.is_gone());
}

#[tokio::test]
async fn a_halo_its_network_took_off_the_list_goes_unasked_and_a_node_marked_so_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path().join("halo"));
    keyed(&workspace, 3);
    let lent = "chain_id = \"pond\"\npeers = []\nowner = 1\n";
    std::fs::write(workspace.dir().join("halo-node.toml"), lent).unwrap();
    let refused = remove(&workspace, Over::Nothing, || {}).await.unwrap_err();
    assert!(matches!(refused, Refused::Unasked(_)), "{refused}");
    workspace.mark_unlisted("the network took it off").unwrap();
    std::fs::write(workspace.dir().join("network"), b"pond").unwrap();
    let refused = remove(&workspace, Over::Nothing, || {}).await.unwrap_err();
    assert!(matches!(refused, Refused::Unasked(_)), "{refused}");
    std::fs::remove_file(workspace.dir().join("network")).unwrap();
    remove(&workspace, Over::Nothing, || {}).await.unwrap();
    assert!(!workspace.dir().exists());
}

#[tokio::test]
async fn what_no_node_wrote_stays_and_is_named_and_a_removal_cut_short_goes_on_unasked() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    keyed(&workspace, 3);
    let web = format!("web-{}", "ab".repeat(32));
    for folder in ["keys", "state", web.as_str()] {
        std::fs::create_dir(dir.path().join(folder)).unwrap();
    }
    for file in ["keys/eddy.key", "notes.txt", "service.log"] {
        std::fs::write(dir.path().join(file), b"").unwrap();
    }
    let removed = remove(&workspace, Over::Nothing, || {}).await.unwrap();
    let left = ["keys", "notes.txt"].map(|name| dir.path().join(name));
    assert_eq!(removed.left, left);
    let there = entries(dir.path()).unwrap();
    assert_eq!(there.len(), left.len(), "{there:?}");
    assert!(dir.path().join("keys/eddy.key").exists());
}

#[tokio::test]
async fn what_an_operator_keeps_in_the_halos_workspace_stays_and_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    keyed(&workspace, 3);
    keyed(&workspace.halo(), 4);
    let halo = workspace.halo().dir().to_owned();
    for folder in ["outside/compute", "placed/compute"] {
        std::fs::create_dir_all(halo.join(folder)).unwrap();
        std::fs::write(halo.join(folder).join("cache"), b"").unwrap();
    }
    let stays = stays(dir.path()).unwrap();
    assert_eq!(stays, [halo.join("outside")]);
    let removed = remove(&workspace, Over::Nothing, || {}).await.unwrap();
    assert_eq!(removed.left, stays);
    assert_eq!(entries(dir.path()).unwrap(), std::slice::from_ref(&halo));
    assert_eq!(entries(&halo).unwrap(), removed.left);
    assert!(halo.join("outside/compute/cache").exists());
}

#[tokio::test]
async fn nothing_goes_while_a_halo_runs_apart_in_the_workspace_beside_the_node() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    keyed(&workspace, 3);
    keyed(&workspace.halo(), 4);
    let runs = workspace.halo().hold(crate::Holder::Run).unwrap();
    let refused = remove(&workspace, Over::Nothing, || {}).await.unwrap_err();
    assert!(matches!(refused, Refused::Failed(_)), "{refused}");
    assert!(workspace.identity_path().exists());
    drop(runs);
    let removed = remove(&workspace, Over::Nothing, || {}).await.unwrap();
    assert!(removed.left.is_empty(), "{removed:?}");
}

#[test]
fn the_network_goes_first_and_what_keeps_a_start_out_after_all_it_guards() {
    let dir = tempfile::tempdir().unwrap();
    for name in names::ALL {
        std::fs::write(dir.path().join(name), b"").unwrap();
    }
    let (written, left) = written(dir.path()).unwrap();
    assert!(left.is_empty(), "{left:?}");
    let written: Vec<&str> = written.iter().map(|path| name(path)).collect();
    assert_eq!(written.len(), names::ALL.len());
    assert!(HELD_BY.iter().all(|name| written[..2].contains(name)));
    assert_eq!(written[written.len() - LAST.len()..], LAST);
}

#[tokio::test]
async fn a_key_kept_elsewhere_stays_where_whoever_keeps_it_put_it() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("secrets");
    let workspace = Workspace::at(dir.path().join("node")).node_keys_in(&keys);
    std::fs::create_dir(&keys).unwrap();
    keyed(&workspace, 3);
    let removed = remove(&workspace, Over::Nothing, || {}).await.unwrap();
    assert_eq!(removed.left, [keys.join("identity.key")]);
    assert!(keys.join("identity.key").exists());
    assert!(!workspace.dir().exists());
}

#[tokio::test]
async fn a_folder_no_node_is_in_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let schemas = dir.path().join("schemas");
    std::fs::create_dir(&schemas).unwrap();
    let workspace = Workspace::at(dir.path());
    for over in [Over::Nothing, Over::ItsNetwork, Over::Anything] {
        let refused = remove(&workspace, over, || {}).await.unwrap_err();
        assert!(matches!(refused, Refused::Nowhere(_)), "{refused}");
    }
    assert_eq!(entries(dir.path()).unwrap(), [schemas]);
}

#[test]
fn a_file_this_account_may_not_delete_is_told_from_a_disk_that_failed() {
    use std::io::ErrorKind;
    let told = |kind: ErrorKind| said(Path::new("/pond/state"), kind.into());
    let kept = told(ErrorKind::PermissionDenied);
    assert!(matches!(kept, Refused::NotAllowed(_)), "{kept}");
    let failed = told(ErrorKind::StorageFull);
    assert!(matches!(failed, Refused::Failed(_)), "{failed}");
}
