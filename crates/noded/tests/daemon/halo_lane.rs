// A halo node reaches the network only through a member's ducktape/halo lane, so what it reads to
// start (the node's capabilities, then a seeded follow of the roles) and what a placed run reads to
// learn how its own frame landed, the frame located by its hash, are served there.

use super::*;
use noded::wire::{Pushed, capabilities};

fn lane_opened(through: &Client, seat: &Seat) {
    let open = halo::Op::Open {
        name: noded::HALO_LANE.into(),
        cap: halo::Class::Member,
    };
    let motion = Motion::Role {
        role: role::HALO.into(),
        op: abi::encode(&open),
    };
    client_runtime().block_on(async {
        let opened = membership(through, &seat.identity, Op::Vote(motion)).await;
        reach(through, opened).await;
    });
}

async fn over_the_lane(
    context: &tokio::Context,
    client: &Client,
    serving: ed25519::PublicKey,
    socket: PathBuf,
) -> (impl Sized, node_client::Client) {
    let halo_key = ed25519::PrivateKey::from_seed(31);
    let status = client.status().await.unwrap();
    let seating = noded::seating(client, &halo_key, &status).await.unwrap();
    let config = ::halo::Config {
        chain: crate::NETWORK.to_owned(),
        egress_bytes_per_sec: None,
        udp: UdpSocket::bind((outbound_ip(), 0)).unwrap().into(),
        queues: ::halo::Queues::default(),
        reach: ::halo::Https::shared(),
    };
    let halo = ::halo::Halo::start(context, halo_key, config).unwrap();
    halo.seat(seating.seats);
    halo.plane().lanes(seating.lanes);
    let lane = Arc::new(halo.plane().streams(noded::HALO_LANE, 0).unwrap());
    let listener = ::tokio::net::UnixListener::bind(&socket).unwrap();
    ::tokio::spawn(async move {
        loop {
            let (mut local, _) = listener.accept().await.unwrap();
            let lane = lane.clone();
            let serving = serving.clone();
            ::tokio::spawn(async move {
                let opened = lane.open(&serving, ::halo::Class::Member, &[]).await;
                let mut member = Box::pin(opened.unwrap());
                let _ = ::tokio::io::copy_bidirectional(&mut local, &mut member).await;
            });
        }
    });
    (halo, node_client::Client::over_unix(socket).unwrap())
}

#[test]
fn a_halo_node_locates_a_landed_frame_by_its_hash_over_the_halo_lane() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let live = seat.start();
    let alice = ed25519::PrivateKey::from_seed(11);
    let runtime = client_runtime();
    lane_opened(&live.client, &seat);
    let (id, height) = runtime.block_on(async {
        let through = &live.client;
        let landing = frame(through, &alice, vec![set(b"a", b"1")]).await;
        let (height, _) = through
            .land(&Frame::decode(&landing).unwrap())
            .await
            .unwrap();
        (submission(&landing).id(), height)
    });

    let client = live.client.clone();
    let serving = seat.identity.public_key();
    let space = Workspace::at(root.path().join("halo"));
    std::fs::create_dir_all(space.dir()).unwrap();
    let socket = space.dir().join("halo-member.sock");
    let located = runner(&space.runtime_dir()).start(|context| async move {
        let (_halo, over_the_lane) = over_the_lane(&context, &client, serving, socket).await;
        let ask = TxAsk {
            tx: TxRef::Hash(id),
            most: 0,
        };
        over_the_lane.tx(ask).await.unwrap()
    });
    let located = located.expect("the landed frame, located over the lane");
    assert_eq!(located.height, height);
    assert_eq!(located.tx.hash, id);
    shut_down(&runtime, &[&seat], vec![live]);
}

#[test]
fn a_halo_node_starts_over_the_halo_lane_naming_follow_and_following_the_roles() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founding = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founding);
    let live = seat.start();
    let runtime = client_runtime();
    lane_opened(&live.client, &seat);

    let client = live.client.clone();
    let serving = seat.identity.public_key();
    let space = Workspace::at(root.path().join("halo"));
    std::fs::create_dir_all(space.dir()).unwrap();
    let socket = space.dir().join("halo-member.sock");
    let (named, seeded) = runner(&space.runtime_dir()).start(|context| async move {
        let (_halo, over_the_lane) = over_the_lane(&context, &client, serving, socket).await;
        let named = over_the_lane.capabilities().await.unwrap();
        let mut roles = over_the_lane
            .follow(host::NETWORK, &[b"roles".to_vec()])
            .await
            .unwrap();
        let mut seed = Vec::new();
        loop {
            match roles.next().await.unwrap().unwrap() {
                Pushed::Seed { entries, .. } => seed.extend(entries),
                Pushed::Seeded { .. } => break,
                Pushed::Block { .. } | Pushed::Answer { .. } | Pushed::Flushed { .. } => {}
            }
        }
        (named, seed)
    });
    assert!(
        named.iter().any(|name| name == capabilities::FOLLOW),
        "{named:?}"
    );
    assert!(
        !named.iter().any(|name| name == capabilities::LANE_CALL),
        "the lane routes no lane call, so it names none: {named:?}"
    );
    let told = seeded.iter().find(|(key, _)| key == b"roles");
    let roles: abi::Roles = abi::decode(&told.expect("the seed holds the roles").1).unwrap();
    assert!(roles.get(role::HALO).is_some(), "{roles:?}");
    shut_down(&runtime, &[&seat], vec![live]);
}
