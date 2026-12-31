//! What is asked of the logs this computer keeps: each row the halo role's program holds of this computer under
//! `LOG_ASKS` is one ask of somebody its owner lets read. The halo hears of it by a follow and answers by an op of
//! that program, for as long as the row stands at the newest height a member told it of: a member that is behind
//! brings back nothing and takes nothing away. Where the halo verifies what its node tells it, an ask is answered
//! once a close proves it.
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;

use abi::open::Open;
use abi::role::halo::{LOG_ASKS, LogAsk};
use abi::{Roles, role};
use futures::StreamExt as _;
use futures::future::{AbortHandle, AbortRegistration, Abortable};
use futures::stream::FuturesUnordered;
use node_client::wire::{Head, Pushed};
use tokio::sync::watch;

use super::halo_op::{Unsaid, log_read, said};
use super::run::{Served, Unlanded};
use super::state::{Claim, opened};
use super::{Registration, TARGET, current};
use crate::Seek;
use crate::mesh::vouched::keyed;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

/// Answers what is asked for as long as the halo hears heads.
pub(super) async fn answered(served: Arc<Served>, me: Vec<u8>, mut claim: Claim) {
    let claimed = |state: &Registration| *state == Registration::Held;
    if claim.registration.wait_for(claimed).await.is_err() {
        return;
    }
    let rows = keyed(LOG_ASKS.as_bytes(), &me);
    let mut heads = served.newest.subscribe();
    let mut roles = served.roles.subscribe();
    loop {
        let Some(halo) = bound(&mut roles, None).await else {
            return;
        };
        tokio::select! {
            () = answered_by(&served, &halo, &rows, &mut heads, &mut claim) => return,
            another = bound(&mut roles, Some(&halo)) => {
                if another.is_none() {
                    return;
                }
            }
        }
    }
}

/// The program that fills the halo role, once it is another than `before`.
pub(super) async fn bound(
    roles: &mut watch::Receiver<Option<Roles>>,
    before: Option<&str>,
) -> Option<String> {
    let halo = |roles: &Option<Roles>| roles.as_ref()?.get(role::HALO).cloned();
    let is_another = |roles: &Option<Roles>| {
        let halo = halo(roles);
        halo.is_some() && halo.as_deref() != before
    };
    let roles = roles.wait_for(is_another).await.ok()?;
    halo(&roles)
}

/// Only its logs wait on this, so a node that refuses the follow does not end the halo.
async fn answered_by(
    served: &Served,
    halo: &str,
    rows: &[u8],
    heads: &mut watch::Receiver<Option<Head>>,
    claim: &mut Claim,
) {
    let prefixes = [rows.to_vec()];
    let mut asked = Asked::default();
    let mut begun = Begun::default();
    let mut answering = FuturesUnordered::new();
    loop {
        let follow = || served.client.follow(halo, &prefixes);
        let mut stream = match opened(follow, heads, claim, "what is asked of its logs").await {
            Ok(stream) => stream,
            Err(why) => {
                tracing::info!(
                    target: TARGET,
                    event = "log_asks_unfollowed",
                    %why,
                    "the halo no longer hears what is asked of the logs it keeps; it goes on as it was"
                );
                return std::future::pending().await;
            }
        };
        let mut seed = Rows::new();
        loop {
            tokio::select! {
                pushed = stream.next() => {
                    let Some(Ok(pushed)) = pushed else {
                        break;
                    };
                    if !asked.told(&mut seed, pushed) {
                        continue;
                    }
                    for (row, ends) in begun.go_by(&asked) {
                        let ask = asked.rows[&row].clone();
                        let answer = answer(served, halo, asked.height, row, ask);
                        answering.push(Abortable::new(answer, ends));
                    }
                }
                Some(_) = answering.next() => {}
            }
        }
    }
}

/// What this computer is asked at the newest height a member told it of.
#[derive(Default)]
struct Asked {
    height: u64,
    rows: Rows,
}

