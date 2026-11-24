// A halo node reaches the network only through a member's ducktape/halo lane, so what a placed run
// reads to learn how its own frame landed, the frame located by its hash, is served there.

use super::*;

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
    let (id, height) = runtime.block_on(async {
        let through = &live.client;
        let open = halo::Op::Open {
            name: noded::HALO_LANE.into(),
            cap: halo::Class::Member,
        };
        let motion = Motion::Role {
            role: role::HALO.into(),
            op: abi::encode(&open),
        };
        let opened = membership(through, &seat.identity, Op::Vote(motion)).await;
        reach(through, opened).await;
        let landing = frame(through, &alice, vec![set(b"a", b"1")]).await;
        let (height, _) = through
            .land(&Frame::decode(&landing).unwrap())
            .await
            .unwrap();
        (submission(&landing).id(), height)
    });

    let client = live.client.clone();
    let serving = seat.identity.public_key();
    let halo_key = ed25519::PrivateKey::from_seed(31);
    let space = Workspace::at(root.path().join("halo"));
    std::fs::create_dir_all(space.dir()).unwrap();
    let socket = space.dir().join("halo-member.sock");
    let located = runner(&space.runtime_dir()).start(|context| async move {
        let status = client.status().await.unwrap();
        let seating = noded::seating(&client, &halo_key, &status).await.unwrap();
        let config = ::halo::Config {
            chain: crate::NETWORK.to_owned(),
            egress_bytes_per_sec: None,
            udp: UdpSocket::bind((outbound_ip(), 0)).unwrap().into(),
            queues: ::halo::Queues::default(),
            reach: ::halo::Https::shared(),
        };
        let halo = ::halo::Halo::start(&context, halo_key, config).unwrap();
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
        let over_the_lane = node_client::Client::over_unix(socket).unwrap();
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
