// Whose turn it is to have this node work. A key costs its maker nothing, so no count of asks says who
// is served: what a request has the node do runs in a line of its asker's own, one for each account and
// each member, and all the others share one. What waits is held to the room a full round of asks takes.

#[cfg(test)]
pub(crate) mod tests;

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use abi::carrier::{self, identity};
use abi::chain::Frame;
use abi::{AccountNumber, Origin, Refusal, Root, Scheme, role};
use axum::body::HttpBody as _;
use axum::extract::{Request, State};
use axum::http::Extensions;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use bytes::Bytes;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use connections::http::Caller;
use connections::{Held, Owner};
use halo::Members;
use host::Layer;
use node::room::Room;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::view::Views;
use crate::wire::health::By;
use crate::wire::{REQUEST_HEAD_BYTES, SESSION_MESSAGE_BYTES, SUBMIT_BODY_BYTES};
use crate::{Context, Error, Result, offload};

/// Who an ask is from, as far as its signature and this node's state tell.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Party {
    Account(AccountNumber),
    /// A halo this node keeps a link to, by its key.
    Node(Vec<u8>),
    /// Every key that stands for nobody here, and everyone who signs nothing.
    Strangers,
    /// Every key whose account this node has not read yet.
    Unmet,
}

/// What this node says of a key, read on the thread that asks.
pub(crate) trait Known: Send + Sync {
    /// The state accounts are read in: one read in it stands until it moves.
    fn state(&self) -> Option<Root>;
    fn account(&self, key: &[u8]) -> Option<AccountNumber>;
    fn linked_as(&self, key: &[u8]) -> Option<By>;
}

/// Every ask this node works on or keeps waiting.
pub(crate) struct Turns {
    at_once: usize,
    lines: Mutex<Lines>,
    known: Arc<dyn Known>,
    /// Each key of an account that signed here.
    signers: Mutex<BTreeMap<Vec<u8>, Arc<Signer>>>,
}

/// A key that signed here. What was read of it picks a line and permits nothing.
struct Signer {
    key: Vec<u8>,
    read: Mutex<Option<Read>>,
}

#[derive(Clone, Copy)]
struct Read {
    account: Option<AccountNumber>,
    state: Option<Root>,
}

/// The line of each party that has an ask here, and the room the bytes of all of them share.
struct Lines {
    of: BTreeMap<Party, Line>,
    room: Room<Party>,
}

struct Line {
    turns: Arc<Semaphore>,
    /// The pool works through frames on a thread of its own, so one it is slow to take keeps no read
    /// of its sender waiting.
    submits: Arc<Semaphore>,
    asks: usize,
}

/// Who asks, and how many bytes of the ask wait. The line it waits in is found anew for each turn, so
/// whoever asks for long is where their key stands now.
#[derive(Clone)]
pub(crate) struct Asker {
    turns: Arc<Turns>,
    signer: Option<Arc<Signer>>,
    bytes: usize,
    /// Whoever asked says nothing more until it is done, so it is never refused for lack of room.
    greeted: bool,
    /// The connection it came over; nothing for one no connection of its own brought.
    connection: Option<Held>,
}

struct Turn {
    _turn: OwnedSemaphorePermit,
    _place: Place,
}

struct Place {
    turns: Arc<Turns>,
    party: Party,
    bytes: usize,
}

impl Turns {
    /// Each line runs `at_once` asks beside each other, and there is room for as many bytes as that
    /// many of the largest asks.
    pub(crate) fn new(at_once: NonZeroUsize, known: Arc<dyn Known>) -> Turns {
        let at_once = at_once.get();
        let lines = Lines {
            of: BTreeMap::new(),
            room: Room::new(at_once.saturating_mul(SESSION_MESSAGE_BYTES)),
        };
        Turns {
            at_once,
            lines: Mutex::new(lines),
            known,
            signers: Mutex::default(),
        }
    }

    /// How many asks run beside each other in one line.
    pub(crate) fn at_once(&self) -> usize {
        self.at_once
    }

    /// An ask of `body` bytes, a stranger's until a signature says whose it is.
    pub(crate) fn asked(self: &Arc<Self>, body: usize) -> Asker {
        Asker {
            turns: self.clone(),
            signer: None,
            bytes: REQUEST_HEAD_BYTES + body,
            greeted: false,
            connection: None,
        }
    }

