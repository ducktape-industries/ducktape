use std::collections::{BTreeMap, BTreeSet};
use std::future::ready;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use abi::{AccountNumber, Root};
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse as _;
use axum::routing::post;
use commonware_cryptography::{Signer as _, ed25519};
use commonware_runtime::Supervisor as _;
use futures::FutureExt as _;
use halo::{Members, Seat};
use node::{Frame, Signing as _, Steady};
use tokio::sync::Semaphore;
use tower::ServiceExt as _;

use super::{Asker, Keys, Known, Party, Read, Turn, Turns, asker, locked, weighed};
use crate::Error;
use crate::view::tests::{ACCOUNT, Founded, NETWORK, founded, person, reader};
use crate::view::{Current, Views};
use crate::wire::health::By;
use crate::wire::{REQUEST_HEAD_BYTES, SESSION_MESSAGE_BYTES};

/// The room of one turn holds this many of the asks a flood is made of.
const HELD: usize = 16;
const BODY: usize = SESSION_MESSAGE_BYTES / HELD - REQUEST_HEAD_BYTES;

type Asked = Pin<Box<dyn Future<Output = crate::Result<()>> + Send>>;

/// What a test says of each key.
#[derive(Default)]
struct Book {
    accounts: Mutex<BTreeMap<Vec<u8>, AccountNumber>>,
    kept: BTreeSet<Vec<u8>>,
    moves: AtomicU8,
}

impl Book {
    fn gives(&self, key: &[u8], account: Option<AccountNumber>) {
        let mut accounts = locked(&self.accounts);
        match account {
            Some(account) => accounts.insert(key.to_vec(), account),
            None => accounts.remove(key),
        };
        self.moves.fetch_add(1, Ordering::Relaxed);
    }
}

impl Known for Book {
    fn state(&self) -> Option<Root> {
        Some(Root([self.moves.load(Ordering::Relaxed); 32]))
    }

    fn account(&self, key: &[u8]) -> Option<AccountNumber> {
        locked(&self.accounts).get(key).copied()
    }

    fn linked_as(&self, key: &[u8]) -> Option<By> {
        self.kept.contains(key).then_some(By::Halo)
    }
}

fn known_by(known: Arc<dyn Known>, at_once: usize) -> Arc<Turns> {
    Arc::new(Turns::new(NonZeroUsize::new(at_once).unwrap(), known))
}

/// The turns of a node that knows nobody.
pub(crate) fn turns(at_once: usize) -> Arc<Turns> {
    known_by(Arc::new(Book::default()), at_once)
}

/// The turns of a node with one turn that says `key` is `account`'s.
pub(crate) fn knowing(key: &[u8], account: AccountNumber) -> Arc<Turns> {
    let book = Book::default();
    book.gives(key, Some(account));
    known_by(Arc::new(book), 1)
}

/// The newest state of the founded network, and the turns of a node with one turn that knows of
/// each key what that state says, and that its own is a member's.
pub(crate) fn known_at(founded: &Founded) -> (Arc<Views<Steady<Context>>>, Arc<Turns>) {
    let views = viewed(founded);
    let members = Members::default();
    members.seat([Seat {
        key: founded.key.public_key(),
        halo: None,
        https: None,
        validator: true,
    }]);
    let keys = Keys::new(views.clone());
    keys.seating(Arc::new(members));
    (views, known_by(Arc::new(keys), 1))
}

type Context = commonware_runtime::tokio::Context;

/// The newest state of the founded network.
fn viewed(founded: &Founded) -> Arc<Views<Steady<Context>>> {
    let current = Current::new();
    current.views.store(Some(founded.next.clone()));
    let context = founded.context.child("views");
    Arc::new(Views::new(Arc::new(current), context))
}

pub(crate) fn stranger() -> Asker {
    turns(1).asked(0)
}

/// Asks of one party, none of which ends before [`Flood::over`].
pub(crate) struct Flood {
    turns: Arc<Turns>,
    ends: Arc<Semaphore>,
    asks: Vec<Asked>,
}

impl Flood {
    /// Strangers' asks on a node of one turn, as many as it takes.
    pub(crate) fn filling() -> Flood {
        let mut flood = Flood::of(&turns(1));
        flood.fills(&Party::Strangers);
        flood
    }

