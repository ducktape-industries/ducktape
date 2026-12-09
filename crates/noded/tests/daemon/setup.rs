// A node set up from an app: the code it printed keys the channel, it founds the network the app
// names, and it keeps the founder as the operator whose asks it answers.

use noded::wire::{Found, SetupAnswer, SetupAsk};

use super::*;

const FOUNDER_SEED: u64 = 41;
const FOUNDED_AT: u64 = 1_700_000_000_000;

#[test]
fn an_unfounded_node_founds_what_its_setup_code_asks_and_keeps_the_founder_as_its_operator() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let manifest = founding(root.path(), &[&seat], EPOCH_LENGTH);
    let founded = std::fs::read_to_string(&manifest).unwrap().replace(
        "code = \"identity.wasm\"\nparams = \"holders.bin\"\n",
        "code = \"identity.wasm\"\n",
    );
    std::fs::write(root.path().join("founding.toml"), founded).unwrap();
    std::fs::write(
        root.path().join("identity.wasm"),
        fixture_wasm::FOUNDED_IDENTITY,
    )
    .unwrap();
    std::fs::write(root.path().join("halo.wasm"), fixture_wasm::FOUNDED_HALO).unwrap();
    let mut lanes = founded_lanes();
    lanes.push(halo::Founded {
        name: noded::HALO_LANE.to_owned(),
        cap: halo::Class::Member,
        pinned: false,
    });
    let genesis = halo::Genesis {
        lanes,
        codes: Vec::new(),
    };
    std::fs::write(root.path().join("halo.params"), abi::encode(&genesis)).unwrap();
    let code = node_seal::SetupCode::mint();
    let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let setup = Client::from(format!("http://{}", http.local_addr().unwrap()));
    let setting_up = {
        let (workspace, halo, folder, code) = (
            seat.workspace.clone(),
            seat.halo,
            noded::Programs::Folder(root.path().to_path_buf()),
            code.clone(),
        );
        std::thread::spawn(move || {
            runner(&workspace.runtime_dir()).start(|context| async move {
                noded::set_up(
                    context,
                    &workspace,
                    http,
                    halo,
                    &folder,
                    code,
                    noded::Web::unnamed(),
                )
                .await
                .unwrap()
            })
        })
    };
    let founder = ed25519::PrivateKey::from_seed(FOUNDER_SEED);
    client_runtime().block_on(async {
        let unkeyed = setup
            .set_up(&node_seal::SetupCode::mint(), &SetupAsk::Facts)
            .await;
        assert!(
            matches!(unkeyed, Err(node_client::Error::Failed { status: 403, .. })),
            "{unkeyed:?}"
        );
        let facts = setup.set_up(&code, &SetupAsk::Facts).await.unwrap();
        let SetupAnswer::Facts { node, halo } = facts else {
            panic!("{facts:?}");
        };
        assert_eq!(node, seat.key());
        assert_eq!(halo, [seat.halo.to_string()]);
        let found = SetupAsk::Found(Found {
            network: NETWORK.to_owned(),
            time: FOUNDED_AT,
            founder: founder.public_key().as_ref().to_vec(),
            halo: seat.halo.to_string(),
            picked: Vec::new(),
        });
        let founded = setup.set_up(&code, &found).await.unwrap();
        assert!(
            matches!(founded, SetupAnswer::Founded { .. }),
            "{founded:?}"
        );
    });
    let set_up = setting_up.join().unwrap();
    assert_eq!(
        set_up,
        noded::SetUp::Founded {
            network: NETWORK.to_owned(),
            halo: seat.halo.to_string(),
        }
    );
    assert!(seat.workspace.joined());
    let operator = seat.workspace.operator().unwrap();
    assert_eq!(operator, Some(founder.public_key().as_ref().to_vec()));
    assert!(!seat.workspace.dir().join("egress.toml").exists());

    let live = seat.start();
    let client = live.client.clone();
    client_runtime().block_on(async {
        let status = client.status().await.unwrap();
        assert_eq!(status.time, FOUNDED_AT);
        client.listed().await.unwrap();
        seat.admin(&client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
}
