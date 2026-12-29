use std::future::Future;

use commonware_cryptography::Verifier as _;
use commonware_cryptography::ed25519::Signature;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use futures::FutureExt as _;
use halo::nat::{Internet, Kind, Router};
use node_seal::reach::{Access, Coordinator, Proof, VOUCHED};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

const CHAIN: &str = "home-1";
pub(crate) const HALO: u16 = 9100;
pub(crate) const MEETING: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 1);
pub(crate) const HOME: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);
const NOTHING: halo::Carries = halo::Carries {
    at_once: 0,
    bytes_each: 0,
    bytes_a_day: 0,
};
pub(crate) const OTHER_HOME: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 9);

/// Lets in a device whose proof `node` takes: of an invite it wrote, or of an account it knows.
struct Vouching {
    node: PublicKey,
    invite: Option<[u8; 32]>,
    account: Option<PublicKey>,
}

impl Vouching {
    fn invited(&self, proof: &Proof, device: &PublicKey) -> bool {
        let invite = proof.invite(self.node.as_ref(), device.as_ref());
        invite.is_some() && invite == self.invite
    }

    fn vouched(&self, proof: &Proof, device: &PublicKey) -> bool {
        let Proof::Account { key, signature, .. } = proof else {
            return false;
        };
        let known = (self.account.as_ref()).filter(|account| account.as_ref() == key.as_slice());
        let message = Proof::vouched(self.node.as_ref(), device.as_ref());
        let signature = Signature::decode(Copying(signature.as_slice()));
        known.is_some_and(|account| account.verify(VOUCHED, &message, &signature.unwrap()))
    }
}

impl halo::Admission for Vouching {
    fn admits(
        &self,
        key: PublicKey,
        proof: Option<Vec<u8>>,
    ) -> futures::future::BoxFuture<'static, halo::Verdict> {
        let proven = proof.as_deref().and_then(Proof::read);
        let admitted =
            proven.is_some_and(|proof| self.invited(&proof, &key) || self.vouched(&proof, &key));
        let verdict = match admitted {
            true => halo::Verdict::Admitted,
            false => halo::Verdict::Refused,
        };
        futures::future::ready(verdict).boxed()
    }

    fn strangers(&self) -> bool {
        true
    }
}

pub(crate) fn behind(kind: Kind, public: Ipv4Addr, internet: &Internet) -> Udp {
    let router = Router::new(kind, public, internet);
    router.behind(HALO).unwrap().into()
}

/// A socket at `public`, which lets in whoever sends to it, and where that is.
pub(crate) fn open(public: Ipv4Addr, internet: &Internet) -> (Udp, String) {
    let udp = behind(Kind::Open, public, internet);
    (udp, format!("{public}:{HALO}"))
}

fn lanes() -> Vec<Lane> {
    vec![Lane {
        name: halo_lane::LANE.to_owned(),
        id: 0,
        cap: Class::Client,
        enabled: true,
        pinned: false,
        since: 0,
    }]
}

pub(crate) fn started(
    context: &runtime::Context,
    identity: &PrivateKey,
    udp: Udp,
    admission: Option<Arc<dyn halo::Admission>>,
) -> Halo {
    let halo = laneless(context, identity, udp, admission);
    halo.plane().lanes(lanes());
    halo
}

fn laneless(
    context: &runtime::Context,
    identity: &PrivateKey,
    udp: Udp,
    admission: Option<Arc<dyn halo::Admission>>,
) -> Halo {
    let config = halo::Config {
        egress_bytes_per_sec: None,
        udp,
        door: None,
        queues: halo::Queues::default(),
        reach: halo::Https::shared(),
        admission,
        connections: Arc::default(),
        lanes: None,
    };
    Halo::start(context, identity.clone(), config).unwrap()
}

fn seat(key: PublicKey, halo: Option<String>) -> Seat {
    Seat {
        key,
        halo,
        https: None,
        validator: false,
    }
}

