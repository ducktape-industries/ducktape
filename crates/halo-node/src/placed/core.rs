//! The halo program its network's vote adopted: followed as the validators record it, taken only
//! as the chain proves it whatever the halo verifies, since it runs outside every grant.
use std::path::PathBuf;
use std::sync::Arc;

use abi::protocol::{Adoption, CORES, Core, LATEST, START, Start, change_key, core_key};
use abi::version::Version;
use abi::{BlobId, role};
use futures::StreamExt as _;
use node_home::adopted::{self, Due, Role};

use super::TARGET;
use super::run::{Served, fetched_from, held_roles};
use super::state::{asked, moved_at};
use crate::{Error, LightNode, Seek, Sought};

pub(crate) async fn followed(served: Arc<Served>, home: PathBuf) -> Error {
    let mut heads = served.newest.subscribe();
    let prefixes = [LATEST.as_bytes().to_vec(), CORES.as_bytes().to_vec()];
    loop {
        let valset = match validators(&served).await {
            Ok(valset) => valset,
            Err(why) => return Error::Setup(why),
        };
        let follow = || served.client.follow(&valset, &prefixes);
        let mut stream = match asked(follow, &mut heads, "the adopted core").await {
            Ok(stream) => stream,
            Err(error) => return error.into(),
        };
        while let Some(Ok(pushed)) = stream.next().await {
            let Some(height) = moved_at(&pushed) else {
                continue;
            };
            loop {
                heads.borrow_and_update();
                match taken(&served, &home, &valset, height).await {
                    Ok(true) => return Error::Outdated,
                    Ok(false) => break,
                    Err(why) => untaken(height, &why),
                }
                if heads.changed().await.is_err() {
                    return Error::Stopped;
                }
            }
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
    home: &std::path::Path,
    valset: &str,
    height: u64,
) -> Result<bool, String> {
    let (version, core) = adopted_last(&served.light, valset, height).await?;
    let held = adopted::taken(home, Role::Halo, version).map_err(said)?;
    let platform = adopted::platform();
    let due = adopted::due(
        core.as_ref(),
        Role::Halo,
        &platform,
        held,
        adopted::running(),
    );
    let blob = match due {
        Due::Take(blob) => blob,
        Due::Taken => return Ok(true),
        Due::Unreleased => {
            adopted::unnamed(home, Role::Halo, version).map_err(said)?;
            return Ok(false);
        }
        Due::Running => return Ok(false),
    };
    let body = body(served, blob).await?;
    adopted::take(home, Role::Halo, version, &blob, &body).map_err(said)?;
    Ok(true)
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