    /// An ask a connection, or one stream of it, says and waits on before it says more. It is let go with
    /// its connection, so however many wait, they are no more than this node counts as open already.
    pub(crate) fn greeted(self: &Arc<Self>) -> Asker {
        Asker {
            greeted: true,
            ..self.asked(0)
        }
    }

    /// Whose a frame `key` signed is, for one another node relayed. Whoever takes everyone's frames one
    /// after another waits for this between two of them, so a key is read on the spot, in no line.
    pub(crate) async fn party_of(self: &Arc<Self>, key: Vec<u8>) -> Result<Party> {
        let signer = self.signer(key);
        let (party, stands) = self.stands(&signer);
        if stands {
            return Ok(party);
        }
        let (turns, reading) = (self.clone(), signer.clone());
        offload(move || turns.read(&reading)).await?;
        Ok(self.stands(&signer).0)
    }

    fn signer(&self, key: Vec<u8>) -> Arc<Signer> {
        let met = locked(&self.signers).get(&key).cloned();
        met.unwrap_or_else(|| {
            let read = Mutex::default();
            Arc::new(Signer { key, read })
        })
    }

    /// Whose line what `signer` asks waits in, and whether what was read of it still stands.
    fn stands(&self, signer: &Signer) -> (Party, bool) {
        let read = *locked(&signer.read);
        let party = match read.and_then(|read| read.account) {
            Some(account) => Party::Account(account),
            None if self.known.linked_as(&signer.key).is_some() => Party::Node(signer.key.clone()),
            None if read.is_some() => Party::Strangers,
            None => Party::Unmet,
        };
        let stands = match read {
            Some(read) => read.state == self.known.state(),
            None => party != Party::Unmet,
        };
        (party, stands)
    }

    /// Reads whose key it is, unless another ask of the same key has meanwhile.
    fn read(&self, signer: &Arc<Signer>) {
        let (_, stands) = self.stands(signer);
        if stands {
            return;
        }
        let state = self.known.state();
        let account = self.known.account(&signer.key);
        *locked(&signer.read) = Some(Read { account, state });
        let mut signers = locked(&self.signers);
        match account {
            Some(_) => signers.insert(signer.key.clone(), signer.clone()),
            None => signers.remove(&signer.key),
        };
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut lines = locked(&self.turns.lines);
        lines.room.leave(&self.party, self.bytes);
        let Some(line) = lines.of.get_mut(&self.party) else {
            return;
        };
        line.asks -= 1;
        if line.asks == 0 {
            lines.of.remove(&self.party);
        }
    }
}

impl Asker {
    /// Does `work` once it is the asker's turn, which lasts until the work ends, whether or not anyone
    /// still waits for it. Work that waits for something else goes outside: a turn is for the CPU, and
    /// two that wait for each other never end.
    pub(crate) async fn work<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<T> {
        let party = self.party().await?;
        in_turn(self.turn(&party, |line| &line.turns).await?, work).await
    }

