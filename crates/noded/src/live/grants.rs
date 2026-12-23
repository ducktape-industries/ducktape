//! Who may publish and subscribe in a room: the room's program wrote the answer under the `live`
//! table, the account's own row before `*` (this chain's accounts alone), and no row means no.
//! Whom a peer's word is borne out for is kept with the rows it was read from.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;
use tokio::sync::watch;

use abi::carrier;
use abi::live::{self, Grant};
use abi::session::Session;
use abi::{FOREIGN, Origin, Scan};
use host::{Layer, ReadSet, Source, Written};
use live_wire::{Account, Speaker};

use super::said::{Borne, Judged, Topic, Voice};
use crate::Views;

/// The key of the node the sessions role names to lead each session that has a leader.
pub type Leaders = BTreeMap<Session, Vec<u8>>;

/// The nodes a room's program names for each account it names any for.
pub type Named = Vec<(Account, Vec<Vec<u8>>)>;

pub type Answered<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Links to one network, each with its row.
pub type Links = Vec<(carrier::crosspond::LinkId, carrier::crosspond::Link)>;

/// The rows a read went through; `None` when the read itself failed, so any write may move it.
#[derive(Clone, Debug)]
pub struct Rows(Option<ReadSet>);

impl Rows {
    pub fn read(reads: ReadSet) -> Rows {
        Rows(Some(reads))
    }

    pub fn unread() -> Rows {
        Rows(None)
    }

    pub fn moved_by(&self, written: &Written) -> bool {
        self.0.as_ref().is_none_or(|reads| reads.touched(written))
    }

    pub fn and(self, other: Rows) -> Rows {
        let (Some(mut reads), Some(others)) = (self.0, other.0) else {
            return Rows::unread();
        };
        reads.union(others);
        Rows::read(reads)
    }
}

/// What a chain read found, and the rows it found it in.
pub struct Found<T> {
    pub value: T,
    pub rows: Rows,
}

impl<T> Found<Option<T>> {
    fn unread() -> Found<Option<T>> {
        Found {
            value: None,
            rows: Rows::unread(),
        }
    }
}

/// Whose requests in a room a written grant row decides: everyone's, or its account's alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whose {
    Accounts(BTreeSet<Account>),
    Everyone,
}

impl Whose {
    pub fn holds(&self, account: Account) -> bool {
        match self {
            Whose::Accounts(accounts) => accounts.contains(&account),
            Whose::Everyone => true,
        }
    }

    pub fn meets(&self, other: &Whose) -> bool {
        match other {
            Whose::Accounts(accounts) => accounts.iter().any(|account| self.holds(*account)),
            Whose::Everyone => match self {
                Whose::Accounts(accounts) => !accounts.is_empty(),
                Whose::Everyone => true,
            },
        }
    }

    pub fn join(&mut self, other: Whose) {
        match (&mut *self, other) {
            (Whose::Everyone, _) => {}
            (Whose::Accounts(accounts), Whose::Accounts(others)) => accounts.extend(others),
            (Whose::Accounts(_), Whose::Everyone) => *self = Whose::Everyone,
        }
    }
}

/// What the relay reads from the chain: the account a key acts as, and a grant.
pub trait Chain: Send + Sync + 'static {
    /// The account the identity role answers for `key`; `None` when it holds none or does
    /// not act.
    fn account(&self, key: &[u8]) -> Answered<'_, Found<Option<Account>>>;
    /// The grant of `program` for `account` in `room`: its own row, else for an account of this
    /// chain the `*` row, read together so no block falls between them. A row that does not
    /// read is a deny.
    fn grant(&self, program: &str, room: &str, account: Account) -> Answered<'_, Option<Grant>>;
    /// Whether a client of `account` speaks and hears in `room` through `node`: one `program`
    /// names for it, or any with no row. A row that does not read names none.
    fn through(
        &self,
        program: &str,
        room: &str,
        account: Account,
        node: &[u8],
    ) -> Answered<'_, bool>;
    /// Every node `program` names in `room`, `None` when they do not read. A row that does not
    /// read names none.
    fn named(&self, program: &str, room: &str) -> Answered<'_, Option<Named>>;
    fn runs(&self, program: &str) -> Answered<'_, bool>;
    /// Every crosspond link to `network`, with its row: empty with no program bound to the role,
    /// and `None` when any of them does not read, so no link hides from the one-link rule.
    fn links(&self, network: [u8; 32]) -> Answered<'_, Found<Option<Links>>>;
    /// The account identity issued the user `account` of the network over `link`; `None` before
    /// a packet of theirs was taken.
    fn foreign(
        &self,
        link: carrier::crosspond::LinkId,
        account: Account,
    ) -> Answered<'_, Found<Option<Account>>>;
    /// The account of `program` itself, which the leader of a room of its speaks as there.
    fn of_program(&self, program: &str) -> Answered<'_, Found<Option<Account>>>;
}

