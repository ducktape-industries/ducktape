//! The crosspond relay between two networks over halo: packets land there and their settled rows
//! land here with proofs that hold under there's crosspond root, the low-water mark crosses proven,
//! and the headers and proofs pass the crosspond light client across validator changes and restarts.
mod support;
use noded::DescriptorChain as _;
use support::Client;

use std::net::{IpAddr, SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use abi::role::crosspond::{
    CertificateKind, Header, Link, Op, Packet, Proven, ProvenAck, Query, Receipt, Reply,
    commitment_key, low_key, settled_key,
};
use abi::role::{self, halo, validators};
use abi::{NetworkId, Outcome, Root, reason};
use commonware_cryptography::{Digestible as _, Hasher as _, Sha256, Signer as _, ed25519};
use commonware_runtime::{Runner as _, tokio};
use fixture_crosspond::{Settle, acked_key, header_key, lowered_key, proven_key, receipt_key};
use fixture_wasm::{
    ACCESS, AWAITS, BLOBS, CROSSPOND, EGRESS, HALO, IDENTITY, PROBE, PROGRAMS, RELAY, SCHEDULER,
    VALSET,
};
use futures::StreamExt as _;
use node::Frame;
use noded::wire::Admin;
use noded::{HaloConfig, Listeners, LoadConfig, Logs, Workspace};
use programs_sdk::{MockChain, MockHost, Origin, Roles, Scheme};

const TIME: u64 = 1_700_000_000;
const EPOCH_LENGTH: u64 = 4;
const BLOCK_TIME_MS: u64 = 250;
const MEMBER_CAP: u32 = 4;
const PUTTER_SEED: u64 = 21;
const PUTTER_ACCOUNT: u64 = 1;
const HERE: &str = "here";
const THERE: &str = "there";
const PROGRAM: &str = "crosspond";

fn runner(dir: &Path) -> tokio::Runner {
    tokio::Runner::new(tokio::Config::new().with_storage_directory(dir))
}

fn outbound_ip() -> IpAddr {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").expect(
        "a seat registers its halo at this host's outbound address, so the host needs a route",
    );
    socket.local_addr().unwrap().ip()
}

fn listeners() -> Listeners {
    let tcp = || TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = || UdpSocket::bind((outbound_ip(), 0)).unwrap();
    Listeners {
        p2p: tcp(),
        http: tcp(),
        tls: Some(tcp()),
        halo: udp(),
        live: Some(udp()),
    }
}

fn id_of(network: &str) -> NetworkId {
    node::Block::genesis(network.as_bytes(), TIME).digest().0
}

struct Seat {
    network: &'static str,
    workspace: Workspace,
    identity: ed25519::PrivateKey,
    p2p: SocketAddr,
    http: SocketAddr,
    halo: SocketAddr,
    address: String,
    held: std::sync::Mutex<Option<Listeners>>,
}

struct Live {
    client: Client,
    thread: JoinHandle<()>,
}

impl Seat {
    fn new(root: &Path, network: &'static str) -> Seat {
        Seat::named(root, network, network)
    }

    fn named(root: &Path, network: &'static str, name: &str) -> Seat {
        let workspace = Workspace::at(root.join(name));
        let identity = runner(&workspace.runtime_dir()).start({
            let workspace = workspace.clone();
            |mut context| async move { workspace.identity_or_create(&mut context).unwrap() }
        });
        let held = listeners();
        let p2p = held.p2p.local_addr().unwrap();
        Seat {
            network,
            workspace,
            identity,
            p2p,
            http: held.http.local_addr().unwrap(),
            halo: held.halo.local_addr().unwrap(),
            address: format!("tcp://localhost:{}", p2p.port()),
            held: std::sync::Mutex::new(Some(held)),
        }
    }

    fn key(&self) -> Vec<u8> {
        self.identity.public_key().as_ref().to_vec()
    }

    fn found(&self, root: &Path) {
        found(root, &[self], EPOCH_LENGTH);
    }

