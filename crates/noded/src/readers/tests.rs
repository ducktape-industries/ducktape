use std::sync::Barrier;

use abi::prove::{Asked, Prove};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use fixture_probe::Step;
use fixture_programs::Change;
use node::{Frame, Preconfirm, Signing as _, Taken};

use crate::census::Asking;
use crate::turns::Party;
use crate::view::Speculative;
use crate::view::tests::{
    ACCOUNT, Founded, NETWORK, TIME, founded_on, genesis, person, reader, seen_after,
};

use super::*;

const ASKED: Vec<Step> = Vec::new();
const MET: &[u8] = b"met";

fn listed(unread: &[&str], account: Option<u64>, member: bool) -> Judged {
    Judged::Listed {
        unread: unread.iter().map(|name| (*name).to_owned()).collect(),
        own: member || account.is_some(),
        member,
    }
}

fn undeclared(_: Of<'_>) -> host::Result<Arc<Anyone>> {
    Ok(Arc::default())
}

fn admits(judged: &Judged, read: Read<'_>) -> bool {
    judged.admitted(&read, undeclared).unwrap().is_ok()
}

#[test]
fn with_no_name_listed_every_read_is_admitted() {
    let open = Judged::Open;
    assert!(admits(&open, Read::Program("compute")));
    assert!(admits(&open, Read::Chain));
    assert!(admits(&open, Read::Blob));
    assert!(admits(&open, Read::Lane));
}

#[test]
fn a_reader_reads_every_program_but_the_listed_ones_it_is_not_admitted_to() {
    let designer = listed(&["compute", "events"], Some(30), false);
    assert!(admits(&designer, Read::Program("chat")));
    assert!(!admits(&designer, Read::Program("compute")));
    let events = Read::Program("events");
    let judged = designer.admitted(&events, undeclared).unwrap();
    assert_eq!(judged.unwrap_err().reason, reason::UNAUTHORIZED);
}

#[test]
fn the_chain_is_read_by_a_member_or_by_a_reader_every_list_admits() {
    assert!(!admits(&listed(&["compute"], Some(30), false), Read::Chain));
    assert!(admits(&listed(&[], Some(17), false), Read::Chain));
    assert!(admits(&listed(&["compute"], None, true), Read::Chain));
}

#[test]
fn blobs_are_read_by_a_member_or_by_a_reader_that_holds_an_account() {
    assert!(admits(&listed(&["compute"], Some(30), false), Read::Blob));
    assert!(!admits(&listed(&["compute"], None, false), Read::Blob));
    assert!(admits(&listed(&["compute"], None, true), Read::Blob));
}

const DECLARES: BlobId = BlobId::Sha256([1; 32]);
const DECLARES_NOTHING: BlobId = BlobId::Sha256([2; 32]);

fn met_is_for_anyone(of: Of<'_>) -> host::Result<Arc<Anyone>> {
    let nothing = matches!(of, Of::Code(code) if *code == DECLARES_NOTHING);
    let rows = (!nothing).then(|| MET.to_vec()).into_iter().collect();
    Ok(Arc::new(Anyone {
        rows,
        ..Anyone::default()
    }))
}

fn rows_of(program: &str, keys: &[&[u8]]) -> Prove {
    let row = |key: &&[u8]| Asked {
        key: key.to_vec(),
        value: None,
        before: None,
    };
    Prove {
        program: program.to_owned(),
        rows: keys.iter().map(row).collect(),
    }
}

#[test]
fn a_reader_the_lists_keep_from_one_program_is_still_told_how_to_come_in() {
    for account in [None, Some(30)] {
        let kept_from_compute = listed(&["compute"], account, false);
        let told = |read: Read<'_>| {
            let judged = kept_from_compute.admitted(&read, met_is_for_anyone);
            judged.unwrap().is_ok()
        };
        assert!(told(Read::Frame));
        assert!(told(Read::Blobs(&[DECLARES])));
        assert!(told(Read::proven(&rows_of("identity", &[MET]))));
        assert!(!told(Read::proven(&rows_of("identity", &[MET, b"kept"]))));
        assert!(!told(Read::proven(&rows_of("compute", &[MET]))));
        assert!(!told(Read::Chain));
        let holds_an_account = account.is_some();
        assert_eq!(
            told(Read::Blobs(&[DECLARES, DECLARES_NOTHING])),
            holds_an_account
        );
        assert_eq!(told(Read::Blob), holds_an_account);
    }
}