/// Whether `account` is one of this chain's, which a room's `*` row covers, and not the account
/// a linked network's user acts as here.
pub fn of_this_chain(account: Account) -> bool {
    account < FOREIGN
}

impl<E: crate::Context> Chain for Views<E> {
    fn account(&self, key: &[u8]) -> Answered<'_, Found<Option<Account>>> {
        let key = key.to_vec();
        Box::pin(async move {
            let Some(view) = self.now() else {
                return Found::unread();
            };
            let source = view.source();
            let asked = carrier::Read::Identity(carrier::identity::Read::Account(key));
            identity_account(&source, self.time(), asked).await
        })
    }

    fn runs(&self, program: &str) -> Answered<'_, bool> {
        let program = program.to_owned();
        Box::pin(async move {
            let Some(view) = self.now() else {
                return false;
            };
            view.source()
                .programs()
                .is_ok_and(|programs| programs.contains_key(&program))
        })
    }

    fn grant(&self, program: &str, room: &str, account: Account) -> Answered<'_, Option<Grant>> {
        let program = program.to_owned();
        let room = room.to_owned();
        Box::pin(async move { granted(&self.now()?.source(), &program, &room, account) })
    }

    fn through(
        &self,
        program: &str,
        room: &str,
        account: Account,
        node: &[u8],
    ) -> Answered<'_, bool> {
        let program = program.to_owned();
        let room = room.to_owned();
        let node = node.to_vec();
        Box::pin(async move {
            let Some(now) = self.now() else {
                return false;
            };
            lets_through(&now.source(), &program, &room, account, &node)
        })
    }

    fn named(&self, program: &str, room: &str) -> Answered<'_, Option<Named>> {
        let program = program.to_owned();
        let room = room.to_owned();
        Box::pin(async move { nodes_named(&self.now()?.source(), &program, &room) })
    }

    fn links(&self, network: [u8; 32]) -> Answered<'_, Found<Option<Links>>> {
        Box::pin(async move {
            let Some(view) = self.now() else {
                return Found::unread();
            };
            let mut rows = Rows::read(ReadSet::default());
            let source = view.source();
            let value = links_to(&source, self.time(), network, &mut rows).await;
            Found { value, rows }
        })
    }

    fn foreign(
        &self,
        link: carrier::crosspond::LinkId,
        account: Account,
    ) -> Answered<'_, Found<Option<Account>>> {
        Box::pin(async move {
            let Some(view) = self.now() else {
                return Found::unread();
            };
            let source = view.source();
            let asked =
                carrier::Read::Identity(carrier::identity::Read::OfForeign { link, account });
            identity_account(&source, self.time(), asked).await
        })
    }

    fn of_program(&self, program: &str) -> Answered<'_, Found<Option<Account>>> {
        let program = program.to_owned();
        Box::pin(async move {
            let Some(view) = self.now() else {
                return Found::unread();
            };
            let source = view.source();
            let asked = carrier::Read::Identity(carrier::identity::Read::OfProgram(program));
            identity_account(&source, self.time(), asked).await
        })
    }
}

async fn links_to<E: crate::Context>(
    source: &Source<'_, E>,
    time: u64,
    network: [u8; 32],
    rows: &mut Rows,
) -> Option<Links> {
    if source.role(abi::role::CROSSPOND).is_err() {
        return Some(Vec::new());
    }
    let mut found = Vec::new();
    let mut after = None;
    loop {
        let asked = carrier::crosspond::Read::To {
            network,
            after,
            limit: None,
        };
        let carrier::crosspond::Answer::Linked { links, next } =
            crosspond_read(source, time, asked, rows).await?
        else {
            return None;
        };
        for link in links {
            let asked = carrier::crosspond::Read::Link { link };
            let carrier::crosspond::Answer::Link(Some(row)) =
                crosspond_read(source, time, asked, rows).await?
            else {
                return None;
            };
            found.push((link, row));
        }
        match next {
            Some(next) => after = Some(next),
            None => return Some(found),
        }
    }
}

fn granted<E: crate::Context>(
    source: &Source<'_, E>,
    program: &str,
    room: &str,
    account: Account,
) -> Option<Grant> {
    let row = |key: &[u8]| source.get(Layer::Confirmed, program, key).transpose();
    let everyone = || {
        let key = of_this_chain(account).then(|| live::key(room, None))?;
        row(&key)
    };
    let row = row(&live::key(room, Some(account))).or_else(everyone)?;
    let grant = row.ok().and_then(|row| abi::open::read(&row));
    if grant.is_none() {
        tracing::warn!(target: "ducktape::live", program, room, account, reason = "grant_unreadable", "this build cannot read the grant row that decides for an account, so the row lets it do nothing");
    }
    Some(grant.unwrap_or_default())
}

fn lets_through<E: crate::Context>(
    source: &Source<'_, E>,
    program: &str,
    room: &str,
    account: Account,
    node: &[u8],
) -> bool {
    let key = live::nodes_key(room, account);
    let nodes = match source.get(Layer::Confirmed, program, &key) {
        Ok(None) => return true,
        Ok(Some(row)) => named_nodes(&row),
        Err(_) => return false,
    };
    names(&nodes, node)
}