    fn init(&self, founding: &Path) {
        runner(&self.workspace.runtime_dir()).start(|context| async move {
            noded::init(context, &self.workspace, founding, &self.halo.to_string())
                .await
                .unwrap();
        });
    }

    fn rebound(&self) -> Listeners {
        let fresh = listeners();
        Listeners {
            p2p: TcpListener::bind(self.p2p).unwrap(),
            http: TcpListener::bind(self.http).unwrap(),
            halo: UdpSocket::bind(self.halo).unwrap(),
            ..fresh
        }
    }

    fn egress(&self, text: &str) {
        std::fs::write(self.workspace.dir().join("egress.toml"), text).unwrap();
    }

    fn start(&self) -> Live {
        let (ready, started) = mpsc::channel();
        let workspace = self.workspace.clone();
        let held = self.held.lock().unwrap().take();
        let bound = held.unwrap_or_else(|| self.rebound());
        let thread = std::thread::spawn(move || {
            runner(&workspace.runtime_dir()).start(|context| async move {
                let logs = Logs::install("info").unwrap();
                let cadence = workspace
                    .descriptor()
                    .unwrap()
                    .cadence(consensus::Timeouts::default())
                    .unwrap();
                let running = noded::run_on(
                    context,
                    &workspace,
                    logs,
                    bound,
                    HaloConfig::default(),
                    LoadConfig::default(),
                    cadence,
                )
                .await
                .unwrap();
                ready.send((running.http, running.daemon.clone())).unwrap();
                running.stopped(std::future::pending()).await.unwrap();
            });
        });
        let (http, daemon) = started.recv().unwrap();
        Live {
            client: Client::from((format!("http://{http}"), daemon)),
            thread,
        }
    }

    async fn signed(
        &self,
        client: &Client,
        key: &ed25519::PrivateKey,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        let anchor = client.status().await.unwrap().anchor();
        Frame::sign(key, self.network.as_bytes(), anchor, None, target, payload)
    }

    async fn applied(&self, client: &Client, target: &str, payload: Vec<u8>) -> Vec<u8> {
        self.landed(client, target, payload).await.1
    }

    async fn landed(&self, client: &Client, target: &str, payload: Vec<u8>) -> (u64, Vec<u8>) {
        let putter = ed25519::PrivateKey::from_seed(PUTTER_SEED);
        let frame = self.signed(client, &putter, target, payload).await;
        let (height, receipt) = client.land(&frame).await.unwrap();
        let Outcome::Applied { output } = receipt.outcome else {
            panic!("{target} refused the frame: {receipt:?}");
        };
        (height, output)
    }

    async fn stop(&self, client: &Client) {
        let frame = self
            .signed(
                client,
                &self.identity,
                noded::wire::ADMIN,
                abi::encode(&Admin::Shutdown),
            )
            .await;
        client.admin(frame.encode()).await.unwrap();
    }
}

fn found(root: &Path, seats: &[&Seat], epoch_length: u64) {
    let founding = founding(root, seats, epoch_length);
    for seat in seats {
        seat.init(&founding);
    }
}