#[test]
fn a_pass_is_read_of_its_header_a_sockets_protocols_and_an_earlier_apps_url() {
    let request = |uri: &str, header: Option<(&str, &str)>| {
        let mut request = axum::http::Request::builder().uri(uri);
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        carried(&request.body(()).unwrap().into_parts().0)
    };
    assert_eq!(request("/v1/blocks", None), None);
    let headed = request("/v1/blocks", Some((READ_HEADER, "ab")));
    assert_eq!(headed.as_deref(), Some("ab"));
    let offered = crate::wire::socket_protocols("cd").join(", ");
    let socket = request(
        "/v1/watch/chat?keys",
        Some(("sec-websocket-protocol", &offered)),
    );
    assert_eq!(socket.as_deref(), Some("cd"));
    let bare = request(
        "/v1/watch/chat?keys",
        Some(("sec-websocket-protocol", crate::wire::SOCKET_PROTOCOL)),
    );
    assert_eq!(bare, None);
    let earlier = request("/v1/watch/chat?keys&read=ef", None);
    assert_eq!(earlier.as_deref(), Some("ef"));
    let both = request("/v1/watch/chat?read=ef", Some((READ_HEADER, "ab")));
    assert_eq!(both.as_deref(), Some("ab"));
    assert_eq!(request("/v1/watch/chat?spread=ef", None), None);
}

#[test]
fn a_pass_not_in_hex_or_not_signed_under_the_read_namespace_is_refused() {
    let passed = |carried: &str, network: &[u8]| {
        let frame = framed(carried)?;
        node::verify_read(&frame, network)
    };
    let unreadable = passed("zz", b"net").unwrap_err();
    assert_eq!(unreadable.reason, reason::INVALID_INPUT);
    let key = PrivateKey::from_seed(7);
    let anchor = abi::chain::Tip {
        height: 1,
        id: [0; 32],
    };
    let read = node::Frame::sign_read(&key, b"net", anchor);
    let signer = passed(&hex::encode(read.encode()), b"net").unwrap().signer;
    assert_eq!(signer, read.body.signer);
    let query = node::Frame::sign_query(&key, b"net", anchor, "", Vec::new());
    assert!(passed(&hex::encode(query.encode()), b"net").is_err());
    assert!(passed(&hex::encode(read.encode()), b"elsewhere").is_err());
}

fn answering(policy: Result<QueryPolicy, &str>) -> Readers {
    Readers {
        policy: policy.map_err(|reason| Refusal::new(reason, "it does not say")),
        listed: Vec::new(),
        members: Vec::new(),
    }
}

#[test]
fn an_unsigned_query_is_answered_only_while_the_network_opens_them() {
    assert!(answering(Ok(QueryPolicy::Open)).unsigned().is_ok());
    for policy in [
        Ok(QueryPolicy::Signed),
        Ok(QueryPolicy::Closed),
        Err(reason::UNSUPPORTED),
    ] {
        let refused = answering(policy).unsigned().unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED);
    }
}

#[test]
fn a_network_whose_validators_program_cannot_say_who_reads_answers_its_own_alone() {
    assert!(answering(Ok(QueryPolicy::Signed)).everyone());
    assert!(answering(Err(reason::UNSUPPORTED)).everyone());
    assert!(!answering(Ok(QueryPolicy::Closed)).everyone());
    assert!(!answering(Err(reason::UNEXPECTED_REPLY)).everyone());
}

fn declaring(module: &[u8]) -> Vec<u8> {
    let anyone = abi::encode(&Anyone {
        queries: [ASKED.len() as u8].into(),
        rows: [MET.to_vec()].into(),
    });
    let named = [&[SECTION.len() as u8], SECTION.as_bytes(), &anyone].concat();
    let custom = 0;
    [module, &[custom, named.len() as u8], &named].concat()
}

fn declared_by_the_probe(policy: QueryPolicy) -> impl FnOnce(&PrivateKey) -> host::Genesis {
    move |key| {
        let mut genesis = genesis(key);
        genesis.queries = policy;
        let mut programs = genesis.programs.iter_mut();
        let probe = programs.find(|founding| founding.program == "probe");
        let probe = probe.unwrap();
        probe.code = declaring(&probe.code);
        genesis
    }
}