    pub(crate) fn of(turns: &Arc<Turns>) -> Flood {
        Flood {
            turns: turns.clone(),
            ends: Arc::new(Semaphore::new(0)),
            asks: Vec::new(),
        }
    }

    pub(crate) fn stranger(&self) -> Asker {
        self.turns.asked(BODY)
    }

    /// An ask from `account`, by a key of its own this node read already.
    pub(crate) fn account(&self, account: AccountNumber) -> Asker {
        let asker = self.stranger().of(account.to_be_bytes().to_vec());
        let read = Read {
            account: Some(account),
            state: self.turns.known.state(),
        };
        *locked(&asker.signer.as_ref().unwrap().read) = Some(read);
        asker
    }

    /// Asks as `party` for as long as it is taken.
    pub(crate) fn fills(&mut self, party: &Party) {
        while self.asks_as(party).is_ok() {}
    }

    /// One ask more of `party`, as far as it goes at once: refused, or waiting, or at work.
    fn asks_as(&mut self, party: &Party) -> crate::Result<()> {
        let (asker, party, ends) = (self.stranger(), party.clone(), self.ends.clone());
        let mut asked: Asked = Box::pin(async move {
            let turn = asker.turn(&party, |line| &line.turns).await?;
            drop(ends.acquire().await);
            drop(turn);
            Ok(())
        });
        match asked.as_mut().now_or_never() {
            Some(answered) => answered,
            None => {
                self.asks.push(asked);
                Ok(())
            }
        }
    }

    pub(crate) async fn over(&mut self) {
        self.ends.close();
        for asked in self.asks.drain(..) {
            asked.await.unwrap();
        }
    }

    fn held(&self) -> usize {
        locked(&self.turns.lines).room.held()
    }

    /// How many asks of `party` this node works on or keeps waiting.
    pub(crate) fn asks_of(&self, party: &Party) -> usize {
        let lines = locked(&self.turns.lines);
        lines.of.get(party).map_or(0, |line| line.asks)
    }
}

/// The next turn of whoever `asker` is.
async fn turn(asker: &Asker) -> crate::Result<Turn> {
    let party = asker.party().await?;
    asker.turn(&party, |line| &line.turns).await
}

fn at_once(asker: &Asker) -> bool {
    matches!(turn(asker).now_or_never(), Some(Ok(_)))
}

fn refused(asker: &Asker) -> bool {
    matches!(turn(asker).now_or_never(), Some(Err(Error::Full)))
}

#[tokio::test]
async fn a_flood_of_strangers_fills_the_room_and_what_comes_after_is_refused_at_once() {
    let mut flood = Flood::filling();
    assert_eq!(flood.asks.len(), HELD);
    assert!(flood.held() <= SESSION_MESSAGE_BYTES);
    assert!(refused(&flood.stranger()));
    flood.over().await;
    assert!(
        locked(&flood.turns.lines).of.is_empty(),
        "nothing is kept of it"
    );
    assert_eq!(flood.held(), 0);
    assert!(at_once(&flood.stranger()));
}

#[tokio::test]
async fn whoever_has_a_standing_is_served_at_once_in_the_middle_of_a_flood() {
    let book = Book {
        kept: [vec![1; 32]].into(),
        ..Book::default()
    };
    let mut flood = Flood::of(&known_by(Arc::new(book), 1));
    flood.fills(&Party::Strangers);
    flood.fills(&Party::Unmet);
    assert!(at_once(&flood.account(7)));
    assert!(at_once(&flood.stranger().of(vec![1; 32])));
    assert_eq!(flood.account(7).work(ready(3)).await.unwrap(), 3);
    assert_eq!(flood.account(7).offload(|| 5).await.unwrap(), 5);
    flood.over().await;
}

#[tokio::test]
async fn a_newcomer_is_served_beside_accounts_that_fill_the_room_and_after_the_strangers_before_it()
{
    let mut flood = Flood::of(&turns(1));
    flood.fills(&Party::Account(7));
    assert!(at_once(&flood.stranger()), "its line is its own");
    let (first, second) = (flood.stranger(), flood.stranger());
    let working = turn(&first).await.unwrap();
    let mut waiting = Box::pin(turn(&second));
    assert!(waiting.as_mut().now_or_never().is_none());
    drop(working);
    drop(waiting.await.unwrap());
    flood.over().await;
}