fn founding(root: &Path, seats: &[&Seat], epoch_length: u64) -> PathBuf {
    let network = seats[0].network;
    let files = [
        ("programs", PROGRAMS),
        ("valset", VALSET),
        ("relay", RELAY),
        ("probe", PROBE),
        ("identity", IDENTITY),
        ("blobs", BLOBS),
        ("awaits", AWAITS),
        ("halo", HALO),
        ("access", ACCESS),
        ("egress", EGRESS),
        ("scheduler", SCHEDULER),
        (PROGRAM, CROSSPOND),
    ];
    for (name, code) in files {
        std::fs::write(root.join(format!("{name}.wasm")), code).unwrap();
    }
    let lanes = vec![
        halo::Founded {
            name: blob::contract::LANE.to_owned(),
            cap: halo::Class::Critical,
            pinned: true,
        },
        halo::Founded {
            name: live_wire::LANE.to_owned(),
            cap: halo::Class::Client,
            pinned: false,
        },
        halo::Founded {
            name: "ducktape/crosspond".to_owned(),
            cap: halo::Class::Member,
            pinned: false,
        },
    ];
    std::fs::write(
        root.join("halo.params"),
        abi::encode(&halo::Genesis { lanes, codes: Vec::new() }),
    )
    .unwrap();
    let putter = ed25519::PrivateKey::from_seed(PUTTER_SEED);
    let holders = vec![(putter.public_key().as_ref().to_vec(), PUTTER_ACCOUNT)];
    std::fs::write(root.join("holders.bin"), abi::encode(&holders)).unwrap();
    std::fs::write(
        root.join("params.bin"),
        abi::encode(&Vec::<fixture_probe::Step>::new()),
    )
    .unwrap();
    std::fs::write(root.join("crosspond.params"), abi::encode(&id_of(network))).unwrap();
    let validators: String = seats
        .iter()
        .map(|seat| {
            format!(
                "[[validators]]\nkey = \"{}\"\naddress = \"{}\"\nhalo = \"{}\"\n",
                hex::encode(seat.key()),
                seat.address,
                seat.halo
            )
        })
        .collect();
    let text = format!(
        "network = \"{network}\"\ntime = {TIME}\nepoch_length = {epoch_length}\n\
         block_time_ms = {BLOCK_TIME_MS}\nmember_cap = {MEMBER_CAP}\n{validators}\
         [[programs]]\nid = \"programs\"\ncode = \"programs.wasm\"\nroles = [\"programs\"]\n\
         [[programs]]\nid = \"valset\"\ncode = \"valset.wasm\"\nroles = [\"validators\"]\n\
         [[programs]]\nid = \"identity\"\ncode = \"identity.wasm\"\nparams = \"holders.bin\"\n\
         roles = [\"identity\"]\n\
         [[programs]]\nid = \"blobs\"\ncode = \"blobs.wasm\"\nroles = [\"blobs\"]\n\
         [[programs]]\nid = \"ping\"\ncode = \"relay.wasm\"\n\
         [[programs]]\nid = \"probe\"\ncode = \"probe.wasm\"\nparams = \"params.bin\"\n\
         [[programs]]\nid = \"awaits\"\ncode = \"awaits.wasm\"\nroles = [\"awaits\"]\n\
         [[programs]]\nid = \"halo\"\ncode = \"halo.wasm\"\nparams = \"halo.params\"\n\
         roles = [\"halo\"]\n\
         [[programs]]\nid = \"access\"\ncode = \"access.wasm\"\nroles = [\"access\"]\n\
         [[programs]]\nid = \"egress\"\ncode = \"egress.wasm\"\nroles = [\"egress\"]\n\
         [[programs]]\nid = \"scheduler\"\ncode = \"scheduler.wasm\"\nroles = [\"scheduler\"]\n\
         [[programs]]\nid = \"{PROGRAM}\"\ncode = \"{PROGRAM}.wasm\"\n\
         params = \"crosspond.params\"\nroles = [\"crosspond\"]\n"
    );
    let path = root.join("genesis.toml");
    std::fs::write(&path, text).unwrap();
    path
}

fn linked(name: &str, network: &NetworkId, halo: SocketAddr) -> String {
    format!(
        "[crosspond.{name}]\nnetwork = \"{}\"\nhalo = \"{halo}\"\n",
        hex::encode(network)
    )
}

fn open(seat: &Seat) -> Op {
    opening(&[seat], EPOCH_LENGTH)
}

fn opening(seats: &[&Seat], epoch_length: u64) -> Op {
    Op::Open {
        network: id_of(seats[0].network),
        name: seats[0].network.to_owned(),
        epoch_length,
        epoch: 0,
        kind: CertificateKind::Ed25519SimplexFinalize,
        validators: seats.iter().map(|seat| seat.key()).collect(),
    }
}

fn send(to: &NetworkId, port: &str, op: &[u8]) -> Op {
    Op::Send {
        to: *to,
        port: port.to_owned(),
        op: op.to_vec(),
        deadline: None,
    }
}

