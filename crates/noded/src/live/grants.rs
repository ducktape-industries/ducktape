//! Who may publish and subscribe in a room: the room's program wrote the answer as state under
//! the `live` table, and the node reads it on the confirmed layer. The account's row decides,
//! failing that the `*` row for an account of this chain (a foreign alias has its own alone), and
//! no row means no. Nothing is cached: a row read once per control message is never stale.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::Notify;

use abi::live::{self, Grant};
use abi::{Origin, role::crosspond, role::identity};
use host::Layer;
use live_wire::Account;

use crate::Views;

pub type Answered<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the relay reads from the chain: the account a key acts as, and a grant.
pub trait Chain: Send + Sync + 'static {
    /// The account the identity role answers for `key`; `None` when it holds none or does
    /// not act.
    fn account(&self, key: &[u8]) -> Answered<'_, Option<Account>>;
    /// The grant of `program` for `account` in `room`: its own row, else for an account of this
    /// chain the `*` row, read together so no block falls between them. A row that does not
    /// decode is a deny.
    fn grant(&self, program: &str, room: &str, account: Account) -> Answered<'_, Option<Grant>>;
    fn runs(&self, program: &str) -> Answered<'_, bool>;
    /// The crosspond role's row for the link to `network`: `None` with no such link or no
    /// program bound to the role.
    fn link(&self, network: [u8; 32]) -> Answered<'_, Option<crosspond::Link>>;
}

/// Whether `account` is one of this chain's, which a room's `*` row covers, and not the alias a
/// linked network's user acts as here.
pub fn of_this_chain(account: Account) -> bool {
    (account & abi::Foreign::ALIASES) == 0
}

/// A grant row as the relay reads it: absent, or decoded with a row that is not a grant read
/// as the empty one.
fn decoded(row: Option<Vec<u8>>) -> Option<Grant> {
    let row = row?;
    Some(abi::decode(&row).unwrap_or_default())
}

impl<E: crate::Context> Chain for Views<E> {
    fn account(&self, key: &[u8]) -> Answered<'_, Option<Account>> {
        let key = key.to_vec();
        Box::pin(async move {
            let view = self.now()?;
            let source = view.source();
            let Ok(identity) = source.role(abi::role::IDENTITY) else {
                return None;
            };
            let asked = abi::encode(&identity::Query::Account(key));
            let answered = source
                .query(
                    Layer::Confirmed,
                    self.time(),
                    Origin::System,
                    identity,
                    asked,
                )
                .await;
            let Ok(Ok(bytes)) = answered else {
                return None;
            };
            match abi::decode(&bytes) {
                Ok(identity::Reply::Account(account)) => account,
                Ok(_) | Err(_) => None,
            }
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
        let own = live::key(room, Some(account));
        let everyone = of_this_chain(account).then(|| live::key(room, None));
        let program = program.to_owned();
        Box::pin(async move {
            let now = self.now()?;
            let source = now.source();
            let view = source.view(Layer::Confirmed);
            let own = decoded(view.get(&program, &own).ok().flatten());
            match own {
                Some(grant) => Some(grant),
                None => decoded(view.get(&program, &everyone?).ok().flatten()),
            }
        })
    }

    fn link(&self, network: [u8; 32]) -> Answered<'_, Option<crosspond::Link>> {
        Box::pin(async move {
            let view = self.now()?;
            let source = view.source();
            let Ok(program) = source.role(abi::role::CROSSPOND) else {
                return None;
            };
            let asked = abi::encode(&crosspond::Query::Link { network });
            let answered = source
                .query(
                    Layer::Confirmed,
                    self.time(),
                    Origin::System,
                    program,
                    asked,
                )
                .await;
            let Ok(Ok(bytes)) = answered else {
                return None;
            };
            match abi::decode(&bytes) {
                Ok(crosspond::Reply::Link(row)) => row,
                Ok(_) | Err(_) => None,
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// Whether a key a block wrote is a grant row, so the relay re-reads the program's grants:
/// `live/<room>/<who>`, under `abi::live::TABLE`.
pub fn is_grant_row(key: &[u8]) -> bool {
    let table = live::TABLE.as_bytes();
    key.starts_with(table) && key.get(table.len()) == Some(&b'/')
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

/// The chain's grants, read per request, and a count of the blocks that moved them so a
/// request decided across one is re-read.
pub struct Grants {
    chain: Arc<dyn Chain>,
    generation: AtomicU64,
    identity: AtomicU64,
    /// Woken on every move of the identity table or the crosspond links, and when the node goes
    /// away: a handshake held for a key with no account yet reads it again, a carried session
    /// reads its account and link again, or each hears the node is going. Its own
    /// handle, so a held handshake waits on it holding nothing of the relay.
    held: Arc<Notify>,
}

impl Grants {
    pub fn new(chain: Arc<dyn Chain>) -> Grants {
        Grants {
            chain,
            generation: AtomicU64::new(0),
            identity: AtomicU64::new(0),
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

    pub async fn link(&self, network: [u8; 32]) -> Option<crosspond::Link> {
        self.chain.link(network).await
    }

    /// Moves when a block wrote grants: a decision read before and acted on after is re-read.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn moved(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Moves when a block wrote the identity table: an account read for a session before and
    /// registered after is re-checked, the mirror of `generation` for the handshake's account.
    pub fn identity_generation(&self) -> u64 {
        self.identity.load(Ordering::Acquire)
    }

    pub fn identity_moved(&self) {
        self.identity.fetch_add(1, Ordering::AcqRel);
        self.held.notify_waiters();
    }

    /// A block wrote the crosspond program's state: every carried session reads its link again.
    pub fn links_moved(&self) {
        self.held.notify_waiters();
    }

    /// Whether the link to `network` is open and trusts `carrier`, the key a session carried
    /// from that network came from.
    pub async fn trusts(&self, network: [u8; 32], carrier: &[u8]) -> bool {
        let row = self.chain.link(network).await;
        row.is_some_and(|row| {
            let open = !row.closed;
            open && row.validators.iter().any(|key| key == carrier)
        })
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
    use super::*;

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

        fn runs(&self, program: &str) -> Answered<'_, bool> {
            let runs = self.0.contains(&program);
            Box::pin(async move { runs })
        }

        fn link(&self, _: [u8; 32]) -> Answered<'_, Option<crosspond::Link>> {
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
    fn a_row_that_is_not_a_grant_denies_rather_than_falls_through() {
        assert_eq!(decoded(None), None);
        assert_eq!(
            decoded(Some(vec![0xff, 0xff, 0xff])),
            Some(Grant::default())
        );
        let open = abi::encode(&Grant::all());
        assert_eq!(decoded(Some(open)), Some(Grant::all()));
    }
}