#[tokio::test]
async fn accounts_that_flood_leave_each_other_an_even_share() {
    let mut flood = Flood::of(&turns(1));
    flood.fills(&Party::Account(1));
    assert_eq!(flood.asks.len(), HELD, "alone it may fill the room");
    flood.fills(&Party::Account(2));
    assert_eq!(flood.asks.len(), HELD + HELD / 2, "beside it, its half");
    assert!(refused(&flood.account(1)));
    assert!(at_once(&flood.account(3)), "a third is taken all the same");
    flood.over().await;
}

#[tokio::test]
async fn whose_a_relayed_frame_is_waits_in_no_line() {
    let book = Arc::new(Book::default());
    book.gives(b"key", Some(7));
    let turns = known_by(book.clone(), 1);
    assert_eq!(
        turns.party_of(b"key".to_vec()).await.unwrap(),
        Party::Account(7)
    );
    let mut flood = Flood::of(&turns);
    flood.fills(&Party::Account(7));
    flood.fills(&Party::Unmet);
    book.gives(b"key", Some(8));
    let party = turns.party_of(b"key".to_vec()).await;
    assert_eq!(
        party.unwrap(),
        Party::Account(8),
        "what was read of it had gone stale"
    );
    let party = turns.party_of(b"another".to_vec()).await;
    assert_eq!(party.unwrap(), Party::Strangers);
    flood.over().await;
}

#[tokio::test]
async fn an_ask_keeps_its_turn_until_its_work_ends_though_its_asker_left() {
    let turns = turns(1);
    let ends = Arc::new(Semaphore::new(0));
    let (asker, work) = (turns.asked(0), ends.clone());
    let mut asked = Box::pin(asker.work(async move { drop(work.acquire().await) }));
    assert!(asked.as_mut().now_or_never().is_none());
    drop(asked);
    let next = turns.asked(0);
    let mut waiting = Box::pin(turn(&next));
    assert!(waiting.as_mut().now_or_never().is_none());
    ends.close();
    drop(waiting.await.unwrap());
}

#[tokio::test]
async fn a_frame_the_pool_is_slow_to_take_keeps_no_read_of_its_sender_waiting() {
    let turns = turns(1);
    let ends = Arc::new(Semaphore::new(0));
    let (asker, taken) = (turns.asked(0), ends.clone());
    let mut taking = Box::pin(asker.submit(|from| async move {
        drop(taken.acquire().await);
        from
    }));
    assert!(taking.as_mut().now_or_never().is_none());
    assert!(at_once(&asker), "its reads go on");
    let mut next = Box::pin(asker.submit(ready));
    assert!(
        next.as_mut().now_or_never().is_none(),
        "its next frame waits"
    );
    ends.close();
    assert_eq!(taking.await.unwrap(), Party::Strangers);
    assert_eq!(next.await.unwrap(), Party::Strangers);
}

/// What a request with `body` weighs, and how much of the body its handler still reads.
async fn weight_and_body(body: Body) -> (usize, usize) {
    let turns = turns(1);
    let told = Arc::new(Mutex::new(None));
    let (reading, telling) = (turns.clone(), told.clone());
    let handled = move |request: Request| async move {
        let (parts, body) = request.into_parts();
        let weight = asker(&parts, &reading).bytes;
        let read = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        *locked(&telling) = Some((weight, read.len()));
    };
    let routes = Router::new()
        .route("/", post(handled))
        .layer(axum::middleware::from_fn_with_state(turns, weighed));
    let request = Request::post("/").body(body).unwrap();
    assert_eq!(
        routes.oneshot(request).await.unwrap().status(),
        StatusCode::OK
    );
    let told = locked(&told).take();
    told.unwrap()
}

#[tokio::test]
async fn a_request_that_states_no_length_weighs_what_arrives_and_not_the_most_it_could_carry() {
    let arriving = [vec![0u8; 60], vec![0u8; 40]].map(Ok::<_, std::io::Error>);
    let body = Body::from_stream(futures::stream::iter(arriving));
    assert_eq!(weight_and_body(body).await, (REQUEST_HEAD_BYTES + 100, 100));
}

