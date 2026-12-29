//! Where a node asks for what it lacks: any member it holds a halo link to, so none is the one it
//! depends on. The address it joined at is asked only while no link is open, for a host whose halo
//! reaches nobody; with neither, a request waits for the first link.
use std::sync::{Arc, Mutex, PoisonError};

use abi::BlobId;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::Stream;
use futures::stream::{FuturesUnordered, StreamExt as _};
use halo::Halo;
use halo_node::{Ask, Kept, Members, Unopened, Way};
use light::Followed;
use node_client::wire::Status;
use node_client::{HoldSource, Keepalive};
use statesync::{Exchange, Held, Response};
use tokio::sync::watch;

use crate::exchange::held_past;
use crate::{Client, Error, Result, Workspace};

#[derive(Clone)]
pub(crate) struct Source {
    members: Arc<Members>,
    key: PrivateKey,
    through: Arc<Mutex<Client>>,
    joined_at: Option<Client>,
    workspace: Workspace,
}

impl Source {
    pub(crate) fn of(halo: &Halo, workspace: &Workspace, key: PrivateKey) -> Result<Source> {
        Source::over(Members::through(halo, workspace.dir())?, workspace, key)
    }

    fn over(members: Members, workspace: &Workspace, key: PrivateKey) -> Result<Source> {
        let joined_at = match crate::run::kept_source(workspace)? {
            Some(Kept::Address(base)) => Some(base),
            Some(Kept::Member(_)) | None => None,
        };
        let joined_at = joined_at
            .map(|base| Client::using(reqwest::Client::builder(), base, Keepalive::CHROMIUM))
            .transpose()?
            .map(|client| client.asking_as(key.clone()));
        let through = members.client()?.asking_as(key.clone());
        Ok(Source {
            members: Arc::new(members),
            key,
            through: Arc::new(Mutex::new(through)),
            joined_at,
            workspace: workspace.clone(),
        })
    }

    pub(crate) fn client(&self) -> Client {
        match asked(self.members.linked(), self.joined_at.as_ref()) {
            Asked::JoinedAt(client) => client.clone(),
            Asked::AMember => self
                .through
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }

    fn turned(&self) {
        let Ok(next) = self.members.client() else {
            return;
        };
        let mut through = self.through.lock().unwrap_or_else(PoisonError::into_inner);
        *through = next.asking_as(self.key.clone());
    }

    fn asking(&self, way: &Way) -> Result<(Ask, Client)> {
        let ask = self.members.ask(way)?;
        let client = ask.client()?.asking_as(self.key.clone());
        Ok((ask, client))
    }

    /// A client that asks `member` alone, once a link leads to it.
    pub(crate) async fn once_linked(&self, member: &PublicKey) -> Result<(Ask, Client)> {
        let way = self.members.way_to(member).await;
        self.asking(&way)
    }

    /// The address this node joined at, while it holds no link to any member.
    pub(crate) fn joined_at_alone(&self) -> Option<Client> {
        self.joined_at.clone().filter(|_| !self.members.linked())
    }

    pub(crate) fn each(&self) -> Each<'_> {
        Each {
            source: self,
            joined_at: self.joined_at.clone(),
            tried: Vec::new(),
        }
    }

    async fn first_past(&self, past: Option<u64>) -> Result<(Option<PublicKey>, Option<Held>)> {
        let asked = |of: Option<Ask>, client: Client| async move {
            let held = held_past(&client, past).await;
            (of, held)
        };
        let joined_at = self.joined_at_alone();
        let mut asks = FuturesUnordered::new();
        asks.extend(joined_at.map(|client| asked(None, client)));
        let mut tried = Vec::new();
        let mut refused = None;
        loop {
            while past.is_some() || asks.is_empty() {
                let Some(way) = self.members.untried(&tried) else {
                    break;
                };
                let (ask, client) = self.asking(&way)?;
                asks.push(asked(Some(ask), client));
                tried.push(way);
            }
            let unheld = asks.is_empty();
            if let Some(error) = refused.take_if(|_| unheld) {
                return Err(error);
            }
            tokio::select! {
                Some((ask, held)) = asks.next() => {
                    match (held, ask.as_ref().and_then(Ask::unopened)) {
                        (Err(error), Some(Unopened::NoNode | Unopened::Refused)) => {
                            refused = Some(error);
                        }
                        (Err(_), Some(Unopened::Unlinked)) => {}
                        (held, _) => return Ok((ask.map(|ask| ask.member().clone()), held?)),
                    }
                }
                () = self.members.links_past(&tried), if past.is_some() || unheld => {}
            }
        }
    }