    /// `work`, for a frame handed to the pool, which holds it for the party `taking` is told.
    pub(crate) async fn submit<T, F>(&self, taking: impl FnOnce(Party) -> F) -> Result<T>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let party = self.party().await?;
        let turn = self.turn(&party, |line| &line.submits).await?;
        in_turn(turn, taking(party)).await
    }

    /// `work`, for what keeps its thread until it is done.
    pub(crate) async fn offload<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        let party = self.party().await?;
        self.offload_as(&party, work).await
    }

    /// Checks what `frame` says its signer signed, as [`Asker::proving`] does.
    pub(crate) async fn proven<T: Send + 'static>(
        &self,
        frame: Bytes,
        check: impl FnOnce(Bytes) -> std::result::Result<T, Refusal> + Send + 'static,
    ) -> Result<std::result::Result<(T, Asker), Refusal>> {
        match Frame::signer(&frame) {
            Ok((scheme, key)) => self.proving(scheme, key, move || check(frame)).await,
            Err(refusal) => Ok(Err(refusal)),
        }
    }

    /// Does `check`, which tells whether whoever asks holds `key`, and answers it with the asker the
    /// rest is from. The key of someone known here is checked at once, so nobody who claims it makes
    /// them wait. Any other, and one whose proof is slow to check, waits for it among the keys this
    /// node has not met.
    pub(crate) async fn proving<T: Send + 'static, R: Send + 'static>(
        &self,
        scheme: Scheme,
        key: Vec<u8>,
        check: impl FnOnce() -> std::result::Result<T, R> + Send + 'static,
    ) -> Result<std::result::Result<(T, Asker), R>> {
        let signer = self.turns.signer(key);
        let own = self.signed_by(signer.clone());
        let (party, _) = self.turns.stands(&signer);
        let known = matches!(party, Party::Account(_) | Party::Node(_));
        if known && checked_at_once(scheme) {
            return Ok(check().map(|checked| (checked, own.proved())));
        }
        let turns = self.turns.clone();
        let proven = self.offload_as(&Party::Unmet, move || {
            let checked = check()?;
            turns.read(&signer);
            Ok(checked)
        });
        Ok(proven.await?.map(|checked| (checked, own.proved())))
    }

    /// The next ask of `body` bytes over the same connection.
    pub(crate) fn asks(&self, body: usize) -> Asker {
        Asker {
            connection: self.connection.clone(),
            ..self.turns.asked(body)
        }
    }

    pub(crate) fn over(self, connection: &Held) -> Asker {
        Asker {
            connection: Some(connection.clone()),
            ..self
        }
    }

    pub(crate) fn by(&self) -> By {
        let Some(signer) = &self.signer else {
            return By::Stranger;
        };
        let halo = self.turns.known.linked_as(&signer.key);
        halo.unwrap_or_else(|| match self.turns.stands(signer).0 {
            Party::Account(_) => By::Account,
            Party::Node(_) | Party::Strangers | Party::Unmet => By::Stranger,
        })
    }

    pub(crate) fn connection(&self) -> Option<&Held> {
        self.connection.as_ref()
    }

    /// Whoever asks has just proved it, so what their connection holds is counted as theirs. Only a proof
    /// nobody else could have brought says so: a frame off the chain is anybody's to send again.
    pub(crate) fn recognised(&self) {
        let (Some(connection), Some(signer)) = (&self.connection, &self.signer) else {
            return;
        };
        match self.turns.stands(signer).0 {
            Party::Account(account) => connection.belongs(Owner::Account(account)),
            Party::Node(key) => connection.belongs(Owner::Node(key)),
            Party::Strangers | Party::Unmet => {}
        }
    }

    /// The same ask from `key`, which something else than a signature proved.
    pub(crate) fn of(&self, key: Vec<u8>) -> Asker {
        self.signed_by(self.turns.signer(key)).proved()
    }

    fn proved(self) -> Asker {
        crate::spending::proved(|| self.by());
        self
    }

    fn signed_by(&self, signer: Arc<Signer>) -> Asker {
        Asker {
            signer: Some(signer),
            ..self.clone()
        }
    }

    /// The line this ask waits in now. A key whose reading no longer stands is read again first, in the
    /// line it had.
    pub(crate) async fn party(&self) -> Result<Party> {
        let Some(signer) = &self.signer else {
            return Ok(Party::Strangers);
        };
        let (party, stands) = self.turns.stands(signer);
        if stands {
            return Ok(party);
        }
        let (turns, reading) = (self.turns.clone(), signer.clone());
        let read = self.offload_as(&party, move || turns.read(&reading));
        read.await?;
        Ok(self.turns.stands(signer).0)
    }

    async fn offload_as<T: Send + 'static>(
        &self,
        party: &Party,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        let turn = self.turn(party, |line| &line.turns).await?;
        offload(move || {
            let done = work();
            drop(turn);
            done
        })
        .await
    }

    async fn turn(&self, party: &Party, of: fn(&Line) -> &Arc<Semaphore>) -> Result<Turn> {
        let (place, turns) = self.place(party, of)?;
        let turn = turns.acquire_owned().await.map_err(|_| Error::Stopped)?;
        Ok(Turn {
            _turn: turn,
            _place: place,
        })
    }

    /// Takes the ask in, to wait for what `of` its line it needs, unless there is no room and `party`
    /// holds its even share of it already.
    fn place(
        &self,
        party: &Party,
        of: fn(&Line) -> &Arc<Semaphore>,
    ) -> Result<(Place, Arc<Semaphore>)> {
        let (turns, bytes) = (&self.turns, self.bytes);
        let mut lines = locked(&turns.lines);
        if !self.greeted && !lines.room.has_place(party, bytes) {
            return Err(Error::Full);
        }
        lines.room.enter(party.clone(), bytes);
        let line = lines.of.entry(party.clone()).or_insert_with(|| Line {
            turns: Arc::new(Semaphore::new(turns.at_once)),
            submits: Arc::new(Semaphore::new(turns.at_once)),
            asks: 0,
        });
        line.asks += 1;
        let place = Place {
            turns: turns.clone(),
            party: party.clone(),
            bytes,
        };
        Ok((place, of(line).clone()))
    }
}

