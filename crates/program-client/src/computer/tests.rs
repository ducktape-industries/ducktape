use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use abi::carrier::{self, halo, valset};
use abi::chain::Tip;
use abi::kernel::validators::Member;
use abi::{BlobId, Receipt};
use axum::Router;
use axum::body::Bytes;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::response::Response;
use axum::routing::{get, post};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
use node_client::wire::{
    Ask, Head, Located, Query, Served, Submit, Submitted, Tx, TxFind, TxFound, route,
};

use super::*;

type Key = Vec<u8>;

#[derive(Clone, Debug, PartialEq, BorshSerialize, BorshDeserialize, BorshSchema)]
enum Op {
    Leave,
    TakeOut { node: Key },
    Beside { key: Key },
}

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
enum Asked {
    Beside { key: Key },
}

#[derive(BorshSerialize, BorshSchema)]
enum Reply {
    Beside(Option<Key>),
}

/// The op both roles' programs took before a computer went out whole.
#[derive(Clone, Copy, Debug, PartialEq, BorshSerialize, BorshDeserialize, BorshSchema)]
enum Older {
    Leave,
}

#[derive(BorshSchema)]
#[allow(dead_code)]
struct Speaks<O, Q, R> {
    op: O,
    query: Q,
    reply: R,
}

const HALO: BlobId = BlobId::Sha256([1; 32]);
const VALSET: BlobId = BlobId::Sha256([2; 32]);

/// A closed network of the programs `halo` and `valset`, and every op it was sent with who signed it.
#[derive(Default)]
struct Network {
    older: bool,
    members: Vec<Key>,
    listed: Vec<Key>,
    said: Vec<(Key, Key)>,
    sent: Vec<(Key, String, Vec<u8>)>,
}

type Shared = Arc<Mutex<Network>>;

impl Network {
    fn status(&self) -> Status {
        let roles = [(role::HALO, "halo"), (role::VALIDATORS, "valset")];
        Status {
            network: "pond".to_owned(),
            time: 0,
            block_time_ms: 1,
            epoch_length: 64,
            height: self.sent.len() as u64,
            tip: [5; 32],
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: 0,
            genesis: [0; 32],
            roles: abi::Roles::declared(roles).unwrap(),
        }
    }

    fn programs(&self) -> BTreeMap<String, BlobId> {
        let answers_none_of_its_own = self.members.is_empty();
        match answers_none_of_its_own {
            true => BTreeMap::new(),
            false => [("halo".to_owned(), HALO), ("valset".to_owned(), VALSET)].into(),
        }
    }

    fn schema(&self, code: BlobId) -> Vec<u8> {
        let takes_out_whole = code == HALO && !self.older;
        let schema = match takes_out_whole {
            true => borsh::schema_container_of::<Speaks<Op, Asked, Reply>>(),
            false => borsh::schema_container_of::<Speaks<Older, Older, Older>>(),
        };
        abi::encode(&schema)
    }

    fn other_of(&self, key: &Key) -> Option<Key> {
        let said = |by: &Key, of: &Key| self.said.contains(&(by.clone(), of.clone()));
        let mut others = self.said.iter().map(|(_, of)| of);
        let other = others.find(|other| said(key, other) && said(other, key));
        other.cloned()
    }

    fn answers(&self, target: &str, payload: &[u8]) -> Vec<u8> {
        if target == "halo" {
            let Asked::Beside { key } = abi::decode(payload).unwrap();
            return abi::encode(&Reply::Beside(self.other_of(&key)));
        }
        let member = |key: &Key| Member {
            key: key.clone(),
            address: None,
            halo: String::new(),
        };
        let answer = match abi::decode(payload).unwrap() {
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
            read => panic!("{read:?} says nothing of what a network holds of a computer"),
        };
        abi::encode(&answer)
    }

    fn takes(&mut self, signer: Key, target: String, payload: Vec<u8>) {
        let of_valset = target == "valset";
        let op = match of_valset || self.older {
            true => abi::decode(&payload).map(|Older::Leave| Op::Leave),
            false => abi::decode(&payload),
        };
        match op.unwrap() {
            Op::Leave if of_valset => self.members.retain(|member| *member != signer),
            Op::Leave => self.listed.retain(|listed| *listed != signer),
            Op::TakeOut { node } => {
                let whole = [self.other_of(&node), Some(node)];
                let is_of_it = |key: &Key| whole.iter().flatten().any(|of_it| of_it == key);
                self.members.retain(|member| !is_of_it(member));
                self.listed.retain(|listed| !is_of_it(listed));
            }
            Op::Beside { key } => self.said.push((signer.clone(), key)),
        }
        self.sent.push((signer, target, payload));
    }

    fn found(&self, asked: TxFind) -> TxFound {
        let tx = Tx {
            hash: asked.hash,
            signer: Vec::new(),
            anchor: Tip {
                height: 0,
                id: [5; 32],
            },
            target: "halo".to_owned(),
            size: 0,
            payload: None,
            receipt: Some(Receipt {
                program: "halo".to_owned(),
                outcome: Outcome::Applied { output: Vec::new() },
                events: Vec::new(),
                nested: Vec::new(),
            }),
        };
        let located = Located {
            height: self.sent.len() as u64,
            position: 0,
            time: 1,
            tx,
        };
        TxFound {
            located: Some(located),
            covers: None,
        }
    }
}

async fn heads(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|mut socket| async move {
        let head = Head {
            height: 1,
            id: [5; 32],
            time: 1,
        };
        let head = Message::Binary(abi::encode(&head).into());
        let _ = socket.send(head).await;
        let _ = socket.recv().await;
    })
}