fn answering(halo: &Halo) {
    let Ok(lane) = halo.plane().streams(halo_lane::LANE, 8) else {
        panic!("the lane is bound once");
    };
    tokio::spawn(async move {
        while let Some(inbound) = lane.accept().await {
            let mut stream = Box::pin(inbound.stream);
            let mut asked = Vec::new();
            while !asked.ends_with(b"\r\n\r\n") {
                asked.push(stream.read_u8().await.unwrap());
            }
            let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nthere";
            stream.write_all(answer).await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });
}

async fn said(client: &Client) -> String {
    let http = client.http().unwrap();
    let asked = http.get(format!("{}/v1/status", client.base()));
    asked.send().await.unwrap().text().await.unwrap()
}

fn access(node: &PrivateKey, coordinators: Vec<Coordinator>) -> node_seal::reach::Signed {
    let access = Access {
        node: node.public_key().as_ref().try_into().unwrap(),
        chain: CHAIN.to_owned(),
        coordinators,
        sequence: 1,
    };
    access.sign(node)
}

fn run<F: Future<Output = ()>>(test: impl FnOnce(runtime::Context) -> F) {
    runtime::Runner::default().start(test);
}

/// Whether a computer behind a router of its own reaches a node behind another, the coordinator
/// between them, by the text `shown` makes of what the node tells and `vouch`'s word for its key.
async fn reached_from_another_home(
    context: runtime::Context,
    admission: impl FnOnce(&PublicKey, &Pass) -> Vouching,
    shown: impl FnOnce(node_seal::reach::Signed) -> Pass,
    vouch: Option<&Vouch>,
) -> Result<()> {
    let [meeting, node, joining] = [1, 2, 3].map(PrivateKey::from_seed);
    let internet = Internet::default();
    let _coordinator = halo::Coordinator::start(
        &context.child("meeting"),
        meeting.clone(),
        behind(Kind::Open, MEETING, &internet),
        halo::Introducer::unkept(NOTHING),
    )
    .unwrap();
    let listed = Coordinator {
        key: meeting.public_key().as_ref().try_into().unwrap(),
        at: format!("{MEETING}:{HALO}"),
    };
    let pass = shown(access(&node, vec![listed]));
    let member = started(
        &context.child("node"),
        &node,
        behind(Kind::Cone, HOME, &internet),
        Some(Arc::new(admission(&node.public_key(), &pass))),
    );
    answering(&member);
    member.coordinate(seating::coordinator_seats(&listed_in(&pass)));
    let mut seen = member.reached_at();
    seen.wait_for(|at| !at.is_empty()).await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let Ok(Source::Access { pass: shown, .. }) = Source::read(&pass.write()) else {
        panic!("an access text reads as one");
    };
    let meeting = Meeting::vouched(&shown, &joining.public_key(), vouch).await?;
    let reached = introduced(
        &context.child("joining"),
        &joining,
        &meeting,
        dir.path(),
        behind(Kind::Cone, OTHER_HOME, &internet),
        None,
    )
    .await?;
    assert_eq!(said(&reached.client).await, "there");
    drop(reached);
    member.unlinked(&joining.public_key()).await;
    Ok(())
}

#[test]
fn a_node_behind_a_router_is_reached_with_the_text_its_app_shows() {
    run(|context| async move {
        let inviting = |node: &PublicKey, pass: &Pass| Vouching {
            node: node.clone(),
            invite: pass.invite_key(),
            account: None,
        };
        let reached = reached_from_another_home(context, inviting, Pass::inviting, None);
        reached.await.unwrap();
    });
}

fn uninvited(signed: node_seal::reach::Signed) -> Pass {
    Pass {
        signed,
        invite: None,
    }
}

/// What `account` says for a halo's key to the node that asks for it.
fn word_of(account: &PrivateKey) -> Vouch {
    let account = account.clone();
    Arc::new(move |node, halo| {
        let signature = account.sign(VOUCHED, &Proof::vouched(&node, &halo));
        let proof = Proof::Account {
            scheme: abi::Scheme::Ed25519,
            key: account.public_key().as_ref().to_vec(),
            signature: signature.as_ref().to_vec(),
        };
        futures::future::ready(Ok(proof)).boxed()
    })
}

#[test]
fn a_node_behind_a_router_is_reached_with_no_invite_by_the_word_of_an_account_it_knows() {
    let account = PrivateKey::from_seed(4);
    let knowing = |node: &PublicKey, _: &Pass| Vouching {
        node: node.clone(),
        invite: None,
        account: Some(PrivateKey::from_seed(4).public_key()),
    };
    run(|context| async move {
        let word = word_of(&account);
        let reached = reached_from_another_home(context, knowing, uninvited, Some(&word));
        reached.await.unwrap();
    });
    let refused = [
        (None, "no account there holds this computer's key"),
        (
            Some(word_of(&PrivateKey::from_seed(5))),
            "no account there holds the key",
        ),
    ];
    for (word, says) in refused {
        run(|context| async move {
            let reached = reached_from_another_home(context, knowing, uninvited, word.as_ref());
            let Err(why) = reached.await else {
                panic!("a node let in a key no account of it vouched for");
            };
            let why = why.to_string();
            assert!(why.contains("turned this computer away"), "{why}");
            assert!(why.contains(says), "{why}");
        });
    }
}

#[test]
fn an_account_that_does_not_vouch_ends_the_join_in_its_own_words() {
    run(|_| async move {
        let pass = uninvited(access(&PrivateKey::from_seed(2), Vec::new()));
        let refusing: Vouch =
            Arc::new(|_, _| futures::future::ready(Err("the key is locked".to_owned())).boxed());
        let device = PrivateKey::from_seed(3).public_key();
        let Err(why) = Meeting::vouched(&pass, &device, Some(&refusing)).await else {
            panic!("a join went on without its account's word");
        };
        assert!(why.to_string().contains("the key is locked"), "{why}");
    });
}

/// A member that tells no lanes and the computer it holds a link to, with where that one is.
async fn untold(context: &runtime::Context) -> (Halo, Halo, String) {
    let [node, joining] = [2, 3].map(PrivateKey::from_seed);
    let internet = Internet::default();
    let ((there, _), (here, at)) = (open(HOME, &internet), open(OTHER_HOME, &internet));
    let member = laneless(&context.child("node"), &node, there, None);
    let own = laneless(&context.child("joining"), &joining, here, None);
    member.seat([seat(joining.public_key(), Some(at.clone()))]);
    own.linked(member.me()).await;
    (member, own, at)
}

#[test]
fn a_join_waits_for_the_lanes_its_node_tells() {
    run(|context| async move {
        let (member, own, _) = untold(&context).await;
        let told = lanes_told(&own, member.me(), &[], None);
        futures::pin_mut!(told);
        assert!(futures::poll!(told.as_mut()).is_pending());
        member.plane().lanes(lanes());
        let told = told.await.unwrap().into_iter().map(|lane| lane.name);
        assert_eq!(told.collect::<Vec<_>>(), [halo_lane::LANE]);
    });
}

#[test]
fn a_join_whose_own_socket_is_gone_says_so() {
    run(|context| async move {
        let [meeting, node, joining] = [1, 2, 3].map(PrivateKey::from_seed);
        let router = Router::new(Kind::Cone, OTHER_HOME, &Internet::default());
        let socket = router.behind(HALO).unwrap();
        socket.taken_back();
        let meeting = Meeting {
            node: node.public_key(),
            https: None,
            coordinators: vec![seat(
                meeting.public_key(),
                Some(format!("{MEETING}:{HALO}")),
            )],
            proof: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let udp = socket.into();
        let joined = introduced(&context, &joining, &meeting, dir.path(), udp, None);
        let Err(why) = joined.await else {
            panic!("reached a node with no socket");
        };
        assert!(why.to_string().contains("own UDP socket"), "{why}");
    });
}

#[test]
fn a_node_that_leaves_before_it_tells_its_lanes_ends_the_join() {
    run(|context| async move {
        let (member, own, _) = untold(&context).await;
        let told = lanes_told(&own, member.me(), &[], None);
        futures::pin_mut!(told);
        assert!(futures::poll!(told.as_mut()).is_pending());
        member.seat([]);
        let Err(why) = told.await else {
            panic!("took lanes no node told");
        };
        assert!(
            why.to_string().contains("no coordinator is listed"),
            "{why}"
        );
    });
}

#[test]
fn a_member_that_leaves_before_it_tells_its_lanes_is_waited_for_again() {
    run(|context| async move {
        let (member, own, at) = untold(&context).await;
        let told = lanes_told_by(&own, member.me());
        futures::pin_mut!(told);
        assert!(futures::poll!(told.as_mut()).is_pending());
        member.seat([]);
        own.unlinked(member.me()).await;
        assert!(futures::poll!(told.as_mut()).is_pending());
        member.plane().lanes(lanes());
        member.seat([seat(own.me().clone(), Some(at))]);
        let told = told.await.into_iter().map(|lane| lane.name);
        assert_eq!(told.collect::<Vec<_>>(), [halo_lane::LANE]);
    });
}

#[test]
fn a_source_that_is_away_fails_what_it_is_asked() {
    run(|context| async move {
        let [node, joined] = [2, 3].map(PrivateKey::from_seed);
        let (udp, _) = open(OTHER_HOME, &Internet::default());
        let own = Arc::new(started(&context.child("joined"), &joined, udp, None));
        own.peer([seat(node.public_key(), None)]);
        let away = PrivateKey::from_seed(9).public_key();
        own.coordinate([seat(away, Some("a name with no port".to_owned()))]);
        let dir = tempfile::tempdir().unwrap();
        let reached = over(own, node.public_key(), dir.path()).unwrap();
        assert!(reached.client.status().await.is_err());
    });
}

#[test]
fn a_source_whose_link_goes_fails_the_request_it_had_taken() {
    run(|context| async move {
        let [node, joined] = [2, 3].map(PrivateKey::from_seed);
        let internet = Internet::default();
        let ((there, at), (here, _)) = (open(HOME, &internet), open(OTHER_HOME, &internet));
        let member = started(&context.child("node"), &node, there, None);
        let Ok(lane) = member.plane().streams(halo_lane::LANE, 8) else {
            panic!("the lane is bound once");
        };
        let own = Arc::new(started(&context.child("joined"), &joined, here, None));
        member.seat([seat(joined.public_key(), None)]);
        own.seat([seat(node.public_key(), Some(at))]);
        own.linked(&node.public_key()).await;
        let dir = tempfile::tempdir().unwrap();
        let reached = over(own, node.public_key(), dir.path()).unwrap();
        let client = reached.client.clone();
        let asking = tokio::spawn(async move { client.status().await.is_err() });
        let taken = lane.accept().await.unwrap();
        let mut request = Box::pin(taken.stream);
        request.read_u8().await.unwrap();
        member.seat([]);
        member.unlink(&joined.public_key());
        assert!(asking.await.unwrap());
    });
}

#[test]
fn a_kept_source_is_an_address_or_the_nodes_key_and_reads_back() {
    let url = "https://a.example.org";
    let Ok(Source::Address(address)) = Source::read(&format!(" {url}\n")) else {
        panic!("an address reads as one");
    };
    let address = Reached::at(&address).kept().clone();
    assert_eq!(address, Kept::Address(url.to_owned()));
    assert_eq!(address.to_string(), url);
    let node = PrivateKey::from_seed(2);
    let member = Kept::Member(node.public_key());
    for kept in [address, member] {
        assert_eq!(Kept::read(&kept.to_string()).unwrap(), kept);
    }
    assert!(Kept::read("halo:00").is_err());
    let shown = Pass::inviting(access(&node, Vec::new())).write();
    let cut = &shown[..shown.len() - 4];
    assert!(Source::read(cut).is_err(), "a cut text is no address");
}

#[test]
fn an_access_text_naming_no_coordinator_says_so() {
    run(|context| async move {
        let pass = Pass::inviting(access(&PrivateKey::from_seed(2), Vec::new()));
        let dir = tempfile::tempdir().unwrap();
        let joining = PrivateKey::from_seed(3);
        let source = Source::introduced(pass);
        let Err(why) = reached(&context, &joining, &source, dir.path()).await else {
            panic!("reached a node through no coordinator");
        };
        assert!(
            why.to_string().contains("no coordinator is listed"),
            "{why}"
        );
    });
}

/// The word a line has for the member `node` at `address`.
fn on_a_line(node: &PrivateKey, address: &str) -> String {
    format!("{}@{address}", hex::encode(node.public_key().as_ref()))
}

/// The text of an invite that leads to the node of seed 9 and names no coordinator.
fn leading_nowhere() -> String {
    Pass::inviting(access(&PrivateKey::from_seed(9), Vec::new())).write()
}

#[test]
fn a_line_leads_to_the_members_it_names_and_then_to_the_others_of_its_text() {
    let [other, shown] = [2, 9].map(PrivateKey::from_seed);
    let ways = |named: &[String]| -> Vec<(PublicKey, Option<String>)> {
        let sources = Source::handed(&leading_nowhere(), named).unwrap();
        let ways = sources.into_iter().map(|source| match source {
            Source::Access { pass, https } => (node_of(&pass).unwrap(), https),
            Source::Address(_) | Source::Network(_) => panic!("an access text leads to its nodes"),
        });
        ways.collect()
    };
    let web = || Some("wss://member.example:443".to_owned());
    let met = (shown.public_key(), None);
    assert_eq!(ways(&[]), std::slice::from_ref(&met));
    assert_eq!(
        ways(&[on_a_line(&other, "wss://member.example")]),
        [(other.public_key(), web()), met.clone()]
    );
    assert_eq!(
        ways(&[on_a_line(&shown, "wss://member.example")]),
        [(shown.public_key(), web())]
    );
    let no_key = (0..=u8::MAX)
        .map(|byte| [byte; 32])
        .find(|bytes| PublicKey::decode(Copying(bytes.as_slice())).is_err())
        .unwrap();
    let no_key = format!("{}@", hex::encode(no_key));
    let unread = ["", "00@", &no_key].map(|key| format!("{key}wss://member.example"));
    assert_eq!(ways(&unread), std::slice::from_ref(&met));
    assert_eq!(
        ways(&[on_a_line(&other, "tcp://member.example:9100")]),
        [met]
    );
}

#[test]
fn a_node_is_reached_at_the_web_address_its_line_names_with_no_coordinator_between() {
    run(|context| async move {
        let [node, joining] = [2, 3].map(PrivateKey::from_seed);
        let admission = Vouching {
            node: node.public_key(),
            invite: None,
            account: None,
        };
        let admission = Some(Arc::new(admission) as Arc<dyn halo::Admission>);
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().into();
        let member = started(&context.child("node"), &node, udp, admission);
        answering(&member);
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
        let listener = listener.await.unwrap();
        let at = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(member.relaying().serve(listener));

        let sources = Source::handed(&leading_nowhere(), &[on_a_line(&node, &at)]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let reached = reached_any(&context, &joining, &sources, dir.path());
        let reached = reached.await.unwrap();
        assert_eq!(reached.kept(), &Kept::Member(node.public_key()));
        assert_eq!(said(&reached.client).await, "there");
    });
}

#[test]
fn a_web_address_that_does_not_answer_is_named_as_what_failed() {
    run(|context| async move {
        let [node, joining] = [9, 3].map(PrivateKey::from_seed);
        let gone = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = format!("ws://{}", gone.local_addr().unwrap());
        drop(gone);
        let sources = Source::handed(&leading_nowhere(), &[on_a_line(&node, &at)]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let reached = reached_any(&context, &joining, &sources, dir.path());
        let Err(Error::Unreached(why)) = reached.await else {
            panic!("reached a node nothing answers for");
        };
        assert!(why.contains(&at), "{why}");
        assert!(why.contains("did not answer this computer"), "{why}");
    });
}

#[test]
fn a_named_member_that_does_not_answer_is_told_beside_a_node_nothing_leads_to() {
    run(|context| async move {
        let [node, other, joining] = [2, 9, 3].map(PrivateKey::from_seed);
        let gone = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = format!("ws://{}", gone.local_addr().unwrap());
        drop(gone);
        let sources = Source::handed(&leading_nowhere(), &[on_a_line(&node, &at)]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let reached = reached_any(&context, &joining, &sources, dir.path());
        let Err(why) = reached.await else {
            panic!("reached a node nothing answers for");
        };
        let nowhere = "has no address and no coordinator is listed to reach it through";
        assert_eq!(
            why.to_string(),
            format!(
                "none of the 2 nodes the invite names was reached: \
                 {at} did not answer this computer; {} {nowhere}",
                other.public_key()
            )
        );
    });
}

#[test]
fn a_line_ends_at_the_first_of_its_nodes_that_is_there_and_else_says_why_of_each() {
    let off = |node: u8| Err::<u8, _>(Error::Unreached(format!("node {node} is off")));
    let mut tried = Tried::default();
    assert!(tried.ended(off(1)).is_none());
    assert_eq!(tried.ended(Ok(2)).unwrap().unwrap(), 2);
    let why = |nodes: &[u8]| {
        let mut tried = Tried::default();
        for node in nodes {
            assert!(tried.ended(off(*node)).is_none());
        }
        tried.none_reached().to_string()
    };
    assert_eq!(why(&[]), "the invite names no node");
    assert_eq!(why(&[1]), "the node was not reached: node 1 is off");
    assert_eq!(
        why(&[1, 2, 2]),
        "none of the 3 nodes the invite names was reached: node 1 is off; node 2 is off"
    );
}

#[test]
fn an_invite_one_node_turns_away_is_tried_at_no_other() {
    let turned_away: Result<()> = Err(Error::Setup(SPENT.to_owned()));
    let ended = Tried::default().ended(turned_away).unwrap();
    assert_eq!(ended.unwrap_err().to_string(), SPENT);
}

#[test]
fn an_unreached_node_is_told_by_what_each_coordinator_did() {
    let key = PrivateKey::from_seed(9).public_key();
    let coordinators = [seat(key.clone(), Some("meet.example:9100".to_owned()))];
    let told = |step| unreached(&key, &coordinators, &[(key.clone(), step)], None).to_string();
    let steps = [
        (Unmet::Unreached, "did not answer this computer"),
        (Unmet::Unlinked, "holds no link to the node"),
        (Unmet::Declined, "turned this computer away"),
        (Unmet::Undialed { inside: true }, "inside one network"),
        (
            Unmet::Undialed { inside: false },
            "neither could open a path",
        ),
    ];
    for (step, words) in steps {
        let said = told(step);
        assert!(said.contains("meet.example:9100"), "{said}");
        assert!(said.contains(words), "{said}");
    }
    let listed_nowhere = unreached(&key, &[], &[], None).to_string();
    assert!(
        listed_nowhere.contains("no coordinator is listed"),
        "{listed_nowhere}"
    );
}

#[test]
fn a_computer_turned_away_with_an_invite_is_told_the_invite_is_spent_and_nothing_else() {
    let node = PrivateKey::from_seed(9).public_key();
    let coordinators = [seat(node.clone(), Some("meet.example:9100".to_owned()))];
    let shown = Proof::invited(&PrivateKey::from_seed(5), node.as_ref(), &[7; 32]);
    let told = |step| unreached(&node, &coordinators, &[(node.clone(), step)], Some(&shown));
    let Error::Setup(spent) = told(Unmet::Declined) else {
        panic!("another node would turn it away as well");
    };
    assert_eq!(spent, SPENT);
    let Error::Unreached(off) = told(Unmet::Unlinked) else {
        panic!("another node may be there");
    };
    assert!(off.contains("meet.example:9100"), "{off}");
}
