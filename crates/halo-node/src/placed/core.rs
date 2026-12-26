//! The halo program its network's vote adopted: followed as the validators record it, taken only
//! as the chain proves it whatever the halo verifies, since it runs outside every grant, and run
//! once a validator signed as the node adopted beside it.
use std::path::PathBuf;
use std::sync::Arc;

use abi::protocol::{
    Adoption, CORES, Core, LATEST, START, Start, TURNS, Turns, change_key, core_key,
};
use abi::version::Version;
use abi::{BlobId, open, role};
use futures::StreamExt as _;
use node_home::Workspace;
use node_home::adopted::{self, Due, Role, moves};

use super::TARGET;
use super::run::{Served, fetched_from, held_roles};
use super::state::{Claim, moved_at, opened};
use crate::{Error, LightNode, Seek, Sought};

/// What the halo does about the core adopted last.
enum Took {
    Goes,
    Stays,
    /// Its operator has not accepted this one, and the workspace does not follow by itself.
    Unaccepted(BlobId),
}

enum Heard {
    Moved(u64),
    Accepted,
    Cut,
}

pub(crate) async fn followed(served: Arc<Served>, home: PathBuf, mut claim: Claim) -> Error {
    let home = Workspace::at(home);
    let mut heads = served.newest.subscribe();
    let prefixes = [LATEST, CORES, TURNS].map(|prefix| prefix.as_bytes().to_vec());
    loop {
        let valset = match validators(&served).await {
            Ok(valset) => valset,
            Err(why) => return Error::Setup(why),
        };
        let follow = || served.client.follow(&valset, &prefixes);
        let mut stream = match opened(follow, &mut heads, &mut claim, "the adopted core").await {
            Ok(stream) => stream,
            Err(error) => return error.into(),
        };
        let mut unaccepted = None;
        let mut moved = 0;
        loop {
            let heard = tokio::select! {
                pushed = stream.next() => match pushed {
                    Some(Ok(pushed)) => match moved_at(&pushed) {
                        Some(height) => Heard::Moved(height),
                        None => continue,
                    },
                    Some(Err(_)) | None => Heard::Cut,
                },
                blob = accepted(&home, unaccepted, &mut heads) => match blob {
                    Ok(()) => Heard::Accepted,
                    Err(stopped) => return stopped,
                },
            };
            moved = match heard {
                Heard::Moved(height) => height,
                Heard::Accepted => moved,
                Heard::Cut => break,
            };
            unaccepted = loop {
                heads.borrow_and_update();
                match taken(&served, &home, &valset, moved).await {
                    Ok(Took::Goes) => return Error::Outdated,
                    Ok(Took::Stays) => break None,
                    Ok(Took::Unaccepted(blob)) => break Some(blob),
                    Err(why) => untaken(moved, &why),
                }
                if heads.changed().await.is_err() {
                    return Error::Stopped;
                }
            };
        }
    }
}

async fn accepted<T>(
    home: &Workspace,
    core: Option<BlobId>,
    heads: &mut tokio::sync::watch::Receiver<T>,
) -> Result<(), Error> {
    let Some(core) = core else {
        return std::future::pending().await;
    };
    loop {
        if heads.changed().await.is_err() {
            return Err(Error::Stopped);
        }
        if adopted::follows(home, core).is_ok_and(|follows| follows) {
            return Ok(());
        }
    }
}

async fn validators(served: &Served) -> Result<String, String> {
    let roles = held_roles(served).await?;
    let bound = roles.get(role::VALIDATORS).cloned();
    bound.ok_or_else(|| "the network's roles bind no validators program".to_owned())
}