fn nodes_named<E: crate::Context>(
    source: &Source<'_, E>,
    program: &str,
    room: &str,
) -> Option<Named> {
    let table = format!("{}/{room}/", live::NODES);
    let rows = source
        .scan(Layer::Confirmed, program, &Scan::prefix(&table))
        .ok()?;
    let named = rows.into_iter().filter_map(|row| {
        let account = std::str::from_utf8(row.key.strip_prefix(table.as_bytes())?).ok()?;
        Some((account.parse().ok()?, named_nodes(&row.value)))
    });
    Some(named.collect())
}

fn names(nodes: &[Vec<u8>], node: &[u8]) -> bool {
    nodes.iter().any(|named| named == node)
}

fn named_nodes(row: &[u8]) -> Vec<Vec<u8>> {
    abi::open::read(row).unwrap_or_default()
}

async fn identity_account<E: crate::Context>(
    source: &Source<'_, E>,
    time: u64,
    read: carrier::Read,
) -> Found<Option<Account>> {
    let Found { value, rows } = carried(source, time, read).await;
    let value = match value {
        Some(carrier::Answer::Identity(carrier::identity::Answer::Account(account))) => account,
        _ => None,
    };
    Found { value, rows }
}

async fn crosspond_read<E: crate::Context>(
    source: &Source<'_, E>,
    time: u64,
    read: carrier::crosspond::Read,
    rows: &mut Rows,
) -> Option<carrier::crosspond::Answer> {
    let found = carried(source, time, carrier::Read::Crosspond(read)).await;
    let before = std::mem::replace(rows, Rows::unread());
    *rows = before.and(found.rows);
    match found.value? {
        carrier::Answer::Crosspond(answer) => Some(answer),
        _ => None,
    }
}

async fn carried<E: crate::Context>(
    source: &Source<'_, E>,
    time: u64,
    read: carrier::Read,
) -> Found<Option<carrier::Answer>> {
    let asked = abi::encode(&read);
    let recorded = source
        .recorded(
            Layer::Confirmed,
            time,
            Origin::System,
            carrier::PROGRAM,
            asked,
        )
        .await;
    let Ok((queried, reads)) = recorded else {
        return Found {
            value: None,
            rows: Rows::unread(),
        };
    };
    let answered = queried.answer.ok();
    Found {
        value: answered.and_then(|bytes| abi::open::read(&bytes)),
        rows: Rows::read(reads),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Act {
    Publish,
    Subscribe,
    /// Hearing a room's announces: any subscribe pattern in the room is enough, and the
    /// watcher hears the tracks its patterns cover.
    Watch,
}

/// Where a track lives, as its namespace spells it: `<chain>/<program>/<room>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place<'a> {
    pub chain: &'a str,
    pub program: &'a str,
    pub room: &'a str,
}

pub fn rooms_granted<V>(keys: &BTreeMap<Vec<u8>, V>) -> Vec<(&str, Whose)> {
    [live::TABLE, live::NODES]
        .iter()
        .flat_map(|table| {
            let table = format!("{table}/").into_bytes();
            let from = keys.range(table.clone()..);
            from.map_while(move |(key, _)| key.strip_prefix(table.as_slice()))
        })
        .filter_map(granted_by)
        .collect()
}

fn granted_by(row: &[u8]) -> Option<(&str, Whose)> {
    let (room, who) = std::str::from_utf8(row).ok()?.rsplit_once('/')?;
    let whose = match who {
        "*" => Whose::Everyone,
        account => Whose::Accounts([account.parse().ok()?].into()),
    };
    Some((room, whose))
}

pub fn places(namespace: &str) -> Vec<Place<'_>> {
    let Some((chain, rest)) = namespace.split_once('/') else {
        return Vec::new();
    };
    rest.match_indices('/')
        .take(2)
        .map(|(at, _)| Place {
            chain,
            program: &rest[..at],
            room: &rest[at + 1..],
        })
        .filter(|place| {
            let named = place.program.split('/').all(|part| !part.is_empty());
            !place.chain.is_empty() && named && !place.room.is_empty()
        })
        .collect()
}

/// The subscribe patterns `account` hears a room's announces through, as they read for it,
/// `None` without a grant or when it may not watch.
pub fn watch_patterns(grant: Option<&Grant>, account: Account) -> Option<Vec<String>> {
    grant?.watch_patterns(account)
}

/// The blocks that moved who speaks as whom: how many, and what the newest wrote.
#[derive(Clone, Default)]
struct Move {
    count: u64,
    wrote: Option<Arc<Written>>,
}

/// One waiter's place among the moves, so a move after it was taken is never missed.
pub struct Moves {
    heard: watch::Receiver<Move>,
    seen: u64,
}

impl Moves {
    pub async fn told_all(&mut self) {
        self.moved(&Rows::read(ReadSet::default())).await;
    }

