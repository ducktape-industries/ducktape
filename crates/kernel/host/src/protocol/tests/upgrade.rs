//! A network founded at the oldest version applies every block through the vote that adopts the
//! current one and past later epoch closes, restarted or not. Before it, every scheme the last stable
//! reads, code that does not load and a waiter renamed; after it, limits voted and taken off.
use std::collections::BTreeMap;
use std::path::Path;

use abi::bulk::{self, Bulk};
use abi::kernel::awaits::Answer;
use abi::kernel::programs::Entry;
use abi::kernel::validators;
use abi::protocol::{Adoption, Beginning, LATEST, Upgrade, change_key};
use abi::role::reads::{self, Row};
use abi::session::{Event, Input, Log, Sent, Session, Tick};
use abi::version::Version;
use abi::{BlobId, CryptoOp, HashKind, HostOp, Outcome, Scan, Scheme, carrier, reason, role};
use commonware_cryptography::Digestible as _;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::{ANSWERS, Plan};
use fixture_halo as halo;
use fixture_oracle::{Ask, Op as Oracle};
use fixture_probe::Step;
use fixture_programs::Change;
use fixture_wasm::{
    AWAITER, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, ORACLE, PROBE, PROGRAMS, VALSET,
};

use crate::namespace::BOUNDS;
use crate::protocol::{
    self, Activation, CURRENT, Execution, OLDEST, Recovery, RulesBundle, governing,
};
use crate::{
    Block, BlockId, CODE_KIND, Error, Founding, Genesis, Host, Layer, Limits, PARKED, STATE_DIR,
    Submission, Tip, namespace,
};

pub(super) const NETWORK: &str = "net";
const SIGNER: &[u8] = b"signer";
pub(super) const TIME: u64 = 1_700_000_000;
const EPOCH: u64 = 4;
pub(super) const VOTED: u64 = 1;
const UNLOADABLE_SET: u64 = 3;
pub(super) const ACTIVE: u64 = 5;
const LIMITS_VOTED: u64 = 6;
const LIMITED: u64 = 8;
const LIMITS_TAKEN_OFF: u64 = 10;
const UNLIMITED: u64 = 12;
const LAST: u64 = 13;
const VOTED_MS: u64 = 250;
const MEMORY_BYTES: u64 = Limits::LEAST.memory_bytes;
const PAGES_PAST_IT: u32 = 1_024;
const PLAIN: &[u8] = b"plain";
const BULKED: &[u8] = b"bulked";
const VERIFIED: &[u8] = b"verified";
const NO_WASM: &[u8] = b"no wasm";
const CHAINED: u64 = 10;
const STRANDED: usize = 4;
const MOVER_ASKS: u64 = ACTIVE - 1;
const MOVER_TICKET: u64 = CHAINED + 1;
const MOVER_HEARS: u64 = ACTIVE + 2;
const MOVES: [(u64, &str, &str); 2] = [
    (VOTED, "mover", "owner/mover"),
    (ACTIVE, "owner/mover", "owner/moved"),
];

struct Chain {
    parked: u64,
    last_ticket: u64,
}

const CHAINS: [Chain; 2] = [
    Chain {
        parked: 2,
        last_ticket: CHAINED,
    },
    Chain {
        parked: ACTIVE,
        last_ticket: 2 * CHAINED + 2,
    },
];

struct AloneAcrossLimits {
    parked: u64,
    ticket: u64,
    answered: u64,
    told: &'static [u8],
}

const WAITS: [AloneAcrossLimits; 2] = [
    AloneAcrossLimits {
        parked: 2,
        ticket: 0,
        answered: 9,
        told: b"limited",
    },
    AloneAcrossLimits {
        parked: 10,
        ticket: 2 * CHAINED + 3,
        answered: 13,
        told: b"unlimited",
    },
];