async fn taken(
    served: &Served,
    home: &Workspace,
    valset: &str,
    height: u64,
) -> Result<Took, String> {
    let dir = home.dir();
    let (version, core) = adopted_last(&served.light, valset, height).await?;
    let held = adopted::taken(dir, Role::Halo, version).map_err(said)?;
    let platform = adopted::platform();
    let running = adopted::running();
    let blob = match adopted::due(core.as_ref(), Role::Halo, &platform, held, running) {
        Due::Take(blob) | Due::Taken(blob) => blob,
        Due::Unreleased => {
            adopted::unnamed(dir, Role::Halo, version).map_err(said)?;
            return Ok(Took::Stays);
        }
        Due::Running => return Ok(Took::Stays),
    };
    if !adopted::follows(home, blob).map_err(said)? {
        return Ok(Took::Unaccepted(blob));
    }
    if held != Some(blob) {
        let body = body(served, blob).await?;
        adopted::take(dir, Role::Halo, version, &blob, &body).map_err(said)?;
    }
    let turns = proven(&served.light, valset, TURNS.as_bytes().to_vec(), height).await?;
    let turns = turns.and_then(|row| open::read::<Turns>(&row));
    let turns = turns.filter(|turns| turns.version == version);
    let went_back = moves::went_back(dir, Role::Halo).map_err(said)?;
    if !goes(blob, turns.as_ref(), went_back.as_ref()) {
        return Ok(Took::Stays);
    }
    let decision = turns.map(|turns| turns.decision);
    moves::choose(dir, Role::Halo, blob, decision, crate::EXECUTES).map_err(said)?;
    Ok(Took::Goes)
}

fn goes(blob: BlobId, turns: Option<&Turns>, went_back: Option<&moves::Try>) -> bool {
    let decision = turns.map(|turns| turns.decision);
    let went_back_from_it =
        went_back.is_some_and(|tried| tried.core == blob && tried.decision == decision);
    let is_proven = turns.is_none_or(|turns| turns.signed);
    is_proven && !went_back_from_it
}

/// The protocol version a network adopted last and the core named for it, as its validators' records
/// prove them at a closed epoch no earlier than `after`.
pub async fn adopted_last(
    light: &LightNode,
    valset: &str,
    after: u64,
) -> Result<(u64, Option<Core>), String> {
    voted(|key| proven(light, valset, key, after)).await
}

async fn voted<F>(row: impl Fn(Vec<u8>) -> F) -> Result<(u64, Option<Core>), String>
where
    F: Future<Output = Result<Option<Vec<u8>>, String>>,
{
    let version = match row(LATEST.as_bytes().to_vec()).await? {
        Some(latest) => {
            let from: u64 = read(&latest)?;
            let change = row(change_key(from)).await?;
            let change = change.ok_or("the close holds no change its latest names")?;
            read::<Adoption>(&change)?.upgrade.next.version
        }
        None => match row(START.as_bytes().to_vec()).await? {
            Some(start) => {
                let first = read::<Start>(&start)?.first();
                first.ok_or("the protocol starts at no version")?.version
            }
            None => Version::First as u64,
        },
    };
    let core = row(core_key(version)).await?;
    let core = core.as_deref().map(read::<Core>).transpose()?;
    Ok((version, core))
}

async fn proven(
    light: &LightNode,
    valset: &str,
    key: Vec<u8>,
    after: u64,
) -> Result<Option<Vec<u8>>, String> {
    let row = Seek { key, value: None };
    let mut sought = light.verified(valset, &[row], after).await?;
    match sought.pop() {
        Some(Sought::Written(value)) => Ok(Some(value)),
        Some(Sought::Missing) | None => Ok(None),
    }
}

async fn body(served: &Served, blob: BlobId) -> Result<Vec<u8>, String> {
    let held = fetched_from(served, &served.client, &[blob]).await;
    let held = held.map_err(|refusal| refusal.sentence)?.pop().flatten();
    let held =
        held.ok_or_else(|| format!("the halo's node does not hold the blob {blob:?} yet"))?;
    Ok(held.body)
}