    pub(crate) fn reachable(&self) -> bool {
        self.members.linked() || self.joined_at.is_some()
    }

    pub(crate) async fn unreachable(&self) {
        let mut moves = self.members.moves();
        loop {
            moves.borrow_and_update();
            let unreachable = !self.reachable();
            if unreachable {
                return;
            }
            let ended = moves.changed().await.is_err();
            if ended {
                return std::future::pending().await;
            }
        }
    }
}

pub(crate) struct Each<'a> {
    source: &'a Source,
    joined_at: Option<Client>,
    tried: Vec<Way>,
}

impl Each<'_> {
    pub(crate) async fn next(&mut self) -> Result<(Option<Ask>, Client)> {
        let members = &self.source.members;
        let unlinked = !members.linked();
        if let Some(client) = self.joined_at.take_if(|_| unlinked) {
            return Ok((None, client));
        }
        let way = loop {
            match members.untried(&self.tried) {
                Some(way) => break way,
                None => members.links_past(&self.tried).await,
            }
        };
        self.tried.retain(|tried| tried.member != way.member);
        self.tried.push(way.clone());
        let (ask, client) = self.source.asking(&way)?;
        Ok((Some(ask), client))
    }
}

enum Asked<'a> {
    AMember,
    JoinedAt(&'a Client),
}

fn asked(linked: bool, joined_at: Option<&Client>) -> Asked<'_> {
    match (linked, joined_at) {
        (false, Some(client)) => Asked::JoinedAt(client),
        (true, _) | (false, None) => Asked::AMember,
    }
}

impl Exchange for Source {
    type Error = Error;

    async fn exchange(&self, request: statesync::Request) -> Result<Response> {
        crate::exchange::answered(&self.client(), &request).await
    }

    async fn hold(&self, past: Option<u64>) -> Result<Held> {
        loop {
            let (member, held) = self.first_past(past).await?;
            if let Some(member) = member {
                self.members.turn_to(&member).await;
            }
            if let Some(held) = held {
                self.turned();
                return Ok(held);
            }
        }
    }

    async fn trusted(&self) -> Result<Followed> {
        crate::known::trusted(&self.workspace, &self.client(), &self.key).await
    }

    fn stream_blobs(&self, ids: Vec<BlobId>) -> impl Stream<Item = Result<Option<Vec<u8>>>> + Send {
        crate::streamed_blobs(self.client(), ids)
    }

    fn founded(&self) -> Option<u64> {
        let descriptor = self.workspace.descriptor().ok()?;
        Some(descriptor.time)
    }

    async fn turn(&self) {
        self.members.turn().await;
        self.turned();
    }
}

impl HoldSource for Source {
    async fn status(&self) -> node_client::Result<Status> {
        self.client().status().await
    }

    async fn hold_blobs(&self, hold: &node::Frame) -> node_client::Result<node_client::BlobsHeld> {
        self.client().hold_blobs(hold).await
    }
}

impl blob::service::Source for Source {
    async fn blob(&self, id: BlobId) -> std::result::Result<Option<Vec<u8>>, &'static str> {
        if !self.reachable() {
            return Err("no_member_linked");
        }
        let mut answers = self
            .client()
            .blobs(&[id])
            .await
            .map_err(|error| error.transient().unwrap_or("source_refused"))?;
        match answers.pop() {
            Some(answer) if answers.is_empty() => answer.held().map_err(|_| "source_unserved"),
            _ => Err("source_misanswered"),
        }
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.members.moves()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::net::Ipv4Addr;