    pub async fn moved(&mut self, rows: &Rows) {
        while self.heard.changed().await.is_ok() {
            let newest = self.heard.borrow_and_update().clone();
            let missed = newest.count != self.seen + 1;
            self.seen = newest.count;
            let touched = newest.wrote.is_none_or(|wrote| rows.moved_by(&wrote));
            let read_again = missed || touched;
            if read_again {
                return;
            }
        }
    }
}

/// The chain's grants, read per request, and how many blocks moved them or who speaks as whom, so
/// a decision read across one is read again.
pub struct Grants {
    chain: Arc<dyn Chain>,
    grants: AtomicU64,
    moves: watch::Sender<Move>,
    /// The key of the node that leads each session, as the sessions worker last read the role.
    leaders: ArcSwap<Leaders>,
}

/// Where the counts stood before a decision was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    grants: u64,
    speakers: u64,
}

impl Grants {
    pub fn new(chain: Arc<dyn Chain>) -> Grants {
        Grants {
            chain,
            grants: AtomicU64::new(0),
            moves: watch::Sender::default(),
            leaders: ArcSwap::default(),
        }
    }

    pub async fn account(&self, key: &[u8]) -> Found<Option<Account>> {
        self.chain.account(key).await
    }

    pub async fn grant(&self, program: &str, room: &str, account: Account) -> Option<Grant> {
        self.chain.grant(program, room, account).await
    }