async fn held<T: borsh::BorshDeserialize>(client: &Client, program: &str, key: &[u8]) -> T {
    let mut changes = client.changes(program).await.unwrap();
    loop {
        let value = client.state_value(program, key).await.unwrap();
        if let Some(bytes) = value {
            return abi::decode(&bytes).unwrap();
        }
        changes.next().await.unwrap().unwrap();
    }
}

fn client_runtime() -> ::tokio::runtime::Runtime {
    ::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn a_packet_relayed_over_halo_lands_there_and_its_proven_ack_lands_here() {
    let (here_dir, there_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let here = Seat::new(here_dir.path(), HERE);
    let there = Seat::new(there_dir.path(), THERE);
    here.found(here_dir.path());
    there.found(there_dir.path());
    let (here_id, there_id) = (id_of(HERE), id_of(THERE));
    here.egress(&linked(THERE, &there_id, there.halo));
    there.egress(&linked(HERE, &here_id, here.halo));
    let (near, far) = (here.start(), there.start());
    let runtime = client_runtime();
    let landed = runtime.block_on(async {
        let (a, b) = (&near.client, &far.client);
        here.applied(a, PROGRAM, abi::encode(&open(&there))).await;
        let first = here
            .applied(a, PROGRAM, abi::encode(&send(&there_id, PROGRAM, b"hello")))
            .await;
        let second = here
            .applied(a, PROGRAM, abi::encode(&send(&there_id, "later", b"wait")))
            .await;
        assert_eq!(
            (
                abi::decode::<u64>(&first).unwrap(),
                abi::decode::<u64>(&second).unwrap()
            ),
            (1, 2)
        );
        let owed = [
            outbound(a, &there_id, 1).await,
            outbound(a, &there_id, 2).await,
        ];

        there.applied(b, PROGRAM, abi::encode(&open(&here))).await;
        let settled = async {
            let proven: Proven = held(b, PROGRAM, &proven_key(&here_id, 2)).await;
            assert_eq!(proven.packet.op, b"wait");
            let settle = Settle {
                from: here_id,
                seq: 2,
                output: b"waited".to_vec(),
            };
            there
                .applied(b, PROGRAM, fixture_crosspond::settle(&settle))
                .await;
        };
        settled.await;
        let acked = acks(a, &there_id, 2).await;
        let results: Vec<(u64, Result<Vec<u8>, abi::Refusal>)> = acked
            .iter()
            .map(|(_, ack)| (ack.settled.seq, ack.settled.result.clone()))
            .collect();
        assert_eq!(
            results,
            [(1, Ok(b"hello".to_vec())), (2, Ok(b"waited".to_vec()))]
        );
        for ((epoch, ack), packet) in acked.iter().zip(&owed) {
            let header: Header = held(a, PROGRAM, &header_key(&there_id, *epoch)).await;
            let root = trusted_root(&there, header);
            assert_eq!(binding(ack, packet, &root), Ok(()));
        }

        let link_key = fixture_crosspond::link_key(&here_id);
        let link = b.state_value(PROGRAM, &link_key).await.unwrap();
        let link: Link = abi::decode(&link.unwrap()).unwrap();
        let last = link.header.expect("the relay landed a header");
        let mut headers = Vec::new();
        for height in 0..=last {
            let kept = b.state_value(PROGRAM, &header_key(&here_id, height)).await;
            let landed = kept
                .unwrap()
                .map(|header| (height, abi::decode(&header).unwrap()));
            headers.extend(landed);
        }
        let mut proven = Vec::new();
        for seq in [1, 2] {
            let each: Proven = held(b, PROGRAM, &proven_key(&here_id, seq)).await;
            proven.push(each);
        }
        here.stop(a).await;
        there.stop(b).await;
        (headers, proven)
    });
    near.thread.join().unwrap();
    far.thread.join().unwrap();
    let (headers, proven) = landed;
    let receipts = light_client(&here, headers, proven);
    let unported: Vec<(u64, String)> = receipts
        .into_iter()
        .map(|Receipt { seq, result }| {
            let refusal = result.expect("a packet the light client took has a receipt");
            (seq, refusal.expect_err("no port is open").reason)
        })
        .collect();
    let unauthorized = reason::UNAUTHORIZED.to_owned();
    assert_eq!(unported, [(1, unauthorized.clone()), (2, unauthorized)]);
}

fn verify(scheme: Scheme, key: &[u8], namespace: &[u8], message: &[u8], signature: &[u8]) -> bool {
    match scheme {
        Scheme::Ed25519 => keyscheme::KeyScheme::Ed25519.verify(key, namespace, message, signature),
        _ => false,
    }
}

fn light_chain(opened: &Op) -> MockChain {
    light_chain_at(&id_of(THERE), opened)
}

fn light_chain_at(home: &NetworkId, opened: &Op) -> MockChain {
    let roles: Roles = MockHost::roles()
        .iter()
        .map(|(role, program)| (role.to_owned(), program.clone()))
        .chain([(role::CROSSPOND.to_owned(), PROGRAM.to_owned())])
        .collect();
    let validators = roles.get(role::VALIDATORS).unwrap().clone();
    let mut chain = MockChain::founded(roles);
    let seated = chain.seat_awaiting::<crosspond::Crosspond>(PROGRAM);
    seated.borrow_mut().verifier = Some(Box::new(verify));
    chain.init(PROGRAM, home).unwrap();
    chain
        .submit(Origin::Program(validators), PROGRAM, opened)
        .unwrap();
    chain
}

fn relayed(chain: &MockChain, op: Op) -> Result<Vec<u8>, programs_sdk::Error> {
    chain.submit(Origin::Signed(b"a relay".to_vec()), PROGRAM, &op)
}

fn receipts(chain: &MockChain) -> Vec<Receipt> {
    let asked = Query::Receipts {
        from: id_of(HERE),
        after: 0,
    };
    match chain.query(PROGRAM, &asked).unwrap() {
        Reply::Receipts(receipts) => receipts,
        other => panic!("crosspond answered Receipts with {other:?}"),
    }
}

fn light_client(here: &Seat, headers: Vec<(u64, Header)>, mut proven: Vec<Proven>) -> Vec<Receipt> {
    let chain = light_chain(&open(here));
    let here_id = id_of(HERE);
    for (epoch, header) in headers {
        let header = Op::Header {
            from: here_id,
            header,
        };
        relayed(&chain, header).unwrap();
        proven.retain(|each| {
            let deliver = Op::DeliverProven {
                from: here_id,
                height: epoch,
                header: None,
                low: None,
                packets: vec![each.clone()],
            };
            relayed(&chain, deliver).is_err()
        });
    }
    assert!(
        proven.is_empty(),
        "each proven packet binds under a header the far chain took"
    );
    receipts(&chain)
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::hash(&[bytes]).0
}

async fn acks(client: &Client, from: &NetworkId, last: u64) -> Vec<(u64, ProvenAck)> {
    let mut acks = Vec::new();
    for seq in 1..=last {
        acks.push(held(client, PROGRAM, &acked_key(from, seq)).await);
    }
    acks
}

async fn outbound(client: &Client, to: &NetworkId, seq: u64) -> Packet {
    held(client, PROGRAM, &commitment_key(to, seq)).await
}

fn trusted_root(there: &Seat, header: Header) -> Root {
    let chain = light_chain_at(&id_of(HERE), &open(there));
    let taken = relayed(
        &chain,
        Op::Header {
            from: id_of(THERE),
            header: header.clone(),
        },
    );
    assert!(
        taken.is_ok(),
        "the light client took the acks' header: {taken:?}"
    );
    let opened: Vec<&str> = header
        .roots
        .iter()
        .map(|(_, opened)| opened.program.as_str())
        .collect();
    assert_eq!(
        opened,
        ["$network", PROGRAM],
        "the header opens no other program"
    );
    header
        .roots
        .iter()
        .find(|(_, opened)| opened.program == PROGRAM)
        .map(|(_, opened)| opened.root)
        .expect("the header carries there's crosspond root")
}

#[derive(Debug, PartialEq, Eq)]
enum Unbound {
    Source,
    Destination,
    Seq,
    Packet,
    Proof,
}

fn binding(ack: &ProvenAck, owed: &Packet, root: &Root) -> Result<(), Unbound> {
    let ProvenAck { settled, proof } = ack;
    if settled.source != owed.source {
        return Err(Unbound::Source);
    }
    if settled.destination != owed.destination {
        return Err(Unbound::Destination);
    }
    if settled.seq != owed.seq {
        return Err(Unbound::Seq);
    }
    if settled.packet != sha256(&abi::encode(owed)) {
        return Err(Unbound::Packet);
    }
    let proven = state::OpProof {
        location: proof.location,
        proof: proof.proof.clone(),
    };
    let key = settled_key(&settled.source, settled.seq);
    match state::holds(root, &proven, &key, &abi::encode(settled)) {
        true => Ok(()),
        false => Err(Unbound::Proof),
    }
}

fn low_client(
    here: &Seat,
    epoch: u64,
    header: Header,
    low: abi::role::crosspond::ProvenLow,
) -> Result<Vec<u8>, programs_sdk::Error> {
    let chain = light_chain(&open(here));
    let here_id = id_of(HERE);
    relayed(
        &chain,
        Op::Header {
            from: here_id,
            header,
        },
    )
    .unwrap();
    relayed(
        &chain,
        Op::DeliverProven {
            from: here_id,
            height: epoch,
            header: None,
            low: Some(low),
            packets: Vec::new(),
        },
    )
}

#[test]
fn the_low_water_mark_crosses_proven_and_drops_the_rows_below_it_there() {
    let (here_dir, there_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let here = Seat::new(here_dir.path(), HERE);
    let there = Seat::new(there_dir.path(), THERE);
    here.found(here_dir.path());
    there.found(there_dir.path());
    let (here_id, there_id) = (id_of(HERE), id_of(THERE));
    let runtime = client_runtime();
    here.egress(&linked(THERE, &there_id, there.halo));
    there.egress(&linked(HERE, &here_id, here.halo));
    let (near, far) = (here.start(), there.start());
    let (lowered, header) = runtime.block_on(async {
        let (a, b) = (&near.client, &far.client);
        here.applied(a, PROGRAM, abi::encode(&open(&there))).await;
        there.applied(b, PROGRAM, abi::encode(&open(&here))).await;
        for op in [b"one".as_slice(), b"two"] {
            here.applied(a, PROGRAM, abi::encode(&send(&there_id, PROGRAM, op)))
                .await;
        }
        acks(a, &there_id, 2).await;
        here.applied(a, PROGRAM, fixture_crosspond::low(&there_id, 3))
            .await;
        here.applied(a, PROGRAM, abi::encode(&send(&there_id, PROGRAM, b"three")))
            .await;
        let (epoch, low): (u64, abi::role::crosspond::ProvenLow) =
            held(b, PROGRAM, &lowered_key(&here_id, 3)).await;
        for seq in [1, 2] {
            let receipt = b.state_value(PROGRAM, &receipt_key(&here_id, seq)).await;
            assert_eq!(
                receipt.unwrap(),
                None,
                "packet {seq} is below the proven mark"
            );
            let settled = b.state_value(PROGRAM, &settled_key(&here_id, seq)).await;
            assert_eq!(
                settled.unwrap(),
                None,
                "packet {seq} is below the proven mark"
            );
        }
        let header: Header = held(b, PROGRAM, &header_key(&here_id, epoch)).await;
        here.stop(a).await;
        there.stop(b).await;
        ((epoch, low), header)
    });
    near.thread.join().unwrap();
    far.thread.join().unwrap();
    let (epoch, low) = lowered;
    assert_eq!(low.n, 3);
    let held = state::holds(
        &header
            .roots
            .iter()
            .find(|(_, opened)| opened.program == PROGRAM)
            .map(|(_, opened)| opened.root)
            .unwrap(),
        &state::OpProof {
            location: low.proof.location,
            proof: low.proof.proof.clone(),
        },
        &low_key(&there_id, 3),
        &[],
    );
    assert!(held);
    assert!(low_client(&here, epoch, header.clone(), low.clone()).is_ok());
    let raised = abi::role::crosspond::ProvenLow { n: 4, ..low };
    let refused = low_client(&here, epoch, header, raised).unwrap_err();
    assert_eq!(refused.code, reason::INVALID_INPUT);
}

const TURNING: u64 = 16;

fn first_of(epoch: u64) -> u64 {
    epoch * TURNING
}

fn epoch_of(height: u64) -> u64 {
    height / TURNING
}

async fn reach(client: &Client, height: u64) -> u64 {
    let mut blocks = client.changes(host::RECENT).await.unwrap();
    loop {
        let tip = client.status().await.unwrap().height;
        if tip >= height {
            return tip;
        }
        blocks.next().await.unwrap().unwrap();
    }
}

async fn vote(seat: &Seat, client: &Client, motion: validators::Motion) -> u64 {
    let op = validators::Op::Vote(motion);
    seat.landed(client, "valset", abi::encode(&op)).await.0
}

async fn link_there(client: &Client) -> Link {
    let key = fixture_crosspond::link_key(&id_of(HERE));
    let link = client.state_value(PROGRAM, &key).await.unwrap();
    abi::decode(&link.unwrap()).unwrap()
}

fn stopped(seat: &Seat, live: Live, runtime: &::tokio::runtime::Runtime) {
    runtime.block_on(seat.stop(&live.client));
    live.thread.join().unwrap();
}

struct Crossed {
    headers: Vec<(u64, Header)>,
    delivered: Vec<Proven>,
}

#[test]
fn packets_cross_once_in_order_while_the_validators_turn_over_and_the_relay_restarts() {
    let (here_dir, there_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let seats: Vec<Seat> = ["a", "b", "c"]
        .into_iter()
        .map(|name| Seat::named(here_dir.path(), HERE, name))
        .collect();
    let (a, b, c) = (&seats[0], &seats[1], &seats[2]);
    let there = Seat::new(there_dir.path(), THERE);
    found(here_dir.path(), &[a, b, c], TURNING);
    there.found(there_dir.path());
    let (here_id, there_id) = (id_of(HERE), id_of(THERE));
    c.egress(&linked(THERE, &there_id, there.halo));
    there.egress(&linked(HERE, &here_id, c.halo));
    let (live_a, live_b, live_c, far) = (a.start(), b.start(), c.start(), there.start());
    let runtime = client_runtime();
    let t = far.client.clone();

    let first = runtime.block_on(async {
        let r = &live_c.client;
        c.applied(r, PROGRAM, abi::encode(&open(&there))).await;
        let opened = opening(&[a, b, c], TURNING);
        there.applied(&t, PROGRAM, abi::encode(&opened)).await;
        c.applied(r, PROGRAM, abi::encode(&send(&there_id, PROGRAM, b"one")))
            .await;
        acks(r, &there_id, 1).await;
        link_there(&t)
            .await
            .header
            .expect("the relay landed a header")
    });

    runtime.block_on(async {
        let r = &live_c.client;
        let key = a.key();
        let voted = vote(c, r, validators::Motion::Remove { key }).await;
        reach(r, first_of(epoch_of(voted) + 1)).await;
    });
    stopped(a, live_a, &runtime);
    runtime.block_on(async {
        let r = &live_c.client;
        let key = b.key();
        let voted = vote(c, r, validators::Motion::Demote { key }).await;
        reach(r, first_of(epoch_of(voted) + 1)).await;
    });
    stopped(c, live_c, &runtime);
    let live_c = c.start();

    let second = runtime.block_on(async {
        let r = &live_c.client;
        c.applied(r, PROGRAM, abi::encode(&send(&there_id, PROGRAM, b"two")))
            .await;
        acks(r, &there_id, 2).await;
        link_there(&t)
            .await
            .header
            .expect("the relay landed a header")
    });

    let halted = runtime.block_on(async {
        let r = &live_c.client;
        let opens = epoch_of(r.status().await.unwrap().height) + 1;
        reach(r, first_of(opens)).await;
        let payload = abi::encode(&send(&there_id, PROGRAM, b"three"));
        let (sent, _) = c.landed(r, PROGRAM, payload).await;
        b.stop(&live_b.client).await;
        let key = b.key();
        let voted = vote(c, r, validators::Motion::Promote { key }).await;
        assert_eq!(epoch_of(sent), epoch_of(voted));
        let close = first_of(epoch_of(voted) + 1) - 1;
        assert_eq!(reach(r, close).await, close);
        close
    });
    live_b.thread.join().unwrap();
    stopped(c, live_c, &runtime);
    let live_c = c.start();
    let restarted = runtime.block_on(live_c.client.status()).unwrap().height;
    assert_eq!(restarted, halted);
    let live_b = b.start();

    let crossed = runtime.block_on(async {
        let r = &live_c.client;
        acks(r, &there_id, 3).await;
        let link = link_there(&t).await;
        let last = link.header.expect("the relay landed a header");
        assert!(last > second, "the third packet proves past the second");
        assert_eq!(link.next_in, 4);
        let mut headers = Vec::new();
        for height in first..=last {
            let key = header_key(&here_id, height);
            let kept = t.state_value(PROGRAM, &key).await.unwrap();
            let landed = kept.map(|header| (height, abi::decode(&header).unwrap()));
            headers.extend(landed);
        }
        let stepped: std::collections::BTreeSet<u64> = headers
            .iter()
            .map(|(height, _)| epoch_of(height + 1))
            .collect();
        let turned: std::collections::BTreeSet<u64> =
            (epoch_of(first + 1)..=epoch_of(second + 1)).collect();
        assert!(
            stepped.is_superset(&turned),
            "the relay landed a header in each epoch the set turned over in: {stepped:?}"
        );
        let mut delivered = Vec::new();
        for seq in [1, 2, 3] {
            let proven: Proven = held(&t, PROGRAM, &proven_key(&here_id, seq)).await;
            delivered.push(proven);
        }
        c.stop(r).await;
        b.stop(&live_b.client).await;
        there.stop(&t).await;
        Crossed { headers, delivered }
    });
    for live in [live_b, live_c, far] {
        live.thread.join().unwrap();
    }

    let opened = opening(&[a, b, c], TURNING);
    let chain = light_chain(&opened);
    let mut delivered = crossed.delivered.clone();
    for (height, header) in &crossed.headers {
        let header = header.clone();
        relayed(
            &chain,
            Op::Header {
                from: here_id,
                header,
            },
        )
        .unwrap();
        delivered.retain(|proven| {
            let deliver = Op::DeliverProven {
                from: here_id,
                height: *height,
                header: None,
                low: None,
                packets: vec![proven.clone()],
            };
            relayed(&chain, deliver).is_err()
        });
    }
    assert!(
        delivered.is_empty(),
        "each proven packet binds under a header the far chain took"
    );
    let unported: Vec<(u64, String)> = receipts(&chain)
        .into_iter()
        .map(|Receipt { seq, result }| {
            let refusal = result.expect("a packet the light client took has a receipt");
            (seq, refusal.expect_err("no port is open").reason)
        })
        .collect();
    let unauthorized = reason::UNAUTHORIZED.to_owned();
    assert_eq!(
        unported,
        [
            (1, unauthorized.clone()),
            (2, unauthorized.clone()),
            (3, unauthorized)
        ]
    );

    let leaping = light_chain(&opened);
    let header_of = |wanted: u64| {
        let found = crossed.headers.iter().find(|(height, _)| *height == wanted);
        found.map(|(_, header)| header.clone()).unwrap()
    };
    relayed(
        &leaping,
        Op::Header {
            from: here_id,
            header: header_of(first),
        },
    )
    .unwrap();
    let leapt = relayed(
        &leaping,
        Op::Header {
            from: here_id,
            header: header_of(second),
        },
    );
    assert_eq!(leapt.unwrap_err().code, reason::NOT_YET);
}