    use axum::Router;
    use axum::routing::{get, post};
    use blob::service::Source as _;
    use commonware_cryptography::Signer as _;
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
    use halo::nat::{self, Internet};
    use halo::sim::{SimLink, SimNet, SimStream};
    use halo::{Class, Lane, Paced, Pacer, Plane, Queues, Seat, Streams};
    use host::Tip;
    use node::Block;
    use node_client::wire::route;
    use statesync::{Anchor, Head};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    use super::*;

    #[test]
    fn the_address_a_node_joined_at_is_asked_only_while_no_member_is_linked() {
        let joined_at = Client::new("http://127.0.0.1:9");
        assert!(matches!(asked(true, Some(&joined_at)), Asked::AMember));
        assert!(matches!(asked(true, None), Asked::AMember));
        assert!(matches!(asked(false, Some(&joined_at)), Asked::JoinedAt(_)));
        assert!(matches!(asked(false, None), Asked::AMember));
    }

    fn key(seed: u64) -> PublicKey {
        PrivateKey::from_seed(seed).public_key()
    }

    /// The link the member of `seed` holds once `ended` of its links have ended.
    pub(crate) fn way(seed: u64, ended: u64) -> Way {
        Way {
            member: key(seed),
            since_ms: 0,
            ended,
        }
    }

    fn lane() -> Lane {
        Lane {
            name: crate::HALO_LANE.into(),
            id: 2,
            cap: Class::Member,
            enabled: true,
            pinned: false,
            since: 0,
        }
    }

    /// A node and the members it asks, over halo's in-memory medium. Who holds a link to it, and when
    /// one ends, is what the test says and nothing else.
    pub(crate) struct Links {
        pub(crate) source: Source,
        own: Plane<SimLink>,
        net: Arc<SimNet>,
        seats: Arc<halo::Members>,
        standing: Arc<watch::Sender<Vec<Way>>>,
        _dir: tempfile::TempDir,
    }

    impl Links {
        /// The node of seed 1 beside the members of `seeds`, none of them linked yet.
        pub(crate) fn beside(seeds: &[u64]) -> Links {
            let net = SimNet::new();
            let seats: Arc<halo::Members> = Arc::default();
            seats.seat([1].iter().chain(seeds).map(|seed| Seat {
                key: key(*seed),
                halo: None,
                https: None,
                validator: true,
            }));
            let own = joined(&net, &seats, 1);
            let order: Vec<PublicKey> = seeds.iter().map(|seed| key(*seed)).collect();
            let (order, turns) = watch::channel(order);
            let (standing, linked) = watch::channel(Vec::new());
            let standing = Arc::new(standing);
            tokio::spawn(following(turns, standing.clone()));
            let dir = tempfile::tempdir().unwrap();
            let order = Arc::new(order);
            let members = Members::over(own.clone(), dir.path(), order, linked).unwrap();
            let workspace = Workspace::at(dir.path());
            let source = Source::over(members, &workspace, PrivateKey::from_seed(1)).unwrap();
            Links {
                source,
                own,
                net,
                seats,
                standing,
                _dir: dir,
            }
        }

        /// Says who holds a link from now on, the one asked first leading, and returns once the node
        /// was told. No connection ends by it.
        pub(crate) async fn stand(&self, ways: impl IntoIterator<Item = Way>) {
            let mut moves = self.source.moves();
            let before = *moves.borrow_and_update();
            self.standing.send_replace(ways.into_iter().collect());
            moves.wait_for(|moves| *moves > before).await.unwrap();
        }

        /// The halo of the member of `seed`, with no node there to take what it is asked.
        fn halo(&self, seed: u64) -> Plane<SimLink> {
            joined(&self.net, &self.seats, seed)
        }

