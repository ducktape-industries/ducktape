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
        let joined_at = match crate::run::kept_source(workspace)? {
            Some(Kept::Address(base)) => Some(base),
            Some(Kept::Member(_)) | None => None,
        };
        let joined_at = joined_at
            .map(|base| Client::using(reqwest::Client::builder(), base, Keepalive::CHROMIUM))
            .transpose()?
            .map(|client| client.asking_as(key.clone()));
        let members = Members::through(halo, workspace.dir())?;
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
        let unlinked = !self.members.linked();
        let joined_at = self.joined_at.clone().filter(|_| unlinked);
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
        self.tried.retain(|tried| tried.member() != way.member());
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

    use axum::Router;
    use axum::routing::{get, post};
    use blob::service::Source as _;
    use commonware_cryptography::Signer as _;
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
    use halo::{Class, Lane, Queues, Seat};
    use host::Tip;
    use node::Block;
    use node_client::wire::route;
    use statesync::{Anchor, Head};
    use tokio::io::{
        AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
    };
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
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

    pub(crate) fn member(context: &runtime::Context, seed: u64) -> (Halo, Seat) {
        let identity = PrivateKey::from_seed(seed);
        let key = identity.public_key();
        let config = halo::Config {
            egress_bytes_per_sec: None,
            udp: std::net::UdpSocket::bind("127.0.0.1:0").unwrap().into(),
            door: None,
            reach: halo::Https::shared(),
            queues: Queues::default(),
            admission: None,
            connections: Arc::default(),
            lanes: Some(vec![Lane {
                name: crate::HALO_LANE.into(),
                id: 2,
                cap: Class::Member,
                enabled: true,
                pinned: false,
                since: 0,
            }]),
        };
        let halo = Halo::start(context, identity, config).unwrap();
        let seat = Seat {
            key,
            halo: Some(format!("localhost:{}", halo.udp().unwrap().port())),
            https: None,
            validator: true,
        };
        (halo, seat)
    }

    fn answering(halo: &Halo, seed: u64) {
        let lane = crate::halo::bind(halo, std::num::NonZeroUsize::MIN).unwrap();
        let named = get(move || async move { seed.to_string() });
        let router = Router::new().route("/v1/named", named);
        tokio::spawn(crate::halo::served(lane, router));
    }

    async fn named(source: &Source) -> Option<u64> {
        told(source.client()).await
    }

    async fn told(client: Client) -> Option<u64> {
        let asked = client.http().ok()?;
        let asked = asked.get(format!("{}/v1/named", client.base()));
        let answer = asked.send().await.ok()?.text().await.ok()?;
        answer.parse().ok()
    }

    async fn asked_until(source: &Source, told: impl Fn(u64) -> bool) -> u64 {
        let mut moves = source.moves();
        loop {
            moves.borrow_and_update();
            let answer = named(source).await.filter(|answer| told(*answer));
            if let Some(answer) = answer {
                return answer;
            }
            moves.changed().await.unwrap();
        }
    }

    #[test]
    fn a_founder_asks_whichever_member_is_linked_and_the_next_once_that_one_is_gone() {
        runtime::Runner::default().start(|context| async move {
            let (founder, seat) = member(&context.child("founder"), 1);
            let mut seats = vec![seat];
            let mut others = BTreeMap::new();
            for (label, seed) in [("second", 2), ("third", 3)] {
                let (halo, seat) = member(&context.child(label), seed);
                answering(&halo, seed);
                seats.push(seat);
                others.insert(seed, halo);
            }
            for halo in others.values().chain([&founder]) {
                halo.seat(seats.clone());
            }
            let dir = tempfile::tempdir().unwrap();
            let workspace = Workspace::at(dir.path());
            let source = Source::of(&founder, &workspace, PrivateKey::from_seed(1)).unwrap();
            let first = asked_until(&source, |_| true).await;
            assert!(source.reachable());
            others.remove(&first).unwrap().stopped().await;
            let next = asked_until(&source, |answer| answer != first).await;
            assert!(others.contains_key(&next));
            others.remove(&next).unwrap().stopped().await;
            source.unreachable().await;
            assert_eq!(source.blob(id()).await, Err("no_member_linked"));
        });
    }

    /// Answers each ask with the number of the connection it came on.
    fn numbering(halo: &Halo) {
        let backlog = crate::LoadConfig::default().halo_lane_backlog;
        let lane = crate::halo::bind(halo, backlog).unwrap();
        tokio::spawn(async move {
            let mut taken: u64 = 0;
            while let Some(inbound) = lane.accept().await {
                taken += 1;
                tokio::spawn(numbered(BufReader::new(Box::pin(inbound.stream)), taken));
            }
        });
    }

    async fn numbered(
        mut asked: impl AsyncBufRead + AsyncWrite + Unpin,
        nth: u64,
    ) -> std::io::Result<()> {
        let nth = nth.to_string();
        let answer = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{nth}",
            nth.len()
        );
        loop {
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                let over = asked.read_line(&mut head).await? == 0;
                if over {
                    return Ok(());
                }
            }
            asked.write_all(answer.as_bytes()).await?;
            asked.flush().await?;
        }
    }

    /// The number of the connection the source keeps, once two asks went on it.
    async fn kept(source: &Source) -> u64 {
        let mut before = asked_until(source, |_| true).await;
        loop {
            let now = asked_until(source, |_| true).await;
            if now == before {
                return now;
            }
            before = now;
        }
    }

    #[test]
    fn an_ask_made_once_the_links_moved_goes_on_no_connection_kept_from_before() {
        runtime::Runner::default().start(|context| async move {
            let (own, seat) = member(&context.child("own"), 1);
            let (second, second_seat) = member(&context.child("second"), 2);
            numbering(&second);
            let mut seats = vec![seat, second_seat];
            for halo in [&own, &second] {
                halo.seat(seats.clone());
            }
            let dir = tempfile::tempdir().unwrap();
            let workspace = Workspace::at(dir.path());
            let source = Source::of(&own, &workspace, PrivateKey::from_seed(1)).unwrap();
            let kept = kept(&source).await;
            let mut moves = source.moves();
            let (third, third_seat) = member(&context.child("third"), 3);
            seats.push(third_seat);
            for halo in [&own, &second, &third] {
                halo.seat(seats.clone());
            }
            moves.changed().await.unwrap();
            assert_ne!(named(&source).await, Some(kept));
            assert!(asked_until(&source, |_| true).await > kept);
        });
    }

    async fn asked_in_turn(members: &mut Each<'_>, seed: u64) {
        loop {
            let (_ask, client) = members.next().await.unwrap();
            if told(client).await == Some(seed) {
                return;
            }
        }
    }

    #[test]
    fn a_member_that_links_later_is_asked_too_and_one_that_was_asked_again_once_it_is_back() {
        runtime::Runner::default().start(|context| async move {
            let (own, seat) = member(&context.child("own"), 1);
            let (second, second_seat) = member(&context.child("second"), 2);
            answering(&second, 2);
            let mut seats = vec![seat, second_seat];
            for halo in [&own, &second] {
                halo.seat(seats.clone());
            }
            let dir = tempfile::tempdir().unwrap();
            let workspace = Workspace::at(dir.path());
            let source = Source::of(&own, &workspace, PrivateKey::from_seed(1)).unwrap();
            let mut members = source.each();
            asked_in_turn(&mut members, 2).await;
            let (third, third_seat) = member(&context.child("third"), 3);
            answering(&third, 3);
            seats.push(third_seat);
            for halo in [&own, &second, &third] {
                halo.seat(seats.clone());
            }
            asked_in_turn(&mut members, 3).await;
            second.stopped().await;
            let (back, back_seat) = member(&context.child("back"), 2);
            answering(&back, 2);
            seats[1] = back_seat;
            for halo in [&own, &back, &third] {
                halo.seat(seats.clone());
            }
            asked_in_turn(&mut members, 2).await;
            assert_eq!(members.tried.len(), 2);
        });
    }

    #[test]
    fn a_node_that_kept_nothing_of_its_network_asks_its_member_over_the_lanes_it_tells() {
        runtime::Runner::default().start(|context| async move {
            let (own, seat) = member(&context.child("own"), 1);
            let (giver, given) = member(&context.child("giver"), 2);
            own.plane().lanes(Vec::new());
            answering(&giver, 2);
            let joined_at = Kept::Member(given.key.clone());
            for halo in [&own, &giver] {
                halo.seat([seat.clone(), given.clone()]);
            }
            crate::rejoin::tabled(&own, None, Some(&joined_at)).await;
            let dir = tempfile::tempdir().unwrap();
            let workspace = Workspace::at(dir.path());
            let source = Source::of(&own, &workspace, PrivateKey::from_seed(1)).unwrap();
            assert_eq!(asked_until(&source, |_| true).await, 2);
        });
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
        halo: Halo,
        seat: Seat,
        at: watch::Sender<u64>,
        asks: UnboundedReceiver<()>,
    }

    fn holding(context: &runtime::Context, seed: u64, answers: bool) -> Holding {
        let (halo, seat) = member(context, seed);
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
        let lane = crate::halo::bind(&halo, std::num::NonZeroUsize::MIN).unwrap();
        let router = Router::new()
            .route(route::STATUS, get(|| async { status() }))
            .route(route::SYNC_HOLD, post(hold));
        tokio::spawn(crate::halo::served(lane, router));
        Holding {
            halo,
            seat,
            at,
            asks,
        }
    }

    async fn waited(
        context: runtime::Context,
        later_answers: bool,
        passes: fn([watch::Sender<u64>; 2]) -> watch::Sender<u64>,
    ) -> u64 {
        let (own, seat) = member(&context.child("own"), 1);
        let mut first = holding(&context.child("first"), 2, true);
        let mut later = holding(&context.child("later"), 3, later_answers);
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let source = Source::of(&own, &workspace, PrivateKey::from_seed(1)).unwrap();
        let mut held = tokio::spawn(async move { source.hold(Some(4)).await });
        let mut seats = vec![seat, first.seat.clone()];
        for halo in [&own, &first.halo] {
            halo.seat(seats.clone());
        }
        heard(&mut first.asks, &mut held).await;
        seats.push(later.seat.clone());
        for halo in [&own, &first.halo, &later.halo] {
            halo.seat(seats.clone());
        }
        heard(&mut later.asks, &mut held).await;
        passes([first.at.clone(), later.at.clone()]).send_replace(9);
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

    #[test]
    fn a_node_waiting_for_a_block_hears_it_from_a_member_linked_after_one_that_stays_behind() {
        runtime::Runner::default().start(|context| async move {
            assert_eq!(waited(context, true, |[_, later]| later).await, 9);
        });
    }

    #[test]
    fn a_node_waiting_for_a_block_hears_it_while_another_member_leaves_its_ask_unanswered() {
        runtime::Runner::default().start(|context| async move {
            assert_eq!(waited(context, false, |[first, _]| first).await, 9);
        });
    }

    #[test]
    fn a_node_waiting_for_a_block_asks_a_member_that_refused_it_once_that_one_is_back() {
        runtime::Runner::default().start(|context| async move {
            let (own, seat) = member(&context.child("own"), 1);
            let (refuses, refusing) = member(&context.child("refuses"), 2);
            let mut behind = holding(&context.child("behind"), 3, true);
            let dir = tempfile::tempdir().unwrap();
            let workspace = Workspace::at(dir.path());
            let source = Source::of(&own, &workspace, PrivateKey::from_seed(1)).unwrap();
            let mut held = tokio::spawn(async move { source.hold(Some(4)).await });
            let mut seats = vec![seat, behind.seat.clone()];
            for halo in [&own, &behind.halo] {
                halo.seat(seats.clone());
            }
            heard(&mut behind.asks, &mut held).await;
            let key = refusing.key.clone();
            seats.push(refusing);
            for halo in [&own, &refuses] {
                halo.seat(seats.clone());
            }
            own.linked(&key).await;
            refuses.stopped().await;
            let mut back = holding(&context.child("back"), 2, true);
            seats.pop();
            seats.push(back.seat.clone());
            for halo in [&own, &back.halo] {
                halo.seat(seats.clone());
            }
            heard(&mut back.asks, &mut held).await;
            back.at.send_replace(9);
            let Response::Head(head) = held.await.unwrap().unwrap().head else {
                panic!("the hold gave no head");
            };
            assert_eq!(head.tip.height, 9);
        });
    }

    fn id() -> BlobId {
        let framed = blob::frame("part", b"unheld").unwrap();
        blob::id_of(abi::HashKind::Sha256, &framed).unwrap()
    }
}
