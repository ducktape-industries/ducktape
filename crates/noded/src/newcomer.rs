//! How a computer that is new to a network comes to its state. The network seats it as the next epoch
//! begins. Until then it takes the state as it stands and compiles the programs' code, and from the seat
//! on it takes what changed since, for a source keeps the blobs it releases for a seated node alone.
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::time::Duration;

use abi::reason;
use abi::role::halo::Coordinators;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::{FutureExt as _, StreamExt as _};
use halo_node::Kept;
use node_client::HoldSource;
use statesync::{Exchange, Failure, Fault as _, Joined, Place, Request, Response};

use crate::exchange::Synced;
use crate::{Client, Context, Descriptor, Error, Result, Workspace};

/// What a source says of the seat of the computer that asks: the height of a state of the source's
/// that seats it for the next block.
pub(crate) trait Seats {
    fn seat(&self) -> impl Future<Output = Result<Option<u64>>> + Send;

    /// Waits until there is one.
    fn seated(&self) -> impl Future<Output = Result<u64>> + Send;
}

impl Seats for Synced {
    async fn seat(&self) -> Result<Option<u64>> {
        seat(self.client(), self.key().public_key().as_ref()).await
    }

    async fn seated(&self) -> Result<u64> {
        seated(self.client(), self.key().public_key().as_ref()).await
    }
}

async fn seat(source: &Client, key: &[u8]) -> Result<Option<u64>> {
    let network = source.network().await?;
    let is_seated = network.members.iter().any(|row| row.key == key);
    Ok(is_seated.then_some(network.height))
}

pub(crate) async fn seated(source: &Client, key: &[u8]) -> Result<u64> {
    let mut heads = source.heads().await?;
    loop {
        if let Some(height) = seat(source, key).await? {
            return Ok(height);
        }
        let head = heads.next().await;
        head.unwrap_or(Err(node_client::Error::Closed))?;
    }
}

/// Asks a source again a block later for as long as it does not answer.
pub(crate) async fn until_answered<E: Context, T, F>(
    context: &E,
    pause: Duration,
    ask: impl Fn() -> F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let mut attempts: u64 = 0;
    loop {
        let error = match ask().await {
            Ok(answer) => return Ok(answer),
            Err(error) => error,
        };
        let Failure::Transient(reason) = error.failure() else {
            return Err(error);
        };
        attempts += 1;
        let worth_a_line = attempts == 1 || attempts.is_multiple_of(statesync::ATTEMPTS_PER_LINE);
        if worth_a_line {
            tracing::warn!(
                target: "ducktape::node",
                event = "enroll_unanswered",
                reason,
                attempts,
                "the source did not answer the enrollment or whether the seat came; it is asked again"
            );
        }
        context.sleep(pause).await;
    }
}

pub(crate) async fn joined<E: Context, X, P: Place>(
    context: E,
    workspace: &Workspace,
    descriptor: &Descriptor,
    key: &PrivateKey,
    source: X,
    place: impl Fn() -> P + Send,
) -> Result<Joined<E>>
where
    X: Exchange<Error = Error> + HoldSource + Seats,
{
    let pause = Duration::from_millis(descriptor.block_time_ms);
    let goes_ahead = until_answered(&context, pause, || goes_ahead(&source)).await?;
    let ahead = match goes_ahead {
        true => {
            let (context, source) = (context.child("ahead"), source.clone());
            let ahead = adopted(context, workspace, descriptor, source, place()).await?;
            tracing::info!(
                target: "ducktape::sync",
                event = "join_ahead_of_its_seat",
                height = ahead.node.tip()?.height,
                "the node has the state and its programs' code before its seat; it takes what changed since once the network seats it"
            );
            Some(ahead)
        }
        false => None,
    };
    let seat = until_answered(&context, pause, || source.seated()).await?;
    let network = descriptor.id();
    crate::retain::joining(source, key, &network, |source| async move {
        match ahead {
            Some(ahead) => caught_up(context, descriptor, ahead, seat, source).await,
            None => adopted(context, workspace, descriptor, source, place()).await,
        }
    })
    .await
}

/// Whether there is a seat to wait for, and a state to take until it comes: a network that answers its
/// own alone may count a computer as one of them only from its seat on.
async fn goes_ahead(source: &(impl Exchange<Error = Error> + Seats)) -> Result<bool> {
    let is_seated = source.seat().await?.is_some();
    if is_seated {
        return Ok(false);
    }
    let head = source.exchange(Request::Head).await?;
    let is_kept_from_it = matches!(
        head,
        Response::Refused(refusal) if refusal.reason == reason::UNAUTHORIZED
    );
    Ok(!is_kept_from_it)
}

pub(crate) async fn adopted<E: Context>(
    context: E,
    workspace: &Workspace,
    descriptor: &Descriptor,
    source: impl Exchange,
    place: impl Place,
) -> Result<Joined<E>> {
    crate::home::clear_unfounded(workspace, &[node_home::RUNTIME, host::BLOBS_DIR])?;
    let joining = statesync::join_with(
        context.child("join"),
        &descriptor.network,
        workspace.dir(),
        descriptor.id(),
        Duration::from_millis(descriptor.block_time_ms),
        source,
        place,
    )
    .boxed();
    Ok(joining.await?)
}

/// Takes what changed between the state taken ahead and one that holds the seat.
async fn caught_up<E: Context>(
    context: E,
    descriptor: &Descriptor,
    mut ahead: Joined<E>,
    seat: u64,
    source: impl Exchange,
) -> Result<Joined<E>> {
    let pause = Duration::from_millis(descriptor.block_time_ms);
    let before_the_seat = seat.saturating_sub(1);
    let seated = statesync::ahead(
        context.child("seat"),
        pause,
        source.clone(),
        before_the_seat,
    );
    let seated = seated.boxed().await?;
    let recovery = ahead.node.recovery().clone();
    let ran: BTreeSet<_> = ahead.node.host().programs()?.into_values().collect();
    let (parts, adoption) = ahead.node.release().await?;
    drop(ahead);
    let joining = statesync::readopt(
        context.child("seated"),
        &descriptor.network,
        parts,
        adoption,
        descriptor.id(),
        pause,
        source,
        seated,
        recovery,
    )
    .boxed();
    let joined = joining.await?;
    let now = joined.node.now();
    joined.node.host().mark_unnamed(&ran, now).await?;
    Ok(joined)
}

/// Marks the workspace as one that joined, which every later start opens.
pub(crate) fn marked<E: Context>(
    workspace: &Workspace,
    descriptor: &Descriptor,
    kept: &Kept,
    listed: &Coordinators,
    joined: &Joined<E>,
) -> Result<()> {
    workspace.forget_founding()?;
    workspace.write_listed_coordinators(listed)?;
    workspace.write_source(&kept.to_string())?;
    Ok(workspace.mark_founded(descriptor, Some(&joined.anchor))?)
}
