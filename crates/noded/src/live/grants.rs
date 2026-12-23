//! Who may publish and subscribe in a room: the room's program wrote the answer as state under
//! the `live` table, and the node reads it on the confirmed layer. The account's row decides,
//! failing that the `*` row for an account of this chain (a linked network's user has its own
//! alone), and
//! no row means no. Nothing is cached: a row read once per control message is never stale.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::Notify;

use abi::carrier::{self, sessions};
use abi::live::{self, Grant};
use abi::session::Session;
use abi::{FOREIGN, Origin, ProgramId};
use host::{Layer, Source};
use live_wire::{Account, Speaker};

use super::said::Voice;
use super::table::Dirty;
use crate::Views;

pub type Answered<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the relay reads from the chain: the account a key acts as, and a grant.
pub trait Chain: Send + Sync + 'static {
    /// The account the identity role answers for `key`; `None` when it holds none or does
    /// not act.
    fn account(&self, key: &[u8]) -> Answered<'_, Option<Account>>;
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
    fn runs(&self, program: &str) -> Answered<'_, bool>;
    /// Every crosspond link to `network`, with its row: empty with no program bound to the role,
    /// and `None` when any of them does not read, so no link hides from the one-link rule.
    fn links(
        &self,
        network: [u8; 32],
    ) -> Answered<'_, Option<Vec<(carrier::crosspond::LinkId, carrier::crosspond::Link)>>>;
    /// The account identity issued the user `account` of the network over `link`; `None` before
    /// a packet of theirs was taken.
    fn foreign(
        &self,
        link: carrier::crosspond::LinkId,
        account: Account,
    ) -> Answered<'_, Option<Account>>;
    /// The key of the node the sessions role names to lead `room`'s session, and the account of
    /// `program`, which that node speaks as in the room.
    fn leads(&self, program: &str, room: &str) -> Answered<'_, Option<(Vec<u8>, Account)>>;
}

/// Whether `account` is one of this chain's, which a room's `*` row covers, and not the account
/// a linked network's user acts as here.
pub fn of_this_chain(account: Account) -> bool {
    account < FOREIGN
}