#[test]
fn a_coordinator_this_node_keeps_a_link_to_waits_behind_no_stranger() {
    founded(|founded| async move {
        let coordinator = ed25519::PrivateKey::from_seed(13);
        let members = Members::default();
        members.coordinate([Seat {
            key: coordinator.public_key(),
            halo: None,
            https: None,
            validator: false,
        }]);
        let keys = Keys::new(viewed(&founded));
        keys.seating(Arc::new(members));
        let turns = known_by(Arc::new(keys), 1);
        let mut flood = Flood::of(&turns);
        flood.fills(&Party::Unmet);
        let asked = proven(&turns.asked(0), signed(&founded, &coordinator)).await;
        let key = coordinator.public_key().as_ref().to_vec();
        assert_eq!(asked.unwrap(), Some(Party::Node(key)));
        flood.over().await;
    });
}

#[test]
fn a_halo_waits_in_its_own_line_whichever_account_named_its_key_as_a_reader() {
    founded(|founded| async move {
        let members = Arc::new(Members::default());
        let keys = Keys::new(viewed(&founded));
        keys.seating(members.clone());
        let turns = known_by(Arc::new(keys), 1);
        let asked = async || proven(&turns.asked(0), signed(&founded, &reader())).await;
        assert_eq!(asked().await.unwrap(), Some(Party::Account(ACCOUNT)));
        members.seat([Seat {
            key: reader().public_key(),
            halo: None,
            https: None,
            validator: false,
        }]);
        let key = reader().public_key().as_ref().to_vec();
        assert_eq!(asked().await.unwrap(), Some(Party::Node(key)));
    });
}

#[tokio::test]
async fn a_request_weighs_what_it_carries_and_is_answered_429_where_there_is_no_room() {
    let body = Body::from(vec![0u8; 100]);
    assert_eq!(weight_and_body(body).await, (REQUEST_HEAD_BYTES + 100, 100));
    let full = crate::server::failed::<()>(Error::Full).into_response();
    assert_eq!(full.status(), StatusCode::TOO_MANY_REQUESTS);
}

fn signed(founded: &Founded, by: &ed25519::PrivateKey) -> Vec<u8> {
    Frame::sign_query(by, NETWORK, founded.next.tip(), "probe", Vec::new()).encode()
}

/// The line the rest of an ask waits in once `frame` is checked, `None` where its proof is false.
async fn proven(asker: &Asker, frame: Vec<u8>) -> crate::Result<Option<Party>> {
    let check = |frame: bytes::Bytes| node::verify_query(&frame, NETWORK);
    match asker.proven(frame.into(), check).await? {
        Ok((_, own)) => own.party().await.map(Some),
        Err(_) => Ok(None),
    }
}

#[test]
fn a_signature_puts_an_ask_in_its_accounts_line_and_a_key_met_before_is_checked_at_once() {
    founded(|founded| async move {
        let (_, turns) = known_at(&founded);
        let mut flood = Flood::of(&turns);
        let newcomer = ed25519::PrivateKey::from_seed(12);
        let asker = flood.stranger();
        let account = Some(Party::Account(ACCOUNT));
        let met = proven(&asker, signed(&founded, &person())).await.unwrap();
        assert_eq!(met, account);
        let read = proven(&asker, signed(&founded, &reader())).await.unwrap();
        assert_eq!(
            read, account,
            "a key that only reads for it waits there too"
        );
        let new = proven(&asker, signed(&founded, &newcomer)).await.unwrap();
        assert_eq!(new, Some(Party::Strangers));

        flood.fills(&Party::Unmet);
        let unmet = proven(&asker, signed(&founded, &newcomer)).await;
        assert!(matches!(unmet, Err(Error::Full)));
        let again = proven(&asker, signed(&founded, &person())).await.unwrap();
        assert_eq!(again, account, "someone known never waits among the unmet");
        let mut slow = signed(&founded, &person());
        slow[0] = abi::Scheme::SlhDsaSha2_192s as u8;
        let slow = proven(&asker, slow).await;
        assert!(
            matches!(slow, Err(Error::Full)),
            "a proof slow to check does, whoever it names"
        );
        let member = founded.key.public_key().as_ref().to_vec();
        let node = proven(&asker, signed(&founded, &founded.key))
            .await
            .unwrap();
        assert_eq!(node, Some(Party::Node(member)), "nor does a member's node");
        flood.over().await;
    });
}