const RESTARTS: [(u64, &str); 7] = [
    (VOTED, "voted"),
    (3, "epoch_closed"),
    (4, "epoch_opened"),
    (ACTIVE, "active"),
    (7, "limits_voted"),
    (11, "limits_taken_off"),
    (12, "later_epoch_opened"),
];

pub(super) type Ctx = deterministic::Context;

pub(super) fn founding(program: &str, code: &[u8], params: Vec<u8>, roles: &[&str]) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
    }
}

pub(super) fn genesis() -> Genesis {
    let halo = halo::Genesis { lanes: Vec::new() };
    Genesis {
        network: NETWORK.as_bytes().to_vec(),
        validators: vec![validators::Member {
            key: b"v1".to_vec(),
            address: Some("v1:1".into()),
            halo: "v1:1".into(),
        }],
        programs: vec![
            founding("programs", PROGRAMS, Vec::new(), &[role::PROGRAMS]),
            founding("valset", VALSET, Vec::new(), &[role::VALIDATORS]),
            founding(
                "identity",
                IDENTITY,
                abi::encode(&vec![(SIGNER.to_vec(), 1u64)]),
                &[role::IDENTITY],
            ),
            founding("blobs", BLOBS_PROGRAM, Vec::new(), &[role::BLOBS]),
            founding("awaits", AWAITS, Vec::new(), &[role::AWAITS]),
            founding("halo", HALO, abi::encode(&halo), &[role::HALO]),
            founding("probe", PROBE, abi::encode(&Vec::<Step>::new()), &[]),
            founding("awaiter", AWAITER, Vec::new(), &[]),
            founding("mover", AWAITER, Vec::new(), &[]),
            founding("oracle", ORACLE, Vec::new(), &[]),
            founding("spare", PROBE, abi::encode(&Vec::<Step>::new()), &[]),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: None,
        epoch_length: EPOCH,
        time: TIME,
        member_cap: 16,
        block_time_ms: std::num::NonZeroU64::MIN,
        founder: None,
        queries: validators::QueryPolicy::Signed,
    }
}

pub(super) fn genesis_id() -> BlockId {
    let beginning = Beginning {
        version: OLDEST,
        ..genesis().beginning()
    };
    chain_frame::block::Block::founded(NETWORK.as_bytes(), TIME, &beginning)
        .digest()
        .0
}

fn recovery() -> Recovery {
    let mut recovery = Recovery::founding(&genesis(), genesis_id()).unwrap();
    recovery.bundle = RulesBundle::Created(protocol::Founding {
        genesis: genesis_id(),
        epoch_length: EPOCH,
        version: OLDEST,
    });
    recovery
}

pub(super) fn block_id(height: u64) -> BlockId {
    if height == 0 {
        return genesis_id();
    }
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&height.to_be_bytes());
    id
}

pub(super) fn submission(height: u64, target: &str, payload: Vec<u8>) -> Submission {
    let anchored = height - 1;
    Submission {
        signer: SIGNER.to_vec(),
        anchor: Tip {
            height: anchored,
            id: block_id(anchored),
        },
        salt: Some(height),
        target: target.to_owned(),
        payload,
        client: None,
    }
}

fn set(key: &[u8], height: u64) -> Vec<u8> {
    abi::encode(&vec![Step::Op(HostOp::Set {
        key: key.to_vec(),
        value: abi::encode(&height),
    })])
}

fn verify_slh_dsa(height: u64) -> Vec<u8> {
    abi::encode(&vec![
        Step::Op(HostOp::Set {
            key: VERIFIED.to_vec(),
            value: abi::encode(&height),
        }),
        Step::Op(HostOp::Crypto(CryptoOp::Verify {
            scheme: Scheme::SlhDsaSha2_192s,
            key: vec![1; 48],
            namespace: Vec::new(),
            message: Vec::new(),
            signature: Vec::new(),
        })),
    ])
}