        pub(crate) fn member(&self, seed: u64, node: Router) -> Member {
            let halo = self.halo(seed);
            let taking = Taking(crate::halo::bind(&halo).unwrap());
            let (standing, gone) = oneshot::channel();
            let serving = axum::serve(taking, node).with_graceful_shutdown(async move {
                let _: std::result::Result<(), _> = gone.await;
            });
            Member {
                standing,
                serving: tokio::spawn(serving.into_future()),
                _halo: halo,
            }
        }

        fn refusals(&self) -> u64 {
            self.own.traffic(None, 1).total.open_failures
        }
    }

    fn joined(net: &Arc<SimNet>, seats: &Arc<halo::Members>, seed: u64) -> Plane<SimLink> {
        let link = Arc::new(net.join(key(seed)));
        let plane = Plane::new(link, seats.clone(), Pacer::unlimited());
        plane.lanes(vec![lane()]);
        plane
    }

    /// Has the links stand in the order the node turns its members to.
    async fn following(
        mut turns: watch::Receiver<Vec<PublicKey>>,
        standing: Arc<watch::Sender<Vec<Way>>>,
    ) {
        while turns.changed().await.is_ok() {
            let order = turns.borrow_and_update().clone();
            let nth = |way: &Way| order.iter().position(|member| *member == way.member);
            standing.send_modify(|ways| ways.sort_by_key(nth));
        }
    }

    /// A member that serves its node until this goes.
    pub(crate) struct Member {
        standing: oneshot::Sender<()>,
        serving: JoinHandle<std::io::Result<()>>,
        _halo: Plane<SimLink>,
    }

    impl Member {
        /// Returns once every connection it took is closed.
        async fn gone(self) {
            drop(self.standing);
            self.serving.await.unwrap().unwrap();
        }
    }

    struct Taking(Arc<Streams<SimLink>>);

    impl axum::serve::Listener for Taking {
        type Io = std::pin::Pin<Box<Paced<SimStream>>>;
        type Addr = ();

        async fn accept(&mut self) -> (Self::Io, ()) {
            let Some(inbound) = self.0.accept().await else {
                return std::future::pending().await;
            };
            (Box::pin(inbound.stream), ())
        }