/// As [`declared_by_the_probe`], where a read list on the probe lets nobody in.
fn listed_by_the_probe(policy: QueryPolicy) -> impl FnOnce(&PrivateKey) -> host::Genesis {
    move |key| {
        let mut genesis = declared_by_the_probe(policy)(key);
        let mut programs = genesis.programs.iter_mut();
        let access = programs.find(|founding| founding.program == "access");
        let nobody: Vec<Vec<u8>> = Vec::new();
        access.unwrap().params = abi::encode(&vec![("probe", nobody)]);
        genesis
    }
}

struct Asks {
    probe: &'static str,
    declared: Vec<u8>,
    undeclared: Vec<u8>,
    met: Prove,
    unmet: Prove,
    interface: [BlobId; 1],
    codes: [BlobId; 2],
    members: carrier::Read,
    account: carrier::Read,
    validators: Scan,
    bounds: Scan,
    all_from_the_validators_on: Scan,
}

impl Asks {
    fn of(founded: &Founded) -> Asks {
        Asks::naming("probe", &founded.next)
    }

    /// The same asks of the probe, by one id it has or had.
    fn naming(probe: &'static str, view: &View<Steady>) -> Asks {
        let source = view.source();
        let code = |program: &str| source.code(source.id_now(program)).unwrap();
        let row = |key: &[u8]| Asked {
            key: key.to_vec(),
            value: None,
            before: None,
        };
        let rows = |rows: Vec<Asked>| Prove {
            program: probe.to_owned(),
            rows,
        };
        Asks {
            probe,
            declared: abi::encode(&ASKED),
            undeclared: abi::encode(&vec![Step::Env]),
            met: rows(vec![row(MET)]),
            unmet: rows(vec![row(MET), row(b"kept")]),
            interface: [code(probe)],
            codes: [code(probe), code("valset")],
            members: carrier::Read::Valset(carrier::valset::Read::Members),
            account: carrier::Read::Identity(carrier::identity::Read::Account(Vec::new())),
            validators: Scan::prefix(prove::validators_key(1)),
            bounds: Scan::prefix("bounds"),
            all_from_the_validators_on: Scan::range(prove::validators_key(1), None),
        }
    }

    fn of_the_network(scan: &Scan) -> Read<'_> {
        Read::Scan {
            program: prove::NETWORK,
            scan,
        }
    }

    fn for_anyone(&self) -> [Read<'_>; 7] {
        [
            Asks::of_the_network(&self.validators),
            Read::Query {
                program: self.probe,
                request: &self.declared,
            },
            Read::Carried {
                program: "valset",
                read: &self.members,
            },
            Read::proven(&self.met),
            Read::Blobs(&self.interface),
            Read::Sections(&self.interface),
            Read::Frame,
        ]
    }

    fn for_its_own(&self) -> [Read<'_>; 13] {
        [
            Asks::of_the_network(&self.bounds),
            Asks::of_the_network(&self.all_from_the_validators_on),
            Read::Scan {
                program: self.probe,
                scan: &self.validators,
            },
            Read::Query {
                program: self.probe,
                request: &self.undeclared,
            },
            Read::Query {
                program: "valset",
                request: &self.declared,
            },
            Read::Carried {
                program: "identity",
                read: &self.account,
            },
            Read::Program(self.probe),
            Read::proven(&self.unmet),
            Read::Blobs(&self.codes),
            Read::Sections(&self.codes),
            Read::Blob,
            Read::Chain,
            Read::Lane,
        ]
    }
}

type Steady = node::Steady<commonware_runtime::tokio::Context>;
type Judging = Newest<Steady>;

fn newest(founded: &Founded) -> Judging {
    Newest {
        view: founded.next.clone(),
        foreseen: None,
    }
}