fn commit_with_slh_dsa() -> Vec<u8> {
    let sent = Sent {
        seq: 0,
        body: Vec::new(),
        scheme: Scheme::SlhDsaSha2_192s,
        key: vec![1; 48],
        proof: Vec::new(),
    };
    let log = Log {
        session: Session {
            program: "probe".into(),
            room: "room".into(),
        },
        code: BlobId::Sha256([1; 32]),
        from: 1,
        to: 1,
        snapshot: Vec::new(),
        present: Vec::new(),
        ticks: vec![Tick {
            tick: 1,
            inputs: vec![Input {
                account: 1,
                event: Event::Sent(sent),
            }],
            root: abi::Root([0; 32]),
        }],
    };
    abi::encode(&carrier::Act::Sessions(carrier::sessions::Act::Commit(log)))
}

pub(super) fn upgrade(from: u64) -> Vec<u8> {
    let adoption = Adoption {
        at: VOTED,
        upgrade: Upgrade {
            previous: Activation {
                version: from,
                from: 0,
            },
            next: Activation {
                version: CURRENT,
                from: ACTIVE,
            },
        },
    };
    let settings = BTreeMap::from([(validators::BLOCK_TIME_MS.to_owned(), abi::encode(&VOTED_MS))]);
    let motion = fixture_valset::Motion::Write {
        rows: vec![
            (change_key(ACTIVE), abi::encode(&adoption)),
            (LATEST.as_bytes().to_vec(), abi::encode(&ACTIVE)),
            (fixture_valset::SETTINGS.to_vec(), abi::encode(&settings)),
        ],
    };
    abi::encode(&fixture_valset::Op::Vote(motion))
}

fn limits() -> Option<Limits> {
    Some(Limits {
        memory_bytes: MEMORY_BYTES,
        ..Limits::default()
    })
}

fn vote(limits: Option<Limits>) -> Vec<u8> {
    let settings = BTreeMap::from([
        (validators::LIMITS.to_owned(), abi::encode(&limits)),
        (validators::BLOCK_TIME_MS.to_owned(), abi::encode(&VOTED_MS)),
    ]);
    let motion = fixture_valset::Motion::Write {
        rows: vec![(fixture_valset::SETTINGS.to_vec(), abi::encode(&settings))],
    };
    abi::encode(&fixture_valset::Op::Vote(motion))
}

fn asking(target: &str, ask: Vec<u8>) -> Vec<u8> {
    abi::encode(&Plan {
        target: target.to_owned(),
        acting: None,
        carried: false,
        asks: vec![ask],
        together: false,
        kept: 1_000,
        fail: false,
        spin: false,
    })
}

fn asks_to_read() -> Vec<u8> {
    let read = reads::Op::Read {
        target: "oracle".into(),
        query: Vec::new(),
    };
    asking(reads::PROGRAM, abi::encode(&read))
}

fn parks() -> Vec<u8> {
    asking("oracle", abi::encode(&Ask::Later))
}

fn waits_in_a_chain() -> Vec<u8> {
    (1..CHAINED).fold(parks(), |inner, _| asking("awaiter", inner))
}

fn answers(ticket: u64, told: &[u8]) -> Vec<u8> {
    let answer = Ok(told.to_vec());
    abi::encode(&Oracle::Answer { ticket, answer })
}

pub(super) fn code_of(body: &[u8]) -> BlobId {
    let framed = blob::frame(CODE_KIND, body).unwrap();
    blob::id_of(HashKind::Sha256, &framed).unwrap()
}

pub(super) fn put_unloadable() -> Vec<u8> {
    abi::encode(&vec![Step::Op(HostOp::BlobPutAlone {
        hash: HashKind::Sha256,
        kind: CODE_KIND.to_owned(),
        body: NO_WASM.to_vec(),
    })])
}

pub(super) fn set_unloadable() -> Vec<u8> {
    abi::encode(&Change::Set(Entry {
        program: "spare".into(),
        code: code_of(NO_WASM),
        params: Vec::new(),
    }))
}