impl Asked {
    /// Takes what a follow told, whose first rows gather in `seed` until it says at which height they stood, and
    /// says whether this is news. A member that is behind the one before it tells again what this knows already.
    fn told(&mut self, seed: &mut Rows, pushed: Pushed) -> bool {
        match pushed {
            Pushed::Seed { entries, .. } => {
                seed.extend(entries);
                false
            }
            Pushed::Seeded { height } if height >= self.height => {
                self.height = height;
                self.rows = std::mem::take(seed);
                true
            }
            Pushed::Block { height, writes, .. } if height > self.height => {
                self.height = height;
                for (row, ask) in writes {
                    match ask {
                        Some(ask) => self.rows.insert(row, ask),
                        None => self.rows.remove(&row),
                    };
                }
                true
            }
            Pushed::Seeded { .. }
            | Pushed::Block { .. }
            | Pushed::Answer { .. }
            | Pushed::Flushed { .. } => false,
        }
    }
}

/// The asks whose answer was begun, each with what ends that. One stays for as long as it stands, answered or
/// not, so none is answered twice.
#[derive(Default)]
struct Begun(BTreeMap<Vec<u8>, AbortHandle>);

impl Begun {
    /// Ends the answer of each ask that stands no more, and names those that are new.
    fn go_by(&mut self, asked: &Asked) -> Vec<(Vec<u8>, AbortRegistration)> {
        self.0.retain(|row, answer| {
            let stands = asked.rows.contains_key(row);
            if !stands {
                answer.abort();
            }
            stands
        });
        let mut new = Vec::new();
        for row in asked.rows.keys() {
            if let Entry::Vacant(unasked) = self.0.entry(row.clone()) {
                let (answer, ends) = AbortHandle::new_pair();
                unasked.insert(answer);
                new.push((row.clone(), ends));
            }
        }
        new
    }
}

/// Answers one ask, told at the height `told_at`, tried again at each head until the network took the answer or
/// refused it.
async fn answer(served: &Served, halo: &str, told_at: u64, row: Vec<u8>, ask: Vec<u8>) {
    let mut heads = served.newest.subscribe();
    let mut attempts: u64 = 0;
    loop {
        heads.borrow_and_update();
        let Err(why) = tried(served, halo, told_at, &row, &ask).await else {
            return;
        };
        attempts += 1;
        if attempts.is_power_of_two() {
            tracing::warn!(
                target: TARGET,
                event = "log_ask_unanswered",
                attempts,
                %why,
                "what is asked of a log could not be answered; the halo tries again at the next head"
            );
        }
        if heads.changed().await.is_err() {
            return;
        }
    }
}

async fn tried(
    served: &Served,
    halo: &str,
    told_at: u64,
    row: &[u8],
    ask: &[u8],
) -> Result<(), String> {
    if served.light.verifies() {
        let sought = [Seek {
            key: row.to_vec(),
            value: None,
        }];
        let found = served.light.seek(halo, &sought, told_at).await?;
        if !found.first().is_some_and(|found| current(found, ask)) {
            return Ok(());
        }
    }
    let Some(number) = numbered(row) else {
        return Ok(());
    };
    let read = match read(ask) {
        Some(ask) => served.program_logs.asked(ask).await,
        None => Err("this computer's halo is too old to read what is asked of it".to_owned()),
    };
    match said(served, &served.node(), &log_read(number, &read)).await {
        Ok(()) => Ok(()),
        Err(Unsaid::Unread(why)) => Err(why),
        Err(Unsaid::Unlanded(Unlanded::Unknown(refusal) | Unlanded::Unpooled(refusal))) => {
            Err(refusal.sentence)
        }
        Err(Unsaid::Untaken(why)) => {
            untaken(&why);
            Ok(())
        }
        Err(Unsaid::Unlanded(Unlanded::Refused(refusal))) => {
            untaken(&refusal.sentence);
            Ok(())
        }
    }
}

fn read(ask: &[u8]) -> Option<LogAsk> {
    let ask: Open<LogAsk> = abi::decode(ask).ok()?;
    ask.read()
}

/// The ask's number, which its row's key ends in.
fn numbered(row: &[u8]) -> Option<u64> {
    let (_, number) = row.split_last_chunk::<8>()?;
    Some(u64::from_be_bytes(*number))
}