/// The newest a node knows once the pool answered for the op that gives `newcomer` an account, which
/// no block holds yet.
async fn foreseeing(founded: &mut Founded, newcomer: &[u8]) -> Judging {
    let base = founded.first.clone();
    let makes = abi::encode(&(newcomer.to_vec(), ACCOUNT + 1));
    let frame = Frame::sign(&person(), NETWORK, base.tip(), None, "identity", makes);
    let (from, client, on) = (Party::Strangers, node::Source::Client, Preconfirm::On);
    let taken = founded.mempool.submit(frame.encode(), from, client, on);
    assert!(matches!(taken.await, Ok(Ok(Taken::New(Some(_))))));
    let foreseen = Speculative::over(base, founded.mempool.speculative().clone(), 1);
    Newest {
        foreseen: Some(Arc::new(foreseen)),
        ..newest(founded)
    }
}

fn linked(key: &[u8]) -> Whom<'_> {
    Whom {
        key,
        introduced: false,
    }
}

fn introduced_by_its_link(key: &[u8]) -> Whom<'_> {
    Whom {
        key,
        introduced: true,
    }
}

async fn answered(newest: &Judging, key: &[u8], reads: &[Read<'_>]) -> Vec<bool> {
    told(newest, linked(key), reads).await
}

async fn told(newest: &Judging, whom: Whom<'_>, reads: &[Read<'_>]) -> Vec<bool> {
    let mut told = Vec::new();
    for read in reads {
        let judged = admitted(newest, whom, TIME, read).await.unwrap();
        told.push(judged.is_ok());
    }
    told
}

fn public(key: &PrivateKey) -> Vec<u8> {
    key.public_key().as_ref().to_vec()
}

#[test]
fn a_closed_network_answers_its_accounts_and_computers_and_anyone_what_lets_them_in() {
    founded_on(
        declared_by_the_probe(QueryPolicy::Closed),
        |founded| async move {
            let (asks, newest) = (Asks::of(&founded), newest(&founded));
            for own in [person(), reader(), founded.key.clone()].map(|key| public(&key)) {
                assert_eq!(answered(&newest, &own, &asks.for_anyone()).await, [true; 7]);
                assert_eq!(
                    answered(&newest, &own, &asks.for_its_own()).await,
                    [true; 13]
                );
            }
            for stranger in [public(&PrivateKey::from_seed(9)), Vec::new()] {
                let anyone = answered(&newest, &stranger, &asks.for_anyone()).await;
                assert_eq!(anyone, [true; 7]);
                let own = answered(&newest, &stranger, &asks.for_its_own()).await;
                assert_eq!(own, [false; 13]);
            }
            let unread = asked_by_nobody(&newest).unwrap();
            assert!(unread.iter().any(|program| program == "valset"));
            assert!(unread.iter().all(|program| program != "probe"));
        },
    );
}

const RENAMED: &str = "owner/probe";

/// Judges the reads of a probe that was renamed, asked for by the id it had and by the one it runs
/// under, by a key nobody here knows: which of those anyone may ask, and which only its own.
fn a_stranger_asks_of_the_renamed_probe(
    genesis: impl FnOnce(&PrivateKey) -> host::Genesis,
    then: Vec<(&str, Vec<u8>)>,
    judged: impl Fn(Vec<bool>, Vec<bool>),
) {
    let rename = Change::Rename {
        from: "probe".into(),
        to: RENAMED.into(),
    };
    let blocks = vec![vec![("programs", abi::encode(&rename))], Vec::new(), then];
    seen_after(genesis, blocks, |view| async move {
        assert_eq!(view.source().id_now("probe"), RENAMED);
        let newest = Newest {
            view: view.clone(),
            foreseen: None,
        };
        let stranger = public(&PrivateKey::from_seed(9));
        for id in ["probe", RENAMED] {
            let asks = Asks::naming(id, &view);
            let anyone = answered(&newest, &stranger, &asks.for_anyone()).await;
            let own = answered(&newest, &stranger, &asks.for_its_own()).await;
            judged(anyone, own);
        }
    });
}

#[test]
fn what_anyone_may_ask_of_a_program_is_answered_by_an_id_it_had_before_too() {
    a_stranger_asks_of_the_renamed_probe(
        declared_by_the_probe(QueryPolicy::Closed),
        Vec::new(),
        |anyone, own| {
            assert_eq!(anyone, [true; 7]);
            assert_eq!(own, [false; 13]);
        },
    );
}

