//! What `halo coordinate` keeps in its workspace as an introducer: each network it knows in a file of
//! its own, and which key last went each way that only an older build goes, written once a day at most.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use finding::{Entry, Genesis, Registry, Signed, Taken};
use halo::introducer::BYTES_A_LINK;
use halo::{Carries, Introducer, Old};
use node_home::Workspace;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn carries(at_once: usize) -> Carries {
    Carries {
        at_once,
        bytes_each: BYTES_A_LINK,
    }
}

/// `keeps` is how many networks that registered themselves it keeps.
pub(crate) fn introducer(
    workspace: &Workspace,
    carries: Carries,
    keeps: usize,
) -> Result<Introducer, node_home::Error> {
    let registry = Registry::restored(workspace.introduced::<Entry>()?, keeps);
    let (keeps, counts) = (workspace.clone(), workspace.clone());
    let gone = Mutex::<BTreeMap<&str, u64>>::default();
    Ok(Introducer {
        registry,
        carries,
        keep: Box::new(move |taken| kept(&keeps, taken).map_err(std::io::Error::other)),
        older: Box::new(move |old, key| {
            let (way, today) = (way(old), today());
            let mut gone = gone.lock().unwrap_or_else(PoisonError::into_inner);
            if gone.insert(way, today) == Some(today) {
                return;
            }
            if let Err(error) = counts.went_older_way(way, &abi::hex(key.as_ref())) {
                tracing::warn!(target: "ducktape::halo", event = "older_way_unkept", way, %error, "which key went an older build's way could not be written");
            }
        }),
    })
}

/// Enters the network of a card one of its computers signed, on the operator's word that the
/// computers the card names run it.
pub fn enter(workspace: &Workspace, card: &str) -> Result<Entry, String> {
    let read = hex::decode(card.trim()).ok();
    let signed = read.and_then(|bytes| abi::decode::<Signed>(&bytes).ok());
    let signed = signed.ok_or("the card is not the text a node of the network gives of it")?;
    let card = signed.read().map_err(|unfit| unfit.to_string())?;
    let known = workspace
        .introduced::<Entry>()
        .map_err(|error| error.to_string())?;
    let mut registry = Registry::restored(known, usize::MAX);
    let entered = registry.enter(card.founding.genesis(), card.seated);
    let taken = entered.map_err(|unentered| unentered.to_string())?;
    kept(workspace, &taken).map_err(|error| error.to_string())?;
    taken
        .keep
        .ok_or_else(|| "the network was not entered".to_owned())
}

fn kept(workspace: &Workspace, taken: &Taken) -> Result<(), node_home::Error> {
    if let Some(network) = &taken.keep {
        workspace.keep_introduced(&name(network.genesis()), network)?;
    }
    for gone in &taken.drop {
        workspace.drop_introduced(&name(gone))?;
    }
    Ok(())
}

fn name(genesis: &Genesis) -> String {
    abi::hex(genesis)
}

fn way(old: Old) -> &'static str {
    match old {
        Old::Links => "links",
        Old::Proves => "proves",
    }
}

fn today() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs() / DAY.as_secs()
}

#[cfg(test)]
mod tests;