async fn serves(network: &Shared) -> Client {
    let [status, programs, schemas, asked, taken, found] = [(); 6].map(|()| network.clone());
    let schemas = move |body: Bytes| async move {
        let codes: Vec<(BlobId, String)> = abi::decode(&body).unwrap();
        let network = schemas.lock().unwrap();
        let schema = |(code, _): (BlobId, String)| Some(network.schema(code));
        let served = codes.into_iter().map(|code| abi::encode(&schema(code)));
        abi::encode(&served.map(Served::Held).collect::<Vec<Served>>())
    };
    let answers = move |body: Bytes| async move {
        let query: Query = abi::decode(&body).unwrap();
        let Ask::Signed(frame) = query.ask else {
            panic!("a closed network answers its own keys alone");
        };
        let body = Frame::decode(&frame).unwrap().body;
        let answer = asked.lock().unwrap().answers(&body.target, &body.payload);
        abi::encode(&answer)
    };
    let takes = move |body: Bytes| async move {
        let submit: Submit = abi::decode(&body).unwrap();
        let body = Frame::decode(&submit.frame).unwrap().body;
        let mut network = taken.lock().unwrap();
        network.takes(body.signer, body.target, body.payload);
        abi::encode(&Submitted::Pooled)
    };
    let finds = move |body: Bytes| async move {
        let found = found.lock().unwrap().found(abi::decode(&body).unwrap());
        abi::encode(&found)
    };
    let status = move || async move { abi::encode(&status.lock().unwrap().status()) };
    let programs = move || async move { abi::encode(&programs.lock().unwrap().programs()) };
    let routes = Router::new()
        .route(route::STATUS, get(status))
        .route(route::PROGRAMS, get(programs))
        .route(route::BLOBS_SECTIONS, post(schemas))
        .route(route::QUERY, post(answers))
        .route(route::SUBMIT, post(takes))
        .route(route::TX_FIND, post(finds))
        .route(route::HEADS, get(heads));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
    Client::new(format!("http://{at}"))
}

/// A computer that keeps the chain of a network of its own node's seat and its own halo's place on the list.
struct Computer {
    dir: tempfile::TempDir,
    node: PrivateKey,
    halo: PrivateKey,
    network: Shared,
    client: Client,
}

impl Computer {
    async fn of(older: bool) -> Computer {
        let [node, halo] = [3, 4].map(PrivateKey::from_seed);
        let network = Arc::new(Mutex::new(Network {
            older,
            members: vec![public(&node)],
            listed: vec![public(&halo)],
            ..Network::default()
        }));
        Computer {
            dir: tempfile::tempdir().unwrap(),
            client: serves(&network).await.asking_as(node.clone()),
            node,
            halo,
            network,
        }
    }

    fn speaker(&self) -> Speaker<'_> {
        Speaker {
            dir: self.dir.path(),
            client: &self.client,
            name: "test",
        }
    }

    async fn pairs(&self) -> bool {
        let paired = self.speaker().pairs(&self.node, &self.halo).await;
        paired.unwrap()
    }

    async fn goes_out(&self) -> Option<u64> {
        let out = self.speaker().takes_out(&[&self.node, &self.halo]).await;
        out.unwrap()
    }

    /// What the network was sent since `after` ops, each as (signer, program, op).
    fn sent(&self, after: usize) -> Vec<(Key, String, Vec<u8>)> {
        self.network.lock().unwrap().sent[after..].to_vec()
    }

    fn is_out(&self) -> bool {
        let network = self.network.lock().unwrap();
        network.members.is_empty() && network.listed.is_empty()
    }
}

fn public(key: &PrivateKey) -> Key {
    key.public_key().as_ref().to_vec()
}

fn by(signer: &PrivateKey, program: &str, op: &impl BorshSerialize) -> (Key, String, Vec<u8>) {
    (public(signer), program.to_owned(), abi::encode(op))
}

fn whole(key: &PrivateKey) -> Op {
    Op::TakeOut { node: public(key) }
}

#[tokio::test]
async fn each_key_says_once_that_the_other_is_of_its_computer_and_then_one_op_takes_out_both() {
    let computer = Computer::of(false).await;
    let (node, halo) = (&computer.node, &computer.halo);
    assert!(computer.pairs().await);
    assert!(computer.pairs().await);
    let beside = |other| Op::Beside { key: public(other) };
    let said = [
        by(halo, "halo", &beside(node)),
        by(node, "halo", &beside(halo)),
    ];
    assert_eq!(computer.sent(0), said);
    assert_eq!(computer.goes_out().await, Some(3));
    assert_eq!(computer.sent(2), [by(node, "halo", &whole(node))]);
    assert!(computer.is_out());
    assert_eq!(computer.goes_out().await, None);
}

#[tokio::test]
async fn a_computer_whose_keys_never_said_so_goes_out_by_each_of_them() {
    let computer = Computer::of(false).await;
    let (node, halo) = (&computer.node, &computer.halo);
    assert_eq!(computer.goes_out().await, Some(2));
    let sent = [node, halo].map(|key| by(key, "halo", &whole(key)));
    assert_eq!(computer.sent(0), sent);
    assert!(computer.is_out());
}

#[tokio::test]
async fn under_an_older_halo_program_each_key_gives_up_what_it_holds() {
    let computer = Computer::of(true).await;
    let (node, halo) = (&computer.node, &computer.halo);
    assert!(!computer.pairs().await);
    assert_eq!(computer.goes_out().await, Some(2));
    let sent = [
        by(node, "valset", &Older::Leave),
        by(halo, "halo", &Older::Leave),
    ];
    assert_eq!(computer.sent(0), sent);
    assert!(computer.is_out());
}