#[test]
fn a_read_list_keeps_a_program_from_whoever_asks_by_an_id_it_had_before() {
    let nobody = fixture_access::Op::SetReaders {
        program: RENAMED.into(),
        readers: Some(Vec::new()),
    };
    a_stranger_asks_of_the_renamed_probe(
        declared_by_the_probe(QueryPolicy::Signed),
        vec![("access", abi::encode(&nobody))],
        |anyone, own| {
            assert_eq!(anyone, [true, false, true, false, true, true, true]);
            assert_eq!(own[2..4], [false; 2]);
            assert_eq!(own[6..8], [false; 2]);
        },
    );
}

#[test]
fn a_network_that_is_not_closed_answers_any_key() {
    for policy in [QueryPolicy::Signed, QueryPolicy::Open] {
        founded_on(declared_by_the_probe(policy), |founded| async move {
            let asks = Asks::of(&founded);
            let stranger = public(&PrivateKey::from_seed(9));
            let own = answered(&newest(&founded), &stranger, &asks.for_its_own()).await;
            assert_eq!(own, [true; 13]);
            assert!(founded.next.read_by_everyone());
        });
    }
}

#[test]
fn over_an_introducers_link_a_stranger_is_told_how_to_come_in_and_no_address_on_any_network() {
    let policies = [QueryPolicy::Open, QueryPolicy::Signed, QueryPolicy::Closed];
    for policy in policies {
        founded_on(declared_by_the_probe(policy), |founded| async move {
            let (asks, before) = (Asks::of(&founded), newest(&founded));
            let stranger = public(&PrivateKey::from_seed(9));
            let whom = introduced_by_its_link(&stranger);
            let [
                validators,
                declared,
                members,
                rows,
                interface,
                shapes,
                frame,
            ] = asks.for_anyone().map(|read| [read]);
            for told_it in [validators, declared, members, shapes, frame] {
                assert_eq!(told(&before, whom, &told_it).await, [true]);
            }
            for unknown in [whom, linked(&stranger)] {
                let judged = judged(&before, unknown, TIME).await.unwrap().unwrap();
                let says = judged.told(&Read::Carried {
                    program: "valset",
                    read: &asks.members,
                });
                let is_a_stranger = unknown.introduced || policy == QueryPolicy::Closed;
                assert_eq!(matches!(says, Admitted::KeysAlone(_)), is_a_stranger);
            }
            for kept in [rows, interface] {
                assert_eq!(told(&before, whom, &kept).await, [false]);
            }
            assert_eq!(told(&before, whom, &asks.for_its_own()).await, [false; 13]);
            assert!(stands_outside(&before, whom, TIME).await.unwrap());
            let unknown = is_known(&before, &stranger, TIME).await;
            assert_eq!(unknown.unwrap(), Ok(false));
        });
    }
}

#[test]
fn over_an_introducers_link_a_key_the_network_knows_is_told_whose_it_is_and_no_more() {
    let policies = [QueryPolicy::Open, QueryPolicy::Signed, QueryPolicy::Closed];
    for policy in policies {
        founded_on(declared_by_the_probe(policy), |mut founded| async move {
            let (asks, before) = (Asks::of(&founded), newest(&founded));
            let asked_of_identity = [Read::Query {
                program: "identity",
                request: &asks.undeclared,
            }];
            let of_its_own = |read: &Read<'_>| match read {
                Read::Carried { program, .. } => *program == "identity",
                _ => false,
            };
            let whose_it_is = asks.for_its_own().map(|read| of_its_own(&read));
            assert_eq!(whose_it_is.iter().filter(|told| **told).count(), 1);
            for own in [person(), reader(), founded.key.clone()].map(|key| public(&key)) {
                assert_eq!(is_known(&before, &own, TIME).await.unwrap(), Ok(true));
                let whom = introduced_by_its_link(&own);
                assert_eq!(told(&before, whom, &asks.for_its_own()).await, whose_it_is);
                assert_eq!(told(&before, whom, &asked_of_identity).await, [true]);
                assert!(!stands_outside(&before, whom, TIME).await.unwrap());
                let judged = judged(&before, whom, TIME).await.unwrap().unwrap();
                let says = judged.told(&Read::Carried {
                    program: "valset",
                    read: &asks.members,
                });
                assert!(matches!(says, Admitted::KeysAlone(_)));
            }
            let newcomer = public(&PrivateKey::from_seed(9));
            let whom = introduced_by_its_link(&newcomer);
            assert_eq!(told(&before, whom, &asked_of_identity).await, [false]);
            let after = foreseeing(&mut founded, &newcomer).await;
            assert_eq!(told(&after, whom, &asked_of_identity).await, [true]);
            assert_eq!(told(&after, whom, &asks.for_its_own()).await, whose_it_is);
        });
    }
}