fn untaken(why: &str) {
    tracing::info!(
        target: TARGET,
        event = "log_answer_untaken",
        %why,
        "the network took no answer to what was asked of a log, as when it was taken back while the halo read"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(number: u64) -> Vec<u8> {
        let mut row = keyed(LOG_ASKS.as_bytes(), &[7; 32]);
        row.extend_from_slice(&number.to_be_bytes());
        row
    }

    fn seeded(asked: &mut Asked, height: u64, rows: &[u64]) -> bool {
        let mut seed = Rows::new();
        let entries = rows.iter().map(|number| (row(*number), vec![1])).collect();
        assert!(!asked.told(&mut seed, Pushed::Seed { height, entries }));
        asked.told(&mut seed, Pushed::Seeded { height })
    }

    fn block(asked: &mut Asked, height: u64, writes: &[(u64, bool)]) -> bool {
        let writes = writes
            .iter()
            .map(|(number, stands)| (row(*number), stands.then(|| vec![1])));
        let block = Pushed::Block {
            height,
            root: abi::Root([0; 32]),
            writes: writes.collect(),
            answers: Vec::new(),
        };
        asked.told(&mut Rows::new(), block)
    }

    fn numbers<'a>(rows: impl IntoIterator<Item = &'a Vec<u8>>) -> Vec<u64> {
        rows.into_iter().filter_map(|row| numbered(row)).collect()
    }

    #[test]
    fn each_ask_that_stands_or_is_written_is_begun_once_and_one_taken_back_is_ended() {
        let mut asked = Asked::default();
        let mut begun = Begun::default();
        assert!(seeded(&mut asked, 5, &[1, 2]));
        let first = begun.go_by(&asked);
        assert_eq!(numbers(first.iter().map(|(row, _)| row)), [1, 2]);
        assert!(block(&mut asked, 6, &[(1, false), (300, true)]));
        let next = begun.go_by(&asked);
        assert_eq!(numbers(next.iter().map(|(row, _)| row)), [300]);
        let ended = |(_, ends): (Vec<u8>, AbortRegistration)| {
            use futures::FutureExt as _;
            Abortable::new(std::future::pending::<()>(), ends)
                .now_or_never()
                .is_some()
        };
        let ended: Vec<bool> = first.into_iter().chain(next).map(ended).collect();
        assert_eq!(ended, [true, false, false]);
    }

    #[test]
    fn a_member_that_is_behind_takes_no_ask_away_and_brings_none_back() {
        let mut asked = Asked::default();
        let mut begun = Begun::default();
        assert!(seeded(&mut asked, 5, &[1]));
        assert!(block(&mut asked, 8, &[(1, false), (2, true)]));
        begun.go_by(&asked);
        assert!(!seeded(&mut asked, 6, &[1]), "it stands two blocks behind");
        assert!(!block(&mut asked, 8, &[(1, false), (2, true)]));
        assert_eq!(numbers(asked.rows.keys()), [2]);
        assert!(begun.go_by(&asked).is_empty());
        assert!(block(&mut asked, 9, &[(3, true)]));
        assert_eq!(numbers(asked.rows.keys()), [2, 3]);
        assert!(
            seeded(&mut asked, 9, &[3]),
            "one that is as far tells it whole"
        );
        assert_eq!(numbers(asked.rows.keys()), [3]);
    }

    #[test]
    fn an_ask_is_read_as_its_row_holds_it_and_one_a_later_network_grew_is_read_too() {
        let ask = LogAsk {
            by: 21,
            program: "ducktape-industries/model".to_owned(),
            before: Some(40),
            lines: 100,
            exactly: Some([3; 32]),
        };
        assert_eq!(read(&abi::encode(&Open::of(&ask))), Some(ask.clone()));
        let grown = [abi::encode(&ask), vec![1]].concat();
        let grown = Open::<LogAsk>::carried(grown);
        assert_eq!(read(&abi::encode(&grown)), Some(ask));
        assert_eq!(read(&[]), None);
    }

    #[tokio::test]
    async fn the_asks_are_heard_from_another_program_once_it_fills_the_role() {
        let filled = |halo: &str| Some(Roles::declared([(role::HALO, halo)]).unwrap());
        let (roles, mut told) = watch::channel(None);
        roles.send_replace(filled("halo"));
        assert_eq!(bound(&mut told, None).await.as_deref(), Some("halo"));
        let mut another = Box::pin(bound(&mut told, Some("halo")));
        assert!(futures::poll!(&mut another).is_pending());
        roles.send_replace(filled("computers"));
        assert_eq!(another.await.as_deref(), Some("computers"));
        drop(roles);
        assert_eq!(bound(&mut told, Some("computers")).await, None);
    }
}
