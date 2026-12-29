//! Hands each coordinator a network lists the card of the computer it runs on, over a stream that
//! stays open: again as soon as the computers that run the network change, or whether anyone may join.
use abi::role::halo::Coordinators;
use commonware_cryptography::ed25519::PublicKey;
use finding::{Answer, Ask, Card, Signed, Turned};
use halo::{Asking, Halo, Unasked};
use light::{Header, SetDigest};
use tokio::sync::{mpsc, watch};

const TARGET: &str = "ducktape::card";

/// What a node tells of its network.
pub(crate) trait Tells: Send + Sync {
    /// None while this computer does not run the network.
    fn card(&self) -> Option<Card>;

    fn sign(&self, card: &Card) -> Signed;

    /// Whether the network's link leads here, once every coordinator it lists has said whether it took
    /// the card, or one took it.
    fn found(&self, by_its_link: bool);

    /// The changes since the set of computers of that digest, the earliest first and as many as go in
    /// one ask.
    fn steps_since(&self, set: SetDigest) -> impl Future<Output = Vec<Header>> + Send;
}

/// Goes on until the node ends. `tips` moves after each block, once the network's card says what the
/// block changed.
pub(crate) async fn registering(
    network: &impl Tells,
    halo: &Halo,
    mut coordinators: watch::Receiver<Coordinators>,
    tips: watch::Receiver<u64>,
) {
    loop {
        let introducers = seating::coordinator_seats(&coordinators.borrow_and_update());
        let (says, mut said) = mpsc::unbounded_channel();
        let told = introducers.iter().enumerate().map(|(nth, seat)| {
            let says = says.clone();
            let took = move |took| {
                let _ = says.send((nth, took));
            };
            known_to(&seat.key, network, halo, tips.clone(), took)
        });
        let mut told = std::pin::pin!(futures::future::join_all(told));
        let mut took = vec![None; introducers.len()];
        loop {
            if let Some(by_its_link) = leads_here(&took) {
                network.found(by_its_link);
            }
            tokio::select! {
                _ = &mut told, if !introducers.is_empty() => return,
                moved = coordinators.changed() => match moved {
                    Ok(()) => break,
                    Err(_) => return,
                },
                Some((nth, by_it)) = said.recv() => took[nth] = Some(by_it),
            }
        }
    }
}

/// Whether some introducer took the card, or none did and each has answered.
fn leads_here(took: &[Option<bool>]) -> Option<bool> {
    match took.contains(&Some(true)) {
        true => Some(true),
        false => took.iter().all(Option::is_some).then_some(false),
    }
}

/// Tells one introducer over one stream after another: over a new one once its link has changed.
async fn known_to(
    introducer: &PublicKey,
    network: &impl Tells,
    halo: &Halo,
    mut tips: watch::Receiver<u64>,
    took: impl Fn(bool),
) {
    let mut links = halo.link_changes(introducer);
    loop {
        halo.linked(introducer).await;
        links.mark_unchanged();
        if let Err(untold) = told(introducer, network, halo, &mut tips, &took).await {
            let is_older = matches!(untold, Unasked::Older);
            if is_older {
                took(false);
            }
            tracing::info!(
                target: TARGET,
                event = "introducer_untold",
                %introducer,
                reason = %untold,
                "nobody finds this network by its link through this introducer until the link to it changes"
            );
        }
        if links.changed().await.is_err() {
            return;
        }
    }
}

/// Returns as the stream ends, and the card stands no more.
async fn told(
    introducer: &PublicKey,
    network: &impl Tells,
    halo: &Halo,
    tips: &mut watch::Receiver<u64>,
    took: &impl Fn(bool),
) -> Result<(), Unasked> {
    let mut asking = halo.asking(introducer).await?;
    let mut ended = std::pin::pin!(asking.ended());
    let mut said = None;
    loop {
        tips.mark_unchanged();
        if let Some(card) = network.card() {
            let says = Some((card.seated.set(), card.anyone_joins));
            let is_news = said != says;
            if is_news {
                let registered = registered(network, &mut asking, &card).await?;
                took(registered.is_ok());
                heard(introducer, registered);
                said = says;
            }
        }
        tokio::select! {
            () = &mut ended => return Ok(()),
            moved = tips.changed() => if moved.is_err() { return Ok(()) },
        }
    }
}

/// Registers the card, bringing the introducer from the set of computers it holds to the card's.
async fn registered(
    network: &impl Tells,
    asking: &mut Asking,
    card: &Card,
) -> Result<Result<(), Turned>, Unasked> {
    let signed = network.sign(card);
    let mut steps = Vec::new();
    loop {
        let register = Ask::Register {
            card: signed.clone(),
            steps,
        };
        let held = match asking.ask(&register).await? {
            Answer::Registered => return Ok(Ok(())),
            Answer::Behind { set } => set,
            Answer::Not(turned) => return Ok(Err(turned)),
            Answer::Found(_) | Answer::Carrying => return Err(Unasked::Older),
        };
        steps = network.steps_since(held).await;
        if steps.is_empty() {
            return Ok(Err(Turned::Unfollowed));
        }
    }
}

fn heard(introducer: &PublicKey, registered: Result<(), Turned>) {
    match registered {
        Ok(()) => tracing::info!(
            target: TARGET,
            event = "network_registered",
            %introducer,
            "whoever holds this network's link finds it through this introducer"
        ),
        Err(turned) => tracing::warn!(
            target: TARGET,
            event = "network_unregistered",
            %introducer,
            reason = %turned,
            "this introducer does not take this computer's card of the network"
        ),
    }
}

#[cfg(test)]
mod tests;