impl<E: crate::Context> Chain for Views<E> {
    fn account(&self, key: &[u8]) -> Answered<'_, Option<Account>> {
        let key = key.to_vec();
        Box::pin(async move {
            let view = self.now()?;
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

    fn links(
        &self,
        network: [u8; 32],
    ) -> Answered<'_, Option<Vec<(carrier::crosspond::LinkId, carrier::crosspond::Link)>>> {
        Box::pin(async move {
            let view = self.now()?;
            let source = view.source();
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
                    crosspond_read(&source, self.time(), asked).await?
                else {
                    return None;
                };
                for link in links {
                    let asked = carrier::crosspond::Read::Link { link };
                    let carrier::crosspond::Answer::Link(Some(row)) =
                        crosspond_read(&source, self.time(), asked).await?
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
        })
    }

    fn foreign(
        &self,
        link: carrier::crosspond::LinkId,
        account: Account,
    ) -> Answered<'_, Option<Account>> {
        Box::pin(async move {
            let view = self.now()?;
            let source = view.source();
            let asked =
                carrier::Read::Identity(carrier::identity::Read::OfForeign { link, account });
            identity_account(&source, self.time(), asked).await
        })
    }

    fn leads(&self, program: &str, room: &str) -> Answered<'_, Option<(Vec<u8>, Account)>> {
        let session = Session {
            program: program.to_owned(),
            room: room.to_owned(),
        };
        let owner = carrier::identity::Read::OfProgram(program.to_owned());
        Box::pin(async move {
            let view = self.now()?;
            let source = view.source();
            let asked = carrier::Read::Sessions(sessions::Read::Session(session));
            let carrier::Answer::Sessions(sessions::Answer::Session(Some(row))) =
                carried(&source, self.time(), asked).await?
            else {
                return None;
            };
            let owner = carrier::Read::Identity(owner);
            let account = identity_account(&source, self.time(), owner).await?;
            Some((row.leader?, account))
        })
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
    nodes.iter().any(|named| named == node)
}

fn named_nodes(row: &[u8]) -> Vec<Vec<u8>> {
    abi::open::read(row).unwrap_or_default()
}

async fn identity_account<E: crate::Context>(
    source: &host::Source<'_, E>,
    time: u64,
    read: carrier::Read,
) -> Option<Account> {
    let answer = carried(source, time, read).await?;
    match answer {
        carrier::Answer::Identity(carrier::identity::Answer::Account(account)) => account,
        _ => None,
    }
}

async fn crosspond_read<E: crate::Context>(
    source: &host::Source<'_, E>,
    time: u64,
    read: carrier::crosspond::Read,
) -> Option<carrier::crosspond::Answer> {
    match carried(source, time, carrier::Read::Crosspond(read)).await? {
        carrier::Answer::Crosspond(answer) => Some(answer),
        _ => None,
    }
}

async fn carried<E: crate::Context>(
    source: &host::Source<'_, E>,
    time: u64,
    read: carrier::Read,
) -> Option<carrier::Answer> {
    let asked = abi::encode(&read);
    let answered = source
        .query(
            Layer::Confirmed,
            time,
            Origin::System,
            carrier::PROGRAM,
            asked,
        )
        .await;
    let Ok(Ok(bytes)) = answered else {
        return None;
    };
    abi::open::read(&bytes)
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

/// Whether a key a block wrote says who may do what in a room, or through which nodes, so the
/// relay re-reads the program's grants.
pub fn is_grant_row(key: &[u8]) -> bool {
    [live::TABLE, live::NODES].iter().any(|table| {
        let table = table.as_bytes();
        key.starts_with(table) && key.get(table.len()) == Some(&b'/')
    })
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

/// The chain's grants, read per request, and a count of the blocks that moved them and each
/// role they are read beside, so a request decided across one is re-read.
pub struct Grants {
    chain: Arc<dyn Chain>,
    grants: AtomicU64,
    identity: AtomicU64,
    links: AtomicU64,
    sessions: AtomicU64,
    /// Woken on every move of the identity table or the crosspond links, and when the node goes
    /// away: a handshake held for a key with no account yet reads it again, a carried session
    /// reads its account and link again, or each hears the node is going. Its own
    /// handle, so a held handshake waits on it holding nothing of the relay.
    held: Arc<Notify>,
}

/// Where the counts stood before a decision was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    grants: u64,
    identity: u64,
    links: u64,
    sessions: u64,
}

impl Grants {
    pub fn new(chain: Arc<dyn Chain>) -> Grants {
        Grants {
            chain,
            grants: AtomicU64::new(0),
            identity: AtomicU64::new(0),
            links: AtomicU64::new(0),
            sessions: AtomicU64::new(0),
            held: Arc::new(Notify::new()),
        }
    }

    pub async fn account(&self, key: &[u8]) -> Option<Account> {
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
    ) -> Option<(carrier::crosspond::LinkId, carrier::crosspond::Link)> {
        let links = self.chain.links(network).await?;
        let mut open = links.into_iter().filter(|(_, row)| !row.closed);
        let only = open.next()?;
        open.next().is_none().then_some(only)
    }

    pub async fn carried_over(
        &self,
        network: [u8; 32],
        carrier: &[u8],
    ) -> Option<carrier::crosspond::LinkId> {
        let (link, row) = self.only_link(network).await?;
        row.validators
            .iter()
            .any(|key| key == carrier)
            .then_some(link)
    }

    /// The account identity issued the user `account` of the network over `link`.
    pub async fn foreign(
        &self,
        link: carrier::crosspond::LinkId,
        account: Account,
    ) -> Option<Account> {
        self.chain.foreign(link, account).await
    }

    /// The account `from` speaks as in `track`'s room through `voice`, as the chain has it now.
    pub async fn speaks_as(&self, from: &[u8], voice: &Voice, namespace: &str) -> Option<Account> {
        let speaker = match voice {
            Voice::Own(named) => {
                let own = self.account(from).await?;
                return named.is_none_or(|named| named == own).then_some(own);
            }
            Voice::For(speaker) => speaker,
        };
        match speaker {
            Speaker::Client { key, .. } => self.account(key).await,
            Speaker::Guest {
                network,
                account,
                carrier,
                ..
            } => {
                let link = self.carried_over(*network, carrier).await?;
                self.foreign(link, *account).await
            }
            Speaker::Leader => {
                let place = self.place(namespace).await?;
                let (leader, account) = self.chain.leads(place.program, place.room).await?;
                (leader == from).then_some(account)
            }
        }
    }

    /// Whether `from` may speak and hear for `account` in the room of `namespace`: for a client
    /// as the room's program names its nodes, by any other voice wherever the chain bears it out.
    pub async fn through(
        &self,
        from: &[u8],
        voice: &Voice,
        namespace: &str,
        account: Account,
    ) -> bool {
        let client = matches!(voice, Voice::For(Speaker::Client { .. }));
        if !client {
            return true;
        }
        let Some(place) = self.place(namespace).await else {
            return false;
        };
        self.chain
            .through(place.program, place.room, account, from)
            .await
    }

    /// Taken before a decision is read, so what a block moves during or after the read is seen
    /// by [`Self::moved_since`] once the decision stands.
    pub fn stamp(&self) -> Stamp {
        Stamp {
            grants: self.grants.load(Ordering::Acquire),
            identity: self.identity.load(Ordering::Acquire),
            links: self.links.load(Ordering::Acquire),
            sessions: self.sessions.load(Ordering::Acquire),
        }
    }

    /// What blocks moved since `read`, of `program`'s grants when the decision read them.
    pub fn moved_since(&self, read: Stamp, program: Option<ProgramId>) -> Dirty {
        let now = self.stamp();
        let regranted = now.grants != read.grants;
        Dirty {
            programs: program.filter(|_| regranted).into_iter().collect(),
            identity: now.identity != read.identity,
            links: now.links != read.links,
            sessions: now.sessions != read.sessions,
        }
    }

    pub fn moved(&self) {
        self.grants.fetch_add(1, Ordering::AcqRel);
    }

    pub fn identity_moved(&self) {
        self.identity.fetch_add(1, Ordering::AcqRel);
        self.held.notify_waiters();
    }

    /// A block wrote the crosspond program's state: every carried session reads its link again.
    pub fn links_moved(&self) {
        self.links.fetch_add(1, Ordering::AcqRel);
        self.held.notify_waiters();
    }

    /// A block wrote the sessions program's state: a room may have another leader.
    pub fn sessions_moved(&self) {
        self.sessions.fetch_add(1, Ordering::AcqRel);
    }

    /// What a held handshake waits on: a `notified` armed (`enable`) before a read sees a move
    /// between the read and the wait.
    pub fn held(&self) -> Arc<Notify> {
        self.held.clone()
    }

    /// The node goes away: every held handshake wakes to hear it.
    pub fn going_away(&self) {
        self.held.notify_waiters();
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
        });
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
        fn account(&self, _: &[u8]) -> Answered<'_, Option<Account>> {
            Box::pin(async { None })
        }