fn left_waiting(height: u64) -> usize {
    let alone = WAITS
        .iter()
        .filter(|wait| (wait.parked..wait.answered).contains(&height));
    let stranded = CHAINS
        .iter()
        .filter(|chain| chain.parked < ACTIVE && height > chain.parked);
    let whole = CHAINS.iter().filter(|chain| chain.parked == height);
    let moving = match height {
        0..MOVER_ASKS => 0,
        MOVER_ASKS..MOVER_HEARS => 2,
        _ => 1,
    };
    moving + alone.count() + STRANDED * stranded.count() + CHAINED as usize * whole.count()
}

fn block(height: u64) -> Block {
    let bulk = Bulk {
        steps: vec![bulk::Step {
            target: "probe".to_owned(),
            payload: set(BULKED, height),
            fills: Vec::new(),
        }],
    };
    let mut submissions = vec![
        submission(height, "probe", set(PLAIN, height)),
        submission(height, bulk::PROGRAM, abi::encode(&bulk)),
        submission(
            height,
            "probe",
            abi::encode(&vec![Step::Grow(PAGES_PAST_IT)]),
        ),
        submission(height, "probe", verify_slh_dsa(height)),
        submission(height, carrier::PROGRAM, commit_with_slh_dsa()),
    ];
    match height {
        VOTED => {
            submissions.push(submission(height, "valset", upgrade(OLDEST)));
            submissions.push(submission(height, "probe", put_unloadable()));
        }
        UNLOADABLE_SET => submissions.push(submission(height, "programs", set_unloadable())),
        LIMITS_VOTED => submissions.push(submission(height, "valset", vote(limits()))),
        LIMITS_TAKEN_OFF => submissions.push(submission(height, "valset", vote(None))),
        _ => {}
    }
    for wait in WAITS {
        if height == wait.parked {
            submissions.push(submission(height, "awaiter", parks()));
        }
        if height == wait.answered {
            let answer = answers(wait.ticket, wait.told);
            submissions.push(submission(height, "oracle", answer));
        }
    }
    for chain in CHAINS {
        if height == chain.parked {
            submissions.push(submission(height, "awaiter", waits_in_a_chain()));
        }
        if height == chain.parked + 1 {
            let answer = answers(chain.last_ticket, b"A");
            submissions.push(submission(height, "oracle", answer));
        }
    }
    if height == MOVER_ASKS {
        submissions.push(submission(height, "owner/mover", parks()));
        submissions.push(submission(height, "owner/mover", asks_to_read()));
    }
    if height == MOVER_HEARS {
        let answer = answers(MOVER_TICKET, b"A");
        submissions.push(submission(height, "oracle", answer));
    }
    for (moves, from, to) in MOVES {
        if height == moves {
            let rename = Change::Rename {
                from: from.to_owned(),
                to: to.to_owned(),
            };
            submissions.push(submission(height, "programs", abi::encode(&rename)));
        }
    }
    Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    }
}

fn stored(host: &Host<Ctx>, key: &[u8]) -> Option<u64> {
    host.view(Layer::Confirmed)
        .get("probe", key)
        .unwrap()
        .map(|value| abi::decode(&value).unwrap())
}

fn runs_every_height_its_decisions_govern(host: &Host<Ctx>) {
    let tip = host.height().unwrap();
    let governed = (tip + 1..)
        .take_while(|height| governing(*height, EPOCH).is_none_or(|decided| decided <= tip));
    for height in governed {
        let version = if height < ACTIVE { OLDEST } else { CURRENT };
        assert_eq!(
            host.schedule().execution(height).unwrap(),
            Execution::Version(version),
            "height {height} at tip {tip}"
        );
    }
}

fn records_no_pace_until_the_version_that_reads_the_vote(host: &Host<Ctx>) {
    let first_close = EPOCH * 2 - 1;
    let reads_the_vote = host.height().unwrap() >= first_close;
    let in_force = host.block_time_ms().unwrap().map(|pace| pace.get());
    assert_eq!(in_force, reads_the_vote.then_some(VOTED_MS));
}