#[test]
fn whoever_proved_a_key_is_of_a_kind_and_a_halo_is_one_though_its_key_has_an_account() {
    founded(|founded| async move {
        let [coordinator, linked, newcomer] = [13, 14, 15].map(ed25519::PrivateKey::from_seed);
        let seat = |key: &ed25519::PrivateKey| Seat {
            key: key.public_key(),
            halo: None,
            https: None,
            validator: false,
        };
        let seated = |seats: Vec<Seat>| {
            let members = Members::default();
            members.seat(seats);
            members.coordinate([seat(&coordinator)]);
            members.peer(members.holder(), [seat(&linked)]);
            let keys = Keys::new(viewed(&founded));
            keys.seating(Arc::new(members));
            known_by(Arc::new(keys), 1)
        };
        let by = async |turns: &Arc<Turns>, key: &ed25519::PrivateKey| {
            let check = |frame: bytes::Bytes| node::verify_query(&frame, NETWORK);
            let frame = signed(&founded, key).into();
            let (_, own) = turns.asked(0).proven(frame, check).await.unwrap().unwrap();
            own.by()
        };
        let turns = seated(Vec::new());
        assert_eq!(turns.asked(0).by(), By::Stranger, "who signed nothing");
        assert_eq!(by(&turns, &newcomer).await, By::Stranger);
        assert_eq!(by(&turns, &person()).await, By::Account);
        assert_eq!(by(&turns, &coordinator).await, By::Halo);
        assert_eq!(by(&turns, &linked).await, By::Network);
        let claimed = seated(vec![seat(&person())]);
        assert_eq!(by(&claimed, &person()).await, By::Halo);
    });
}

#[test]
fn a_false_proof_of_a_key_is_refused_and_puts_nothing_in_its_owners_line() {
    founded(|founded| async move {
        let (_, turns) = known_at(&founded);
        let asker = turns.asked(0);
        let mut forged = signed(&founded, &person());
        *forged.last_mut().unwrap() ^= 1;
        for _ in 0..2 {
            assert_eq!(proven(&asker, forged.clone()).await.unwrap(), None);
        }
        assert_eq!(proven(&asker, vec![9]).await.unwrap(), None);
        assert!(locked(&turns.signers).is_empty(), "a claim meets nobody");
        assert!(locked(&turns.lines).of.is_empty());
    });
}

#[tokio::test]
async fn whoever_asks_for_long_waits_where_their_key_stands_now() {
    let book = Arc::new(Book::default());
    let turns = known_by(book.clone(), 1);
    let watching = turns.asked(0).of(vec![7]);
    assert_eq!(watching.party().await.unwrap(), Party::Strangers);
    book.gives(&[7], Some(41));
    assert_eq!(watching.party().await.unwrap(), Party::Account(41));

    let mut flood = Flood::of(&turns);
    flood.fills(&Party::Strangers);
    flood.fills(&Party::Unmet);
    book.gives(&[7], Some(42));
    let moved = watching.party().await.unwrap();
    assert_eq!(moved, Party::Account(42), "read again in the line it had");
    assert_eq!(watching.offload(|| 5).await.unwrap(), 5);
    book.gives(&[7], None);
    let let_go = watching.offload(|| 5).await;
    assert!(
        matches!(let_go, Err(Error::Full)),
        "a key its account let go waits among strangers"
    );
    assert!(locked(&turns.signers).is_empty(), "nothing is kept of it");
    flood.over().await;
}

#[tokio::test]
async fn what_a_connection_opens_with_waits_where_there_is_no_room_and_leaves_with_it() {
    let mut flood = Flood::filling();
    let greeted = flood.turns.greeted();
    let mut left = Box::pin(turn(&greeted));
    assert!(left.as_mut().now_or_never().is_none());
    assert_eq!(flood.asks_of(&Party::Strangers), HELD + 1);
    drop(left);
    assert_eq!(flood.asks_of(&Party::Strangers), HELD);
    let mut waiting = Box::pin(turn(&greeted));
    assert!(waiting.as_mut().now_or_never().is_none());
    flood.over().await;
    drop(waiting.await.unwrap());
}
