// A node set up from an app: the code it printed keys the channel, the founder signs in to a model
// before founding, it founds the network the app names, and the founder sets its model accounts.

use noded::wire::{AccountsAnswer, AccountsAsk, Found, Sealed, SetupAnswer, SetupAsk};

use super::*;

const FOUNDER_SEED: u64 = 41;
const STRANGER_SEED: u64 = 43;
const FOUNDED_AT: u64 = 1_700_000_000_000;

fn listed(key: &ed25519::PrivateKey, anchor: Tip) -> Vec<u8> {
    let asked = AccountsAsk::List {
        after: None,
        limit: None,
    };
    Frame::sign(
        key,
        NETWORK.as_bytes(),
        anchor,
        None,
        noded::wire::MODEL_ACCOUNTS,
        abi::encode(&asked),
    )
    .encode()
}

#[test]
fn an_unfounded_node_founds_what_its_setup_code_asks_and_takes_model_accounts_from_the_founder() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let manifest = founding(root.path(), &[&seat], EPOCH_LENGTH);
    std::fs::copy(&manifest, root.path().join("founding.toml")).unwrap();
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
                let accounts = halo_node::SetupAccounts::of(&workspace).unwrap();
                let answer = |asked| accounts.answer(asked);
                noded::set_up(context, &workspace, http, halo, &folder, code, &answer)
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
        let asked = SetupAsk::Accounts(AccountsAsk::Recipient);
        let asked = setup.set_up(&code, &asked).await.unwrap();
        let SetupAnswer::Accounts(AccountsAnswer::Recipient { recipient }) = asked else {
            panic!("{asked:?}");
        };
        let seeds = delivery::Seeds {
            ephemeral: [4; 32],
            file_key: [5; 16],
            nonce: [6; 16],
        };
        let file = delivery::seal(recipient, &seeds, b"sk-before-founding").unwrap();
        let key = SetupAsk::Accounts(AccountsAsk::AddKey {
            name: "signed-in".to_owned(),
            service: "model".to_owned(),
            base: "https://api.example".to_owned(),
            header: "x-api-key".to_owned(),
            key: Sealed {
                to: recipient,
                file,
            },
            headers: Vec::new(),
        });
        let added = setup.set_up(&code, &key).await.unwrap();
        assert!(
            matches!(added, SetupAnswer::Accounts(AccountsAnswer::Added { .. })),
            "{added:?}"
        );
        let found = SetupAsk::Found(Found {
            network: NETWORK.to_owned(),
            time: FOUNDED_AT,
            founder: founder.public_key().as_ref().to_vec(),
            halo: seat.halo.to_string(),
            services: vec!["model".to_owned()],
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
    let egress = std::fs::read_to_string(seat.workspace.dir().join("egress.toml")).unwrap();
    assert!(egress.contains("gateway = true"), "{egress}");

    let live = seat.start();
    let client = live.client.clone();
    client_runtime().block_on(async {
        let status = client.status().await.unwrap();
        assert_eq!(status.time, FOUNDED_AT);
        let anchor = status.anchor();
        let accounts = client
            .model_accounts(listed(&founder, anchor))
            .await
            .unwrap();
        let AccountsAnswer::Accounts { accounts, next, .. } = accounts else {
            panic!("{accounts:?}");
        };
        let names: Vec<&str> = accounts
            .iter()
            .map(|account| account.name.as_str())
            .collect();
        assert_eq!(names, ["signed-in"]);
        assert_eq!(next, None);
        let stranger = ed25519::PrivateKey::from_seed(STRANGER_SEED);
        let refused = client.model_accounts(listed(&stranger, anchor)).await;
        let Err(node_client::Error::Refused(refusal)) = refused else {
            panic!("a stranger lists no model accounts: {refused:?}");
        };
        assert_eq!(refusal.reason, reason::UNAUTHORIZED);
        seat.admin(&client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
}