async fn applied(host: &mut Host<Ctx>, height: u64) -> [u8; 32] {
    let applied = host.apply(block(height)).await.unwrap();
    let [plain, bulked, grown, verified, committed, others @ ..] = applied.submissions.as_slice()
    else {
        panic!("block {height} dropped a submission");
    };
    for receipt in others.iter().chain([plain, verified]) {
        let ran = matches!(receipt.outcome, Outcome::Applied { .. });
        assert!(ran, "block {height}: {receipt:?}");
    }
    assert_eq!(stored(host, PLAIN), Some(height));
    assert_eq!(stored(host, VERIFIED), Some(height));
    let parked = host
        .view(Layer::Confirmed)
        .scan(PARKED, &Scan::prefix(b"frame/"))
        .unwrap();
    assert_eq!(parked.len(), left_waiting(height), "block {height}");
    match &bulked.outcome {
        Outcome::Rejected(refusal) => {
            assert!(height < ACTIVE, "block {height}: {refusal}");
            assert_eq!(refusal.reason, reason::UNKNOWN_PROGRAM);
            assert_eq!(stored(host, BULKED), None);
        }
        Outcome::Applied { .. } => {
            assert!(height >= ACTIVE, "block {height} ran a bulk");
            assert_eq!(stored(host, BULKED), Some(height));
        }
    }
    let limited = (LIMITED..UNLIMITED).contains(&height);
    let fits = matches!(grown.outcome, Outcome::Applied { .. });
    assert_eq!(fits, !limited, "block {height}: {grown:?}");
    let next = height + 1;
    let recorded = match next {
        ..LIMITED => None,
        LIMITED..UNLIMITED => Some(abi::encode(&limits())),
        _ => Some(abi::encode(&None::<Limits>)),
    };
    let bounds = host.view(Layer::Confirmed).get(crate::NETWORK, BOUNDS);
    assert_eq!(bounds.unwrap(), recorded, "block {height}");
    if let Some(wait) = WAITS.iter().find(|wait| wait.answered == height) {
        let resumed = host.view(Layer::Confirmed).get("awaiter", ANSWERS);
        let answered: Vec<Answer> = abi::decode(&resumed.unwrap().unwrap()).unwrap();
        assert_eq!(answered, [Ok(wait.told.to_vec())]);
    }
    let Outcome::Rejected(refusal) = &committed.outcome else {
        panic!("block {height} committed a session no program holds");
    };
    let unread = refusal.sentence.starts_with("Unexpected variant tag");
    assert!(!unread, "block {height}: {refusal}");
    applied.root.0
}

pub(super) async fn founded_at(
    context: Ctx,
    dir: &Path,
    genesis: Genesis,
    version: Version,
) -> Host<Ctx> {
    let version = version as u64;
    let founding = Host::found_in(context, NETWORK, dir, genesis_id(), genesis, version);
    Box::pin(founding).await.unwrap().0
}

pub(super) async fn founded(context: Ctx, dir: &Path) -> Host<Ctx> {
    let host = founded_at(context, dir, genesis(), Version::First).await;
    recovery().install(dir).unwrap();
    host
}

pub(super) async fn reopened(context: Ctx, dir: &Path) -> Host<Ctx> {
    let proof = Recovery::read(dir).unwrap().verify().unwrap();
    Host::recover(context, NETWORK, dir, Some(proof), TIME)
        .await
        .unwrap()
}