        fn grant(&self, _: &str, _: &str, _: Account) -> Answered<'_, Option<Grant>> {
            Box::pin(async { None })
        }

        fn through(&self, _: &str, _: &str, _: Account, _: &[u8]) -> Answered<'_, bool> {
            Box::pin(async { true })
        }

        fn runs(&self, program: &str) -> Answered<'_, bool> {
            let runs = self.0.contains(&program);
            Box::pin(async move { runs })
        }

        fn links(
            &self,
            _: [u8; 32],
        ) -> Answered<'_, Option<Vec<(carrier::crosspond::LinkId, carrier::crosspond::Link)>>>
        {
            Box::pin(async { Some(Vec::new()) })
        }

        fn foreign(
            &self,
            _: carrier::crosspond::LinkId,
            _: Account,
        ) -> Answered<'_, Option<Account>> {
            Box::pin(async { None })
        }

        fn leads(&self, _: &str, _: &str) -> Answered<'_, Option<(Vec<u8>, Account)>> {
            Box::pin(async { None })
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

    struct Linked(Option<Vec<(carrier::crosspond::LinkId, carrier::crosspond::Link)>>);

    impl Chain for Linked {
        fn account(&self, _: &[u8]) -> Answered<'_, Option<Account>> {
            Box::pin(async { None })
        }

        fn grant(&self, _: &str, _: &str, _: Account) -> Answered<'_, Option<Grant>> {
            Box::pin(async { None })
        }

        fn through(&self, _: &str, _: &str, _: Account, _: &[u8]) -> Answered<'_, bool> {
            Box::pin(async { true })
        }

        fn runs(&self, _: &str) -> Answered<'_, bool> {
            Box::pin(async { false })
        }

        fn links(
            &self,
            _: [u8; 32],
        ) -> Answered<'_, Option<Vec<(carrier::crosspond::LinkId, carrier::crosspond::Link)>>>
        {
            let links = self.0.clone();
            Box::pin(async move { links })
        }

        fn foreign(
            &self,
            _: carrier::crosspond::LinkId,
            _: Account,
        ) -> Answered<'_, Option<Account>> {
            Box::pin(async { None })
        }

        fn leads(&self, _: &str, _: &str) -> Answered<'_, Option<(Vec<u8>, Account)>> {
            Box::pin(async { None })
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

    async fn over(
        links: Option<Vec<(carrier::crosspond::LinkId, carrier::crosspond::Link)>>,
        carrier: &[u8],
    ) -> Option<carrier::crosspond::LinkId> {
        let grants = Grants::new(Arc::new(Linked(links)));
        grants.carried_over([7; 32], carrier).await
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