    pub async fn place<'a>(&self, namespace: &'a str) -> Option<Place<'a>> {
        let candidates = places(namespace);
        for candidate in &candidates {
            if self.chain.runs(candidate.program).await {
                return Some(*candidate);
            }
        }
        candidates.first().copied()
    }

    /// The one open link to `network`, which every session carried to or from there goes over;
    /// `None` with none, with several, or with a link row that does not read, since the client
    /// names a network and not which of its links.
    pub async fn only_link(
        &self,
        network: [u8; 32],
    ) -> Found<Option<(carrier::crosspond::LinkId, carrier::crosspond::Link)>> {
        let Found { value, rows } = self.chain.links(network).await;
        let mut open = value.into_iter().flatten().filter(|(_, row)| !row.closed);
        let first = open.next();
        let alone = open.next().is_none();
        Found {
            value: first.filter(|_| alone),
            rows,
        }
    }

    pub async fn carried_over(
        &self,
        network: [u8; 32],
        carrier: &[u8],
    ) -> Found<Option<carrier::crosspond::LinkId>> {
        let Found { value, rows } = self.only_link(network).await;
        let value = value
            .filter(|(_, row)| row.validators.iter().any(|key| key == carrier))
            .map(|(link, _)| link);
        Found { value, rows }
    }

    /// The account identity issued the user `account` of the network over `link`.
    pub async fn foreign(
        &self,
        link: carrier::crosspond::LinkId,
        account: Account,
    ) -> Found<Option<Account>> {
        self.chain.foreign(link, account).await
    }

    pub async fn bears_out(
        &self,
        from: &[u8],
        member: bool,
        voice: &Voice,
        topic: &Topic,
        place: &Place<'_>,
    ) -> Judged {
        match voice {
            Voice::For(speaker) => self.proven(from, speaker, topic, place).await,
            Voice::Plain(Some(named)) => self.announced(from, member, *named, topic, place).await,
            Voice::Plain(None) => self.asked(from, member, topic, place).await,
        }
    }

    /// A word with its proof, for whom it proves: a client through the nodes the room's program
    /// names for it, if it names any.
    async fn proven(
        &self,
        from: &[u8],
        speaker: &Speaker,
        topic: &Topic,
        place: &Place<'_>,
    ) -> Judged {
        let Found {
            value: account,
            rows,
        } = match speaker {
            Speaker::Client { key, .. } => self.account(key).await,
            Speaker::Guest {
                network,
                account,
                carrier,
                ..
            } => self.guest(*network, *account, carrier).await,
            Speaker::Leader => self.led_by(from, place).await,
        };
        let decides = match speaker {
            Speaker::Client { .. } | Speaker::Guest { .. } => {
                Whose::Accounts(account.into_iter().collect())
            }
            Speaker::Leader => Whose::Everyone,
        };
        let judged = |borne| Judged {
            borne,
            decides,
            rows,
        };
        let Some(account) = account else {
            return judged(Borne::No("not_its_account"));
        };
        let through = match speaker {
            Speaker::Client { .. } => {
                self.chain
                    .through(place.program, place.room, account, from)
                    .await
            }
            Speaker::Guest { .. } | Speaker::Leader => true,
        };
        judged(match through {
            true => self.by(account, topic, place).await,
            false => Borne::No("not_its_node"),
        })
    }

    async fn guest(
        &self,
        network: [u8; 32],
        account: Account,
        carrier: &[u8],
    ) -> Found<Option<Account>> {
        let Found { value, rows } = self.carried_over(network, carrier).await;
        let Some(link) = value else {
            return Found { value: None, rows };
        };
        let issued = self.foreign(link, account).await;
        Found {
            value: issued.value,
            rows: rows.and(issued.rows),
        }
    }

    /// A track up in the plain words, for `named`: the peer's own account, or as a member's word
    /// with nothing on the chain against it. A room's program speaks through the node that leads
    /// the room alone, and where a program names nodes no other speaks for anyone.
    async fn announced(
        &self,
        from: &[u8],
        member: bool,
        named: Account,
        topic: &Topic,
        place: &Place<'_>,
    ) -> Judged {
        let Found { value: own, rows } = self.account(from).await;
        let its_own = own == Some(named);
        match (its_own, member) {
            (true, _) => Judged {
                borne: self.by(named, topic, place).await,
                decides: Whose::Accounts([named].into()),
                rows,
            },
            (false, false) => Judged {
                borne: Borne::No("not_its_account"),
                decides: Whose::Accounts(BTreeSet::new()),
                rows,
            },
            (false, true) => {
                let hosts = self.hosts(from, named, place).await;
                Judged {
                    borne: match hosts.value {
                        true => self.by(named, topic, place).await,
                        false => Borne::No("not_its_node"),
                    },
                    decides: Whose::Everyone,
                    rows: rows.and(hosts.rows),
                }
            }
        }
    }

    async fn hosts(&self, node: &[u8], account: Account, place: &Place<'_>) -> Found<bool> {
        let Found { value, rows } = self.chain.of_program(place.program).await;
        let of_program = value == Some(account);
        if of_program {
            let value = self.leads(node, place);
            return Found { value, rows };
        }
        let named = self.chain.named(place.program, place.room).await;
        let value = named.is_some_and(|named| {
            let its_own =
                |(whose, nodes): &(Account, Vec<Vec<u8>>)| *whose == account && names(nodes, node);
            named.is_empty() || named.iter().any(its_own)
        });
        Found { value, rows }
    }

    /// An ask in the plain words, which names no one: borne out by any account the chain has
    /// behind the peer that may hear the track, and in a room whose program names no nodes by a
    /// member's word alone.
    async fn asked(&self, from: &[u8], member: bool, topic: &Topic, place: &Place<'_>) -> Judged {
        if !member {
            return Judged::for_good(Borne::No("not_a_member"));
        }
        let Some(named) = self.chain.named(place.program, place.room).await else {
            return Judged {
                borne: Borne::No("not_its_node"),
                decides: Whose::Everyone,
                rows: Rows::unread(),
            };
        };
        let own = self.account(from).await;
        let program = self.led_by(from, place).await;
        let hosted = named
            .iter()
            .filter(|(_, nodes)| names(nodes, from))
            .map(|(account, _)| *account);
        let mut borne = match named.is_empty() {
            true => Borne::Unnamed,
            false => Borne::No("not_its_node"),
        };
        for account in own.value.into_iter().chain(program.value).chain(hosted) {
            if self.lets(account, topic, place).await {
                borne = Borne::By(account);
                break;
            }
        }
        Judged {
            borne,
            decides: Whose::Everyone,
            rows: own.rows.and(program.rows),
        }
    }

    fn leads(&self, node: &[u8], place: &Place<'_>) -> bool {
        let session = Session {
            program: place.program.to_owned(),
            room: place.room.to_owned(),
        };
        let leaders = self.leaders.load();
        leaders.get(&session).is_some_and(|leader| leader == node)
    }

    /// The account of the room's program, when `node` leads the room and so speaks as it there.
    async fn led_by(&self, node: &[u8], place: &Place<'_>) -> Found<Option<Account>> {
        match self.leads(node, place) {
            true => self.chain.of_program(place.program).await,
            false => Found {
                value: None,
                rows: Rows::read(ReadSet::default()),
            },
        }
    }

    async fn by(&self, account: Account, topic: &Topic, place: &Place<'_>) -> Borne {
        match self.lets(account, topic, place).await {
            true => Borne::By(account),
            false => Borne::No("not_granted"),
        }
    }

    async fn lets(&self, account: Account, topic: &Topic, place: &Place<'_>) -> bool {
        let grant = self.grant(place.program, place.room, account).await;
        grant.is_some_and(|grant| match topic.act {
            Act::Publish => grant.publishes(&topic.track.name, account),
            Act::Subscribe => grant.subscribes(&topic.track.name, account),
            Act::Watch => false,
        })
    }

    /// Taken before a decision is read, so what a block moves during or after the read is seen
    /// by [`Self::moved_since`] once the decision stands.
    pub fn stamp(&self) -> Stamp {
        Stamp {
            grants: self.grants.load(Ordering::Acquire),
            speakers: self.moves.borrow().count,
        }
    }

    pub fn moved_since(&self, read: Stamp) -> bool {
        self.stamp() != read
    }

    pub fn moved(&self) {
        self.grants.fetch_add(1, Ordering::AcqRel);
    }

    pub fn wrote(&self, written: Arc<Written>) {
        self.tell(Some(written));
    }

    pub fn tell_all(&self) {
        self.tell(None);
    }

    fn tell(&self, wrote: Option<Arc<Written>>) {
        self.moves.send_modify(|newest| {
            newest.count += 1;
            newest.wrote = wrote;
        });
    }

    pub fn led(&self, leaders: Leaders) -> Vec<Session> {
        let before = self.leaders.load_full();
        let sessions: BTreeSet<&Session> = before.keys().chain(leaders.keys()).collect();
        let moved: Vec<Session> = sessions
            .into_iter()
            .filter(|session| before.get(*session) != leaders.get(*session))
            .cloned()
            .collect();
        if !moved.is_empty() {
            self.leaders.store(Arc::new(leaders));
            self.moved();
        }
        moved
    }

    pub fn moves(&self) -> Moves {
        let heard = self.moves.subscribe();
        let seen = heard.borrow().count;
        Moves { heard, seen }
    }
}

