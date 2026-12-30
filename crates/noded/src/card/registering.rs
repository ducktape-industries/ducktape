//! Hands each coordinator that is to find this network by its link the card of the computer it runs on,
//! over a stream that stays open: again as soon as the computers that run the network change, or
//! whether anyone may join. Has each it told once forget the network when the network chose so. A
//! computer does either only as one that caught up since the stream opened, since what it held before
//! may be a choice the network took back.
use abi::role::halo::Coordinators;
use commonware_cryptography::ed25519::PublicKey;
use finding::{Answer, Ask, Card, Genesis, Signed, Turned};
use futures::future::join_all;
use halo::{Asking, Halo, Seat, Unasked};
use light::{Header, SetDigest};
use tokio::sync::{mpsc, watch};

const TARGET: &str = "ducktape::card";

/// What a node tells of its network.
pub(crate) trait Tells: Send + Sync {
    /// None on a fork, of which nobody was told.
    fn genesis(&self) -> Option<Genesis>;

    /// None while this computer does not run the network.
    fn card(&self) -> Option<Card>;

    fn sign(&self, card: &Card) -> Signed;

    /// Whether the network's link leads here, once every coordinator that is to find it has said whether
    /// it took the card, or one took it.
    fn found(&self, by_its_link: bool);

    /// The changes since the set of computers of that digest, the earliest first and as many as go in
    /// one ask.
    fn steps_since(&self, set: SetDigest) -> impl Future<Output = Vec<Header>> + Send;

    /// Whether this computer applied a block past that height as a quorum of the network signed it.
    fn went_on(&self, past: u64) -> bool;

    /// The coordinators this computer told of the network that have not said they forgot it.
    fn told(&self) -> Coordinators;

    /// Keeps that this one is told, before it is. False where that could not be kept.
    fn tells(&self, introducer: &PublicKey) -> bool;

    fn forgotten_by(&self, introducer: &PublicKey);
}

/// Goes on until the node ends. `finds` holds the coordinators the network has find it, once the node
/// has read them. `tips` moves after each block, once the network's card says what the block changed.
pub(crate) async fn registering(
    network: &impl Tells,
    halo: &Halo,
    mut finds: watch::Receiver<Option<Coordinators>>,
    tips: watch::Receiver<u64>,
) {
    loop {
        let Ok(chosen) = finds.wait_for(Option::is_some).await.map(|it| it.clone()) else {
            return;
        };
        let introducers = seating::coordinator_seats(&chosen.unwrap_or_default());
        let (says, mut said) = mpsc::unbounded_channel();
        let told = introducers.iter().enumerate().map(|(nth, seat)| {
            let says = says.clone();
            let took = move |took| {
                let _ = says.send((nth, took));
            };
            known_to(&seat.key, network, halo, tips.clone(), took)
        });
        let withdrawn = no_longer(&network.told(), &introducers);
        let forget = withdrawn
            .iter()
            .map(|seat| unknown_to(&seat.key, network, halo, tips.clone()));
        let telling = async {
            futures::join!(join_all(told), join_all(forget));
            if introducers.is_empty() {
                std::future::pending::<()>().await;
            }
        };
        let mut telling = std::pin::pin!(telling);
        let mut took = vec![None; introducers.len()];
        loop {
            if let Some(by_its_link) = leads_here(&took) {
                network.found(by_its_link);
            }
            tokio::select! {
                () = &mut telling => return,
                moved = finds.changed() => match moved {
                    Ok(()) => break,
                    Err(_) => return,
                },
                Some((nth, by_it)) = said.recv() => took[nth] = Some(by_it),
            }
        }
    }
}

/// Those told of the network that are to find it no more.
fn no_longer(told: &Coordinators, introducers: &[Seat]) -> Vec<Seat> {
    let mut told = seating::coordinator_seats(told);
    told.retain(|told| introducers.iter().all(|seat| seat.key != told.key));
    told
}

/// Whether some introducer took the card, or none did and each has answered.
fn leads_here(took: &[Option<bool>]) -> Option<bool> {
    match took.contains(&Some(true)) {
        true => Some(true),
        false => took.iter().all(Option::is_some).then_some(false),
    }
}

/// Waits until this computer holds what the network says now.
async fn caught_up(network: &impl Tells, tips: &mut watch::Receiver<u64>) {
    let since = *tips.borrow_and_update();
    while !network.went_on(since) {
        if tips.changed().await.is_err() {
            return std::future::pending().await;
        }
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

/// Has one introducer forget the network, over one stream after another until it did.
async fn unknown_to(
    introducer: &PublicKey,
    network: &impl Tells,
    halo: &Halo,
    mut tips: watch::Receiver<u64>,
) {
    let mut links = halo.link_changes(introducer);
    loop {
        halo.linked(introducer).await;
        links.mark_unchanged();
        let Err(kept) = forgets(introducer, network, halo, &mut tips).await else {
            tracing::info!(
                target: TARGET,
                event = "network_forgotten",
                %introducer,
                "this introducer keeps nothing of this network"
            );
            return network.forgotten_by(introducer);
        };
        tracing::warn!(
            target: TARGET,
            event = "network_unforgotten",
            %introducer,
            reason = %kept,
            "this introducer is asked to forget this network again once the link to it changes"
        );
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
    tokio::select! {
        () = &mut ended => return Ok(()),
        () = caught_up(network, tips) => {}
    }
    let mut said = None;
    loop {
        tips.mark_unchanged();
        if let Some(card) = network.card() {
            let says = Some((card.seated.set(), card.anyone_joins));
            let is_news = said != says;
            if is_news {
                if !network.tells(introducer) {
                    took(false);
                    return Ok(());
                }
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

async fn forgets(
    introducer: &PublicKey,
    network: &impl Tells,
    halo: &Halo,
    tips: &mut watch::Receiver<u64>,
) -> Result<(), Unasked> {
    let Some(genesis) = network.genesis() else {
        return Ok(());
    };
    let mut asking = halo.asking(introducer).await?;
    caught_up(network, tips).await;
    let mut steps = Vec::new();
    loop {
        let forget = Ask::Forget {
            network: genesis,
            steps,
        };
        let held = match asking.ask(&forget).await? {
            Answer::Forgotten => return Ok(()),
            Answer::Behind { set } => set,
            Answer::Not(turned) => return Err(turned.into()),
            Answer::Registered | Answer::Found(_) | Answer::Carrying | Answer::Met(_) => {
                return Err(Unasked::Older);
            }
        };
        steps = network.steps_since(held).await;
        if steps.is_empty() {
            return Err(Turned::Unfollowed.into());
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
            Answer::Found(_) | Answer::Carrying | Answer::Forgotten | Answer::Met(_) => {
                return Err(Unasked::Older);
            }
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