async fn in_turn<T: Send + 'static>(
    turn: Turn,
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T> {
    let working = crate::spending::onward(async move {
        let done = work.await;
        drop(turn);
        done
    });
    tokio::spawn(working)
        .await
        .map_err(|error| Error::Offloaded(error.to_string()))
}

fn locked<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a proof costs about as little to check as the request that brings it costs to take in, so
/// claiming someone's key gains nobody anything. A hash-based one takes thousands of hashes.
fn checked_at_once(scheme: Scheme) -> bool {
    match scheme {
        Scheme::Ed25519 | Scheme::Secp256k1 | Scheme::Secp256r1 | Scheme::MlDsa65 => true,
        Scheme::Bls12381 | Scheme::SlhDsaSha2_192s => false,
    }
}

/// What this node's newest state and its halo's members say of a key.
pub(crate) struct Keys<E: Context> {
    views: Arc<Views<E>>,
    members: OnceLock<Arc<Members>>,
}

impl<E: Context> Keys<E> {
    pub(crate) fn new(views: Arc<Views<E>>) -> Keys<E> {
        Keys {
            views,
            members: OnceLock::new(),
        }
    }

    /// The halo asks whom to let in from its start, so its members are told here once it has started.
    pub(crate) fn seating(&self, members: Arc<Members>) {
        let _ = self.members.set(members);
    }
}

impl<E: Context> Known for Keys<E> {
    fn state(&self) -> Option<Root> {
        let view = self.views.now()?;
        let source = view.source();
        let program = source.role(role::IDENTITY).ok()?;
        source.root_of(program).ok()?
    }

    fn account(&self, key: &[u8]) -> Option<AccountNumber> {
        account_of(&self.views, key.to_vec())
    }

    fn linked_as(&self, key: &[u8]) -> Option<By> {
        let members = self.members.get()?;
        let key = PublicKey::decode(Copying(key)).ok()?;
        let is_ours = members.seated(&key) || members.coordinating(&key);
        match (is_ours, members.peered(&key)) {
            (true, _) => Some(By::Halo),
            (false, true) => Some(By::Network),
            (false, false) => None,
        }
    }
}

/// The account identity answers for `key`, read on the thread that asks.
pub(crate) fn account_of<E: Context>(views: &Views<E>, key: Vec<u8>) -> Option<AccountNumber> {
    match answer_of(views, identity::Read::Account(key))? {
        identity::Answer::Account(account) => account,
        _ => None,
    }
}

/// What identity answers, read on the thread that asks.
pub(crate) fn answer_of<E: Context>(
    views: &Views<E>,
    read: identity::Read,
) -> Option<identity::Answer> {
    let asked = abi::encode(&carrier::Read::Identity(read));
    let view = views.now()?;
    let source = view.source();
    let (layer, program) = (Layer::Confirmed, carrier::PROGRAM);
    let answering = source.query(layer, views.time(), Origin::System, program, asked);
    let answered = tokio::runtime::Handle::current().block_on(answering);
    match abi::decode(&answered.ok()?.ok()?).ok()? {
        carrier::Answer::Identity(answer) => Some(answer),
        _ => None,
    }
}

/// Every request enters here as a stranger's, weighed by the body it carries.
pub(crate) async fn weighed(
    State(turns): State<Arc<Turns>>,
    request: Request,
    next: Next,
) -> Response {
    let mut request = match crate::server::measured(request).await {
        Ok(request) => request,
        Err(unread) => return unread.into_response(),
    };
    let carried = usize::try_from(request.body().size_hint().lower());
    let body = carried.map_or(SUBMIT_BODY_BYTES, |bytes| bytes.min(SUBMIT_BODY_BYTES));
    let asker = came_over(request.extensions(), turns.asked(body));
    request.extensions_mut().insert(asker);
    next.run(request).await
}

/// The asker of a request that came through [`weighed`]; one that did not weighs as the largest does.
pub(crate) fn asker(parts: &Parts, turns: &Arc<Turns>) -> Asker {
    let weighed = parts.extensions.get::<Asker>().cloned();
    weighed.unwrap_or_else(|| came_over(&parts.extensions, turns.asked(SUBMIT_BODY_BYTES)))
}

fn came_over(extensions: &Extensions, asker: Asker) -> Asker {
    match Caller::found(extensions) {
        Some(caller) => asker.over(caller.held()),
        None => asker,
    }
}