#[cfg(test)]
mod tests {
    use abi::HostOp;
    use fixture_probe::Step;
    use fixture_programs::Change;

    use super::*;
    use crate::view::tests::hosted;

    #[test]
    fn a_renamed_programs_rooms_keep_their_grants_and_let_through_only_the_nodes_they_name() {
        const RENAMED: &str = "owner/probe";
        hosted(|mut hosted| async move {
            let set = |key: Vec<u8>, value: Vec<u8>| Step::Op(HostOp::Set { key, value });
            let named = vec![b"named".to_vec()];
            let rows = vec![
                set(live::key("room", Some(42)), abi::encode(&Grant::all())),
                set(live::nodes_key("room", 42), abi::encode(&named)),
                set(live::nodes_key("room/below", 43), vec![0xff]),
            ];
            let renamed = Change::Rename {
                from: "probe".into(),
                to: RENAMED.into(),
            };
            let sent = vec![
                ("probe", abi::encode(&rows)),
                ("programs", abi::encode(&renamed)),
            ];
            hosted.apply(1, sent).await;
            hosted.apply(2, Vec::new()).await;

            let source = hosted.host.source();
            assert!(source.programs().unwrap().contains_key(RENAMED));
            assert_eq!(granted(&source, RENAMED, "room", 42), Some(Grant::all()));
            assert!(lets_through(&source, RENAMED, "room", 42, b"named"));
            assert!(!lets_through(&source, RENAMED, "room", 42, b"other"));
            let there = |room: &str| nodes_named(&source, RENAMED, room);
            assert_eq!(there("room"), Some(vec![(42, vec![b"named".to_vec()])]));
            assert_eq!(there("room/below"), Some(vec![(43, Vec::new())]));
        });
    }

    fn read<T>(value: T) -> Found<T> {
        Found {
            value,
            rows: Rows::read(ReadSet::default()),
        }
    }

    #[test]
    fn a_namespace_is_a_chain_a_program_and_a_room() {
        assert_eq!(
            places("net#0a1b2c3d/chat/general/sub"),
            [
                Place {
                    chain: "net#0a1b2c3d",
                    program: "chat",
                    room: "general/sub",
                },
                Place {
                    chain: "net#0a1b2c3d",
                    program: "chat/general",
                    room: "sub",
                },
            ]
        );
        assert_eq!(
            places("net#0a1b2c3d/ducktape-industries/town/field")[1],
            Place {
                chain: "net#0a1b2c3d",
                program: "ducktape-industries/town",
                room: "field",
            }
        );
        assert_eq!(places("net#0a1b2c3d/chat/room").len(), 1);
        assert_eq!(places("net#0a1b2c3d/chat"), []);
        assert_eq!(places("net#0a1b2c3d//room"), []);
        assert_eq!(places("net#0a1b2c3d//x/room"), []);
        assert_eq!(places("/chat/room"), []);
    }