fn read<T: borsh::BorshDeserialize>(value: &[u8]) -> Result<T, String> {
    abi::decode(value).map_err(|refusal| refusal.sentence)
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn untaken(height: u64, why: &str) {
    tracing::warn!(
        target: TARGET,
        event = "core_untaken",
        height,
        %why,
        "the halo could not take the core its network adopted; it tries again at its node's next head"
    );
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use abi::protocol::{Activation, Binary, Founding, Platform, Upgrade};

    use super::*;

    type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

    async fn voted_in(rows: &Rows) -> Result<(u64, Option<Core>), String> {
        voted(|key| std::future::ready(Ok(rows.get(&key).cloned()))).await
    }

    fn founded(version: u64) -> Rows {
        let start = Start::Created(Founding {
            genesis: [1; 32],
            epoch_length: 64,
            version,
        });
        Rows::from([(START.as_bytes().to_vec(), abi::encode(&start))])
    }

    fn adopts(rows: &mut Rows, version: u64, from: u64) {
        let activation = |version, from| Activation { version, from };
        let upgrade = Upgrade {
            previous: activation(version - 1, 0),
            next: activation(version, from),
        };
        let adoption = Adoption {
            at: from - 1,
            upgrade,
        };
        rows.insert(change_key(from), abi::encode(&adoption));
        rows.insert(LATEST.as_bytes().to_vec(), abi::encode(&from));
    }

    fn core(version: u64) -> Core {
        let binary = |byte| Binary {
            blob: BlobId::Sha256([byte; 32]),
            len: 3,
        };
        Core {
            version,
            platforms: vec![Platform {
                name: adopted::platform(),
                node: binary(4),
                halo: binary(5),
            }],
        }
    }

    #[tokio::test]
    async fn the_vote_a_close_proves_is_its_newest_version_and_the_core_named_for_it() {
        let mut rows = founded(2);
        assert_eq!(voted_in(&rows).await, Ok((2, None)));
        rows.insert(core_key(2), abi::encode(&core(2)));
        assert_eq!(voted_in(&rows).await, Ok((2, Some(core(2)))));
        adopts(&mut rows, 3, 128);
        assert_eq!(voted_in(&rows).await, Ok((3, None)));
        rows.insert(core_key(3), abi::encode(&core(3)));
        assert_eq!(voted_in(&rows).await, Ok((3, Some(core(3)))));
    }

    #[test]
    fn a_halo_goes_once_a_validator_signed_and_never_back_to_a_core_it_left() {
        let blob = BlobId::Sha256([5; 32]);
        let turns = |decision, signed| Turns {
            decision,
            version: 3,
            signed,
            failed: None,
            away: Vec::new(),
            source: None,
        };
        let left = moves::Try {
            core: blob,
            decision: Some(2),
            executes_before: 3,
            step: moves::Step::Failed {
                why: "no".to_owned(),
            },
        };
        assert!(goes(blob, None, None));
        assert!(!goes(blob, Some(&turns(2, false)), None));
        assert!(goes(blob, Some(&turns(2, true)), None));
        assert!(!goes(blob, Some(&turns(2, true)), Some(&left)));
        assert!(goes(blob, Some(&turns(3, true)), Some(&left)));
        assert!(goes(
            BlobId::Sha256([6; 32]),
            Some(&turns(2, true)),
            Some(&left)
        ));
    }

    #[tokio::test]
    async fn a_ledger_that_holds_no_start_runs_the_first_version_and_voted_no_core() {
        let first = Version::First as u64;
        assert_eq!(voted_in(&Rows::new()).await, Ok((first, None)));
    }

    #[tokio::test]
    async fn a_close_that_proves_no_whole_vote_names_no_core() {
        let mut rows = founded(2);
        adopts(&mut rows, 3, 128);
        rows.remove(&change_key(128));
        assert!(voted_in(&rows).await.is_err());
        let unproven = voted(|_| std::future::ready(Err("not proven".to_owned()))).await;
        assert_eq!(unproven, Err("not proven".to_owned()));
    }
}