#[test]
fn over_an_introducers_link_a_frame_is_taken_that_may_let_a_key_in_and_no_other() {
    founded_on(genesis, |founded| async move {
        let asked = |target: &str, payload: Vec<u8>| Submission {
            signer: Vec::new(),
            anchor: host::Tip {
                height: 0,
                id: [0; 32],
            },
            salt: None,
            target: target.to_owned(),
            payload,
            client: None,
        };
        let taken = |program: &str| lets_a_key_in(&founded.next, &asked(program, Vec::new()));
        assert!(["identity", "halo"].into_iter().all(taken));
        assert!(!["valset", "access", "probe"].into_iter().any(taken));
        let carried = |act| {
            let act = abi::encode(&carrier::Act::Valset(act));
            lets_a_key_in(&founded.next, &asked(carrier::PROGRAM, act))
        };
        assert!(carried(valset::Act::Enroll {
            address: None,
            halo: String::new(),
            invite: None,
        }));
        assert!(!carried(valset::Act::Declare { speaks: Vec::new() }));
    });
}

#[test]
fn a_stranger_is_told_of_each_program_that_answers_anyone_over_an_introducers_link_too() {
    let closed = declared_by_the_probe(QueryPolicy::Closed);
    founded_on(closed, |founded| async move {
        let newest = newest(&founded);
        let members = Vec::new();
        let introduced = Judged::Introduced {
            members: members.clone(),
            keep_computers: vec!["probe".to_owned()],
            itself: None,
            identity: None,
        };
        for judged in [Judged::Outside { members }, introduced] {
            let unread = unread_by(&newest, judged).unwrap();
            assert!(unread.iter().any(|program| program == "valset"));
            assert!(unread.iter().all(|program| program != "probe"));
        }
    });
}

#[test]
fn a_view_asked_by_many_at_once_asks_the_programs_who_reads_once() {
    const AT_ONCE: usize = 4;
    let closed = declared_by_the_probe(QueryPolicy::Closed);
    founded_on(closed, |founded| async move {
        let told_to = |view: Arc<View<_>>| {
            let (asking, told) = Asking::by_the_node();
            let mut view = Arc::into_inner(view).unwrap();
            view.asking = asking;
            (Arc::new(view), told)
        };
        let (alone, mut told_alone) = told_to(founded.first);
        assert!(alone.readers(TIME).await.unwrap().is_ok());
        let (view, mut told) = told_to(founded.next);
        let together = Arc::new(Barrier::new(AT_ONCE));
        let asked = std::iter::repeat_with(|| {
            let (view, together) = (view.clone(), together.clone());
            tokio::task::spawn_blocking(move || {
                together.wait();
                let reading = view.readers(TIME);
                tokio::runtime::Handle::current().block_on(reading)
            })
        });
        for readers in futures::future::join_all(asked.take(AT_ONCE)).await {
            assert!(readers.unwrap().unwrap().is_ok());
        }
        let of_one = std::iter::from_fn(|| told_alone.try_recv().ok()).count();
        let of_many = std::iter::from_fn(|| told.try_recv().ok()).count();
        assert!(of_one > 0);
        assert_eq!(of_many, of_one);
    });
}

#[test]
fn a_key_is_outside_a_closed_network_until_an_answer_foresaw_its_account() {
    founded_on(
        declared_by_the_probe(QueryPolicy::Closed),
        |mut founded| async move {
            let newcomer = public(&PrivateKey::from_seed(9));
            for own in [person(), founded.key.clone()].map(|key| public(&key)) {
                let own = stands_outside(&newest(&founded), linked(&own), TIME).await;
                assert!(!own.unwrap());
            }
            let before = stands_outside(&newest(&founded), linked(&newcomer), TIME).await;
            assert!(before.unwrap());
            let foreseeing = foreseeing(&mut founded, &newcomer).await;
            let foreseen = stands_outside(&foreseeing, linked(&newcomer), TIME).await;
            assert!(!foreseen.unwrap());
        },
    );
    for policy in [QueryPolicy::Signed, QueryPolicy::Open] {
        founded_on(declared_by_the_probe(policy), |founded| async move {
            let stranger = public(&PrivateKey::from_seed(9));
            let outside = stands_outside(&newest(&founded), linked(&stranger), TIME).await;
            assert!(!outside.unwrap());
        });
    }
}