    struct Running(&'static [&'static str]);

    impl Chain for Running {
        fn account(&self, _: &[u8]) -> Answered<'_, Found<Option<Account>>> {
            Box::pin(async { read(None) })
        }

        fn grant(&self, _: &str, _: &str, _: Account) -> Answered<'_, Option<Grant>> {
            Box::pin(async { None })
        }

        fn through(&self, _: &str, _: &str, _: Account, _: &[u8]) -> Answered<'_, bool> {
            Box::pin(async { true })
        }

        fn named(&self, _: &str, _: &str) -> Answered<'_, Option<Named>> {
            Box::pin(async { Some(Vec::new()) })
        }

        fn runs(&self, program: &str) -> Answered<'_, bool> {
            let runs = self.0.contains(&program);
            Box::pin(async move { runs })
        }

        fn links(&self, _: [u8; 32]) -> Answered<'_, Found<Option<Links>>> {
            Box::pin(async { read(Some(Vec::new())) })
        }

        fn foreign(
            &self,
            _: carrier::crosspond::LinkId,
            _: Account,
        ) -> Answered<'_, Found<Option<Account>>> {
            Box::pin(async { read(None) })
        }

        fn of_program(&self, _: &str) -> Answered<'_, Found<Option<Account>>> {
            Box::pin(async { read(None) })
        }
    }

    #[tokio::test]
    async fn a_namespace_names_the_reading_whose_program_runs() {
        let grants = Grants::new(Arc::new(Running(&["chat", "ducktape-industries/town"])));
        let town = grants
            .place("net#0a1b2c3d/ducktape-industries/town/field")
            .await;
        assert_eq!(
            town.map(|place| (place.program, place.room)),
            Some(("ducktape-industries/town", "field"))
        );
        let chat = grants.place("net#0a1b2c3d/chat/general/sub").await;
        assert_eq!(
            chat.map(|place| (place.program, place.room)),
            Some(("chat", "general/sub"))
        );
        let gone = grants.place("net#0a1b2c3d/gone/away/room").await;
        assert_eq!(
            gone.map(|place| (place.program, place.room)),
            Some(("gone", "away/room"))
        );
        assert_eq!(grants.place("net#0a1b2c3d/chat").await, None);
    }

    struct Linked(Option<Links>);

    impl Chain for Linked {
        fn account(&self, _: &[u8]) -> Answered<'_, Found<Option<Account>>> {
            Box::pin(async { read(None) })
        }

        fn grant(&self, _: &str, _: &str, _: Account) -> Answered<'_, Option<Grant>> {
            Box::pin(async { None })
        }

        fn through(&self, _: &str, _: &str, _: Account, _: &[u8]) -> Answered<'_, bool> {
            Box::pin(async { true })
        }

        fn named(&self, _: &str, _: &str) -> Answered<'_, Option<Named>> {
            Box::pin(async { Some(Vec::new()) })
        }

        fn runs(&self, _: &str) -> Answered<'_, bool> {
            Box::pin(async { false })
        }

        fn links(&self, _: [u8; 32]) -> Answered<'_, Found<Option<Links>>> {
            let links = self.0.clone();
            Box::pin(async move { read(links) })
        }

        fn foreign(
            &self,
            _: carrier::crosspond::LinkId,
            _: Account,
        ) -> Answered<'_, Found<Option<Account>>> {
            Box::pin(async { read(None) })
        }

        fn of_program(&self, _: &str) -> Answered<'_, Found<Option<Account>>> {
            Box::pin(async { read(None) })
        }
    }

    fn link(closed: bool, keys: &[&[u8]]) -> carrier::crosspond::Link {
        carrier::crosspond::Link {
            network: [7; 32],
            peer: Some(1),
            name: "there".into(),
            epoch_length: 4,
            trusted: 0,
            header: None,
            next_in: 1,
            next_out: 1,
            refused: None,
            closed,
            validators: keys.iter().map(|key| key.to_vec()).collect(),
        }
    }

    async fn over(links: Option<Links>, carrier: &[u8]) -> Option<carrier::crosspond::LinkId> {
        let grants = Grants::new(Arc::new(Linked(links)));
        grants.carried_over([7; 32], carrier).await.value
    }

    #[tokio::test]
    async fn a_carried_session_goes_over_the_one_open_link_and_only_from_a_key_it_trusts() {
        let (a, b) = (b"a".as_slice(), b"b".as_slice());
        assert_eq!(over(Some(vec![(1, link(false, &[a]))]), a).await, Some(1));
        assert_eq!(over(Some(vec![(1, link(false, &[a]))]), b).await, None);
        let reopened = vec![(1, link(true, &[a])), (2, link(false, &[a]))];
        assert_eq!(over(Some(reopened), a).await, Some(2));
        let twins = vec![(1, link(false, &[a])), (2, link(false, &[b]))];
        assert_eq!(over(Some(twins), a).await, None);
        assert_eq!(over(None, a).await, None);
    }

    #[test]
    fn a_grant_row_names_its_room_and_whose_requests_it_decides() {
        let keys = [
            b"kept".to_vec(),
            live::key("general/sub", Some(42)),
            live::key("field", None),
            b"live/field/someone".to_vec(),
            live::nodes_key("private", 43),
            b"lively".to_vec(),
        ];
        let written = keys.map(|key| (key, ())).into();
        assert_eq!(
            rooms_granted(&written),
            [
                ("field", Whose::Everyone),
                ("general/sub", Whose::Accounts([42].into())),
                ("private", Whose::Accounts([43].into())),
            ]
        );
    }

    #[test]
    fn a_verdict_no_grant_decides_is_met_by_no_grant() {
        let accounts = |accounts: &[Account]| Whose::Accounts(accounts.iter().copied().collect());
        let (none, alice, bob) = (accounts(&[]), accounts(&[42]), accounts(&[43]));
        for whose in [&none, &alice, &Whose::Everyone] {
            assert!(!whose.meets(&none), "{whose:?}");
            assert!(!none.meets(whose), "{whose:?}");
        }
        assert!(alice.meets(&alice));
        assert!(!alice.meets(&bob));
        assert!(alice.meets(&Whose::Everyone));
        assert!(Whose::Everyone.meets(&alice));
    }

    #[test]
    fn new_leaders_name_the_sessions_led_by_another_node_than_before() {
        let session = |room: &str| Session {
            program: "town".into(),
            room: room.into(),
        };
        let leaders = |led: &[(&str, &str)]| -> Leaders {
            led.iter()
                .map(|(room, node)| (session(room), node.as_bytes().to_vec()))
                .collect()
        };
        let grants = Grants::new(Arc::new(Running(&[])));
        let first = leaders(&[("ended", "a"), ("kept", "a"), ("passed", "a")]);
        let all = ["ended", "kept", "passed"].map(session);
        assert_eq!(grants.led(first.clone()), all);
        let read = grants.stamp();
        assert_eq!(grants.led(first), []);
        assert!(!grants.moved_since(read), "no session is led by another");
        let next = leaders(&[("begun", "b"), ("kept", "a"), ("passed", "b")]);
        assert_eq!(grants.led(next), ["begun", "ended", "passed"].map(session));
        assert!(
            grants.moved_since(read),
            "a decision read meanwhile is read again"
        );
    }

    #[tokio::test]
    async fn a_waiter_wakes_on_a_write_to_a_row_it_read_and_on_any_it_missed() {
        let written = |key: &[u8]| -> Arc<Written> {
            Arc::new([("identity".to_owned(), [key.to_vec()].into())].into())
        };
        let mut reads = ReadSet::default();
        reads.point("identity", b"alice");
        let rows = Rows::read(reads);
        let grants = Grants::new(Arc::new(Running(&[])));
        let mut moves = grants.moves();
        let mut wait = std::pin::pin!(moves.moved(&rows));
        assert!(futures::poll!(wait.as_mut()).is_pending());
        grants.wrote(written(b"bob"));
        assert!(
            futures::poll!(wait.as_mut()).is_pending(),
            "another key's row is nothing to it"
        );
        grants.wrote(written(b"alice"));
        assert!(futures::poll!(wait.as_mut()).is_ready());

        let mut moves = grants.moves();
        grants.wrote(written(b"alice"));
        grants.wrote(written(b"bob"));
        let mut wait = std::pin::pin!(moves.moved(&rows));
        assert!(
            futures::poll!(wait.as_mut()).is_ready(),
            "a move it did not see may have been its own"
        );

        let mut moves = grants.moves();
        let mut wait = std::pin::pin!(moves.told_all());
        grants.wrote(written(b"alice"));
        assert!(
            futures::poll!(wait.as_mut()).is_pending(),
            "a write is no word for every waiter"
        );
        grants.tell_all();
        assert!(futures::poll!(wait.as_mut()).is_ready());
    }

    #[test]
    fn the_grants_side_of_the_row_decides_the_act() {
        let grant = Grant {
            publish: vec!["presence/*".into()],
            subscribe: vec!["*".into()],
        };
        assert!(grant.publishes("presence/42", 42));
        assert!(!grant.publishes("doc", 42));
        assert!(grant.subscribes("doc", 42));
        assert!(grant.watches());
        assert!(!Grant::default().subscribes("doc", 42));
        assert!(!Grant::default().watches());
    }

    #[test]
    fn an_account_pattern_covers_its_owner_and_no_one_else() {
        let room = Grant {
            publish: vec!["echo/{account}".into(), "board/{account}/*".into()],
            subscribe: vec!["*".into()],
        };
        assert!(room.publishes("echo/42", 42));
        assert!(room.publishes("board/42/0b", 42));
        assert!(!room.publishes("echo/42", 13));
        assert!(!room.publishes("board/42/0b", 13));
        assert!(room.subscribes("echo/42", 13));
        let inbox = Grant {
            publish: Vec::new(),
            subscribe: vec!["inbox/{account}".into(), "lobby".into()],
        };
        assert_eq!(
            watch_patterns(Some(&inbox), 42),
            Some(vec!["inbox/42".to_owned(), "lobby".to_owned()]),
            "a watcher hears its own names alone"
        );
    }

    #[test]
    fn a_row_that_is_no_grant_denies_and_one_with_a_later_builds_field_grants_what_it_did() {
        hosted(|mut hosted| async move {
            let set = |account: Option<Account>, value: Vec<u8>| {
                let key = live::key("room", account);
                Step::Op(HostOp::Set { key, value })
            };
            let later = abi::encode(&(Grant::all(), Some(7u64)));
            let rows = vec![
                set(None, abi::encode(&Grant::all())),
                set(Some(42), vec![0xff, 0xff, 0xff]),
                set(Some(43), later),
            ];
            hosted.apply(1, vec![("probe", abi::encode(&rows))]).await;

            let source = hosted.host.source();
            let granted = |account| granted(&source, "probe", "room", account);
            assert_eq!(granted(41), Some(Grant::all()));
            assert_eq!(granted(42), Some(Grant::default()));
            assert_eq!(granted(43), Some(Grant::all()));
        });
    }
}