async fn chain(context: Ctx, restarts: &[(u64, &'static str)]) -> Vec<[u8; 32]> {
    let dir = fixture_wasm::home();
    let mut host = founded(context.child("founded"), dir.path()).await;
    runs_every_height_its_decisions_govern(&host);
    let mut roots = Vec::new();
    for height in 1..=LAST {
        roots.push(applied(&mut host, height).await);
        let restart = restarts.iter().find(|(at, _)| *at == height);
        if let Some((_, label)) = restart {
            drop(host);
            host = reopened(context.child(label), dir.path()).await;
        }
        runs_every_height_its_decisions_govern(&host);
        records_no_pace_until_the_version_that_reads_the_vote(&host);
    }
    assert_eq!(host.programs().unwrap()["spare"], code_of(PROBE));
    let kept = host
        .view(Layer::Confirmed)
        .get(crate::NETWORK, &namespace::unadmitted("spare"))
        .unwrap();
    assert!(kept.is_some());
    assert!(host.programs().unwrap().contains_key("owner/moved"));
    let view = host.view(Layer::Confirmed);
    let heard = view.get("mover", ANSWERS).unwrap();
    assert_eq!(heard, Some(abi::encode(&vec![Answer::Ok(b"A".to_vec())])));
    let waiting = view.scan(PARKED, &Scan::prefix(b"of/mover/")).unwrap();
    assert_eq!(waiting.len(), 1);
    let read = view.scan(PARKED, &Scan::prefix(b"read/")).unwrap();
    let read: Row = abi::decode(&read[0].value).unwrap();
    assert_eq!(read.requester, "mover");
    let seated = host.epoch_validators(LAST / EPOCH).unwrap();
    assert_eq!(seated, Some(vec![b"v1".to_vec()]));
    roots
}

fn copied(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let from = entry.unwrap().path();
        let to = to.join(from.file_name().unwrap());
        match from.is_dir() {
            true => copied(&from, &to),
            false => assert!(std::fs::copy(&from, &to).is_ok()),
        }
    }
}

async fn taken_back_to(context: Ctx, at: u64) -> Vec<[u8; 32]> {
    let dir = fixture_wasm::home();
    let earlier = tempfile::tempdir().unwrap();
    let database = dir.path().join(STATE_DIR);
    let mut host = founded(context.child("founded"), dir.path()).await;
    for height in 1..=at {
        applied(&mut host, height).await;
    }
    drop(host);
    copied(&database, earlier.path());
    let mut host = reopened(context.child("goes_on"), dir.path()).await;
    for height in at + 1..=ACTIVE + 1 {
        applied(&mut host, height).await;
    }
    drop(host);
    std::fs::remove_dir_all(&database).unwrap();
    copied(earlier.path(), &database);

    let proof = Recovery::read(dir.path()).unwrap().verify().unwrap();
    let again = context.child("refused");
    let refused = Host::recover(again, NETWORK, dir.path(), Some(proof), TIME).await;
    let refused = refused.err();
    let Some(Error::State(state::Error::Behind(behind))) = refused else {
        panic!("the state opened behind its op logs: {refused:?}");
    };
    let storage = state::Storage::open(&database).unwrap();
    let cut = state::cut_back(&context, NETWORK, &storage, &behind).await;
    cut.unwrap();
    drop(storage);
    let mut host = reopened(context.child("cut"), dir.path()).await;
    let mut roots = Vec::new();
    for height in at + 1..=LAST {
        runs_every_height_its_decisions_govern(&host);
        roots.push(applied(&mut host, height).await);
    }
    roots
}

#[test]
fn a_state_taken_back_to_before_its_network_decided_a_version_decides_it_again() {
    let unbroken = deterministic::Runner::default().start(|context| chain(context, &[]));
    for at in [0, VOTED, ACTIVE - 1] {
        let again = deterministic::Runner::default().start(|context| taken_back_to(context, at));
        assert_eq!(again, unbroken[at as usize..], "from block {at}");
    }
}

#[test]
fn a_network_founded_at_the_oldest_version_runs_on_past_its_upgrade_restarted_or_not() {
    let unbroken = deterministic::Runner::default().start(|context| chain(context, &[]));
    let restarted = deterministic::Runner::default().start(|context| chain(context, &RESTARTS));
    assert_eq!(unbroken.len() as u64, LAST);
    assert_eq!(unbroken, restarted);
}