        fn local_addr(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn member(context: &runtime::Context, internet: &Internet, seed: u8) -> (Halo, Seat) {
        let identity = PrivateKey::from_seed(seed.into());
        let key = identity.public_key();
        let public = Ipv4Addr::new(203, 0, 113, seed);
        let udp = nat::Router::new(nat::Kind::Open, public, internet).behind(9100);
        let config = halo::Config {
            egress_bytes_per_sec: None,
            udp: udp.unwrap().into(),
            door: None,
            reach: halo::Https::shared(),
            queues: Queues::default(),
            admission: None,
            connections: Arc::default(),
            lanes: Some(vec![lane()]),
        };
        let halo = Halo::start(context, identity, config).unwrap();
        let seat = Seat {
            key,
            halo: Some(format!("{public}:9100")),
            https: None,
            validator: true,
        };
        (halo, seat)
    }

    fn named(seed: u64) -> Router {
        Router::new().route("/v1/named", get(move || async move { seed.to_string() }))
    }

    async fn told(client: Client) -> Option<u64> {
        let asked = client.http().ok()?;
        let asked = asked.get(format!("{}/v1/named", client.base()));
        let answer = asked.send().await.ok()?.text().await.ok()?;
        answer.parse().ok()
    }

    #[tokio::test]
    async fn a_founder_asks_whichever_member_is_linked_and_the_next_once_that_one_is_gone() {
        let links = Links::beside(&[2, 3]);
        let [second, third] = [2, 3].map(|seed| links.member(seed, named(seed)));
        links.stand([way(2, 0), way(3, 0)]).await;
        assert!(links.source.reachable());
        assert_eq!(told(links.source.client()).await, Some(2));
        links.stand([way(3, 0)]).await;
        second.gone().await;
        assert_eq!(told(links.source.client()).await, Some(3));
        links.stand([]).await;
        third.gone().await;
        links.source.unreachable().await;
        let unlinked = links.source.blob(id()).await;
        assert_eq!(unlinked, Err("no_member_linked"));
    }

    #[tokio::test]
    async fn an_ask_made_once_the_links_moved_goes_on_no_connection_kept_from_before() {
        let links = Links::beside(&[2, 3]);
        let _members = [2, 3].map(|seed| links.member(seed, named(seed)));
        links.stand([way(2, 0), way(3, 0)]).await;
        for _ in 0..2 {
            assert_eq!(told(links.source.client()).await, Some(2));
        }
        links.stand([way(3, 0)]).await;
        assert_eq!(told(links.source.client()).await, Some(3));
    }

    async fn next_told(members: &mut Each<'_>) -> Option<u64> {
        let (_ask, client) = members.next().await.unwrap();
        told(client).await
    }

    #[tokio::test]
    async fn a_member_that_links_later_is_asked_too_and_one_that_was_asked_again_once_it_is_back() {
        let links = Links::beside(&[2, 3]);
        let second = links.member(2, named(2));
        links.stand([way(2, 0)]).await;
        let mut members = links.source.each();
        assert_eq!(next_told(&mut members).await, Some(2));
        let _third = links.member(3, named(3));
        links.stand([way(2, 0), way(3, 0)]).await;
        assert_eq!(next_told(&mut members).await, Some(3));
        links.stand([way(3, 0)]).await;
        second.gone().await;
        let _back = links.member(2, named(2));
        links.stand([way(2, 1), way(3, 0)]).await;
        assert_eq!(next_told(&mut members).await, Some(2));
        assert_eq!(members.tried.len(), 2);
    }

    #[test]
    fn a_node_that_kept_nothing_of_its_network_asks_its_member_over_the_lanes_it_tells() {
        runtime::Runner::default().start(|context| async move {
            let internet = Internet::default();
            let (own, seat) = member(&context.child("own"), &internet, 1);
            let (giver, given) = member(&context.child("giver"), &internet, 2);
            own.plane().lanes(Vec::new());
            let lane = crate::halo::bind(giver.plane()).unwrap();
            tokio::spawn(crate::halo::served(lane, named(2)));
            let joined_at = Kept::Member(given.key.clone());
            for halo in [&own, &giver] {
                halo.seat([seat.clone(), given.clone()]);
            }
            crate::rejoin::tabled(&own, None, Some(&joined_at)).await;
            let dir = tempfile::tempdir().unwrap();
            let workspace = Workspace::at(dir.path());
            let source = Source::of(&own, &workspace, PrivateKey::from_seed(1)).unwrap();
            let mut moves = source.moves();
            while told(source.client()).await != Some(2) {
                moves.changed().await.unwrap();
            }
        });
    }

    #[tokio::test]
    async fn a_member_takes_every_connection_that_came_before_its_node_took_the_first() {
        let links = Links::beside(&[2]);
        let (member, halo) = (key(2), links.halo(2));
        let _untaken = crate::halo::bind(&halo).unwrap();
        let mut opened = Vec::new();
        for _ in 0..1000 {
            let connection = links
                .own
                .open(crate::HALO_LANE, &member, Class::Member, &[]);
            opened.push(connection.await.unwrap());
        }
    }

    fn framed(bytes: &[u8]) -> bytes::Bytes {
        let len = u32::try_from(bytes.len()).unwrap().to_le_bytes();
        [&len[..], bytes].concat().into()
    }

    fn head_at(height: u64) -> bytes::Bytes {
        let genesis = Block::genesis(b"pond", 0);
        let head = Head {
            tip: Tip {
                height,
                ..genesis.tip()
            },
            anchor: Anchor::Genesis(genesis),
            targets: BTreeMap::new(),
        };
        framed(&abi::encode(&Response::Head(head)))
    }

    pub(crate) fn status() -> Vec<u8> {
        abi::encode(&Status {
            network: "pond".into(),
            time: 0,
            block_time_ms: 1,
            epoch_length: 1,
            height: 0,
            tip: [0; 32],
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: crate::NODE_CONTRACT,
            genesis: [0; 32],
            roles: Default::default(),
        })
    }

    struct Holding {
        at: watch::Sender<u64>,
        asks: UnboundedReceiver<()>,
        _member: Member,
    }

    fn holding(links: &Links, seed: u64, answers: bool) -> Holding {
        let (asked, asks) = unbounded_channel();
        let at = watch::Sender::new(4);
        let height = at.subscribe();
        let hold = move || {
            let mut at = height.clone();
            let head = head_at(*at.borrow_and_update());
            let heights = futures::stream::unfold(at, |mut at| async move {
                at.changed().await.ok()?;
                let line = framed(&at.borrow_and_update().to_le_bytes());
                Some((line, at))
            });
            let head = futures::stream::once(async move { head });
            let lines = head.chain(heights).map(Ok::<_, std::io::Error>);
            let _ = asked.send(());
            async move {
                if !answers {
                    std::future::pending::<()>().await;
                }
                axum::body::Body::from_stream(lines)
            }
        };
        let node = Router::new()
            .route(route::STATUS, get(|| async { status() }))
            .route(route::SYNC_HOLD, post(hold));
        Holding {
            at,
            asks,
            _member: links.member(seed, node),
        }
    }

    async fn waited(
        later_answers: bool,
        passes: fn([watch::Sender<u64>; 2]) -> watch::Sender<u64>,
    ) -> u64 {
        let links = Links::beside(&[2, 3]);
        let mut first = holding(&links, 2, true);
        let mut later = holding(&links, 3, later_answers);
        let mut held = waiting(&links);
        links.stand([way(2, 0)]).await;
        heard(&mut first.asks, &mut held).await;
        links.stand([way(2, 0), way(3, 0)]).await;
        heard(&mut later.asks, &mut held).await;
        passes([first.at.clone(), later.at.clone()]).send_replace(9);
        height_of(held).await
    }

    fn waiting(links: &Links) -> JoinHandle<Result<Held>> {
        let source = links.source.clone();
        tokio::spawn(async move { source.hold(Some(4)).await })
    }

    async fn height_of(held: JoinHandle<Result<Held>>) -> u64 {
        let Response::Head(head) = held.await.unwrap().unwrap().head else {
            panic!("the hold gave no head");
        };
        head.tip.height
    }

    async fn heard(asks: &mut UnboundedReceiver<()>, held: &mut JoinHandle<Result<Held>>) {
        tokio::select! {
            asked = asks.recv() => asked.unwrap(),
            ended = held => panic!("the wait ended early: {:?}", ended.unwrap().err()),
        }
    }

    #[tokio::test]
    async fn a_node_waiting_for_a_block_hears_it_from_a_member_linked_after_one_that_stays_behind()
    {
        assert_eq!(waited(true, |[_, later]| later).await, 9);
    }

    #[tokio::test]
    async fn a_node_waiting_for_a_block_hears_it_while_another_member_leaves_its_ask_unanswered() {
        assert_eq!(waited(false, |[first, _]| first).await, 9);
    }

    #[tokio::test]
    async fn a_node_waiting_for_a_block_asks_a_member_that_refused_it_once_that_one_is_back() {
        let links = Links::beside(&[2, 3]);
        let refuses = links.halo(2);
        let mut behind = holding(&links, 3, true);
        let mut held = waiting(&links);
        links.stand([way(3, 0)]).await;
        heard(&mut behind.asks, &mut held).await;
        links.stand([way(2, 0), way(3, 0)]).await;
        while links.refusals() == 0 {
            assert!(!held.is_finished(), "the wait ended early");
            tokio::task::yield_now().await;
        }
        links.stand([way(3, 0)]).await;
        drop(refuses);
        let mut back = holding(&links, 2, true);
        links.stand([way(2, 1), way(3, 0)]).await;
        heard(&mut back.asks, &mut held).await;
        back.at.send_replace(9);
        assert_eq!(height_of(held).await, 9);
    }

    fn id() -> BlobId {
        let framed = blob::frame("part", b"unheld").unwrap();
        blob::id_of(abi::HashKind::Sha256, &framed).unwrap()
    }
}