#[test]
fn an_account_reads_from_the_answer_that_foresaw_it_and_is_kept_once_a_block_holds_it() {
    founded_on(
        declared_by_the_probe(QueryPolicy::Closed),
        |mut founded| async move {
            let (asks, newest) = (Asks::of(&founded), newest(&founded));
            let newcomer = public(&PrivateKey::from_seed(9));
            let before = answered(&newest, &newcomer, &asks.for_its_own()).await;
            assert_eq!(before, [false; 13]);
            let newest = foreseeing(&mut founded, &newcomer).await;
            let after = answered(&newest, &newcomer, &asks.for_its_own()).await;
            assert_eq!(after, [true; 13]);
            assert!(newest.recognised().accounts.load().by_key.is_empty());
        },
    );
}

#[test]
fn under_read_lists_too_an_account_is_one_from_the_answer_that_foresaw_it() {
    let reads = || {
        [
            Read::Blob,
            Read::Program("valset"),
            Read::Program("probe"),
            Read::Chain,
        ]
    };
    for (policy, strangers) in [
        (QueryPolicy::Closed, [false, false, false, false]),
        (QueryPolicy::Signed, [false, true, false, false]),
    ] {
        founded_on(listed_by_the_probe(policy), |mut founded| async move {
            let newcomer = public(&PrivateKey::from_seed(9));
            let before = answered(&newest(&founded), &newcomer, &reads()).await;
            assert_eq!(before, strangers);
            let newest = foreseeing(&mut founded, &newcomer).await;
            for account in [newcomer, public(&person())] {
                let read = answered(&newest, &account, &reads()).await;
                assert_eq!(read, [true, true, false, false]);
            }
        });
    }
}

#[test]
fn an_account_is_kept_by_key_until_identity_moves_and_a_key_without_one_is_not_kept() {
    founded_on(
        declared_by_the_probe(QueryPolicy::Closed),
        |founded| async move {
            let view = &newest(&founded);
            let (own, stranger) = (public(&person()), public(&PrivateKey::from_seed(9)));
            assert_eq!(account(view, &own, TIME).await.unwrap(), Some(ACCOUNT));
            assert_eq!(account(view, &stranger, TIME).await.unwrap(), None);
            let recognised = view.recognised();
            let state = Identity::of(&view.source()).unwrap().unwrap();
            assert_eq!(recognised.account(&state, &own), Some(ACCOUNT));
            assert_eq!(recognised.accounts.load().by_key.len(), 1);
            let moved = Identity {
                root: None,
                ..state.clone()
            };
            assert_eq!(recognised.account(&moved, &own), None);
            recognised.keep(moved.clone(), stranger.clone(), ACCOUNT);
            assert_eq!(recognised.account(&moved, &stranger), Some(ACCOUNT));
            assert_eq!(recognised.account(&state, &own), None);
        },
    );
}

#[test]
fn a_refused_reader_is_judged_again_once_the_policy_the_members_or_its_account_moves() {
    founded_on(
        declared_by_the_probe(QueryPolicy::Closed),
        |founded| async move {
            let stranger = public(&PrivateKey::from_seed(9));
            let source = founded.next.source();
            let stands_on = judged_on(&source, &stranger, TIME).await.unwrap();
            let wrote = |program: &str, key: &[u8]| {
                host::Written::from([(program.to_owned(), [key.to_vec()].into())])
            };
            for moved in [
                wrote("valset", fixture_valset::QUERIES),
                wrote("valset", fixture_valset::RESIDENTS),
                wrote("identity", &stranger),
            ] {
                assert!(stands_on.touched(&moved), "{moved:?}");
                assert!(stands_on.moved_by_landing(&moved), "{moved:?}");
            }
            assert!(!stands_on.touched(&wrote("probe", MET)));
        },
    );
}
