//! What `halo coordinate` keeps in its workspace as an introducer: each network it knows in a file of
//! its own, what the links it carried took of the day, and the day somebody last went each way that
//! only an older build goes. Nothing of it names whoever came and registered nothing.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use borsh::{BorshDeserialize, BorshSerialize};
use finding::{Entry, Genesis, Registry, Signed, Taken};
use halo::introducer::{BYTES_A_LINK, today};
use halo::{Carries, Introducer, Old, Spent};
use node_home::Workspace;
use stored::Stored;

const MIB: u64 = 1 << 20;

pub fn carries(at_once: usize, mib_a_day: u64) -> Carries {
    Carries {
        at_once,
        bytes_each: BYTES_A_LINK,
        bytes_a_day: mib_a_day.saturating_mul(MIB),
    }
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Carried {
    day: u64,
    bytes: u64,
}

impl Stored for Carried {
    const RECORD: &'static str = "the bytes carried links took of a day";
}

/// What carried links took of the day the disk names, and all of today where that does not read.
fn spent(workspace: &Workspace) -> Spent {
    match workspace.carried::<Carried>() {
        Ok(Some(Carried { day, bytes })) => Spent { day, bytes },
        Ok(None) => Spent::default(),
        Err(error) => {
            tracing::error!(target: "ducktape::halo", event = "day_unread", %error, "what carried links took today does not read, so none is carried before midnight UTC");
            let (day, _) = today();
            Spent {
                day,
                bytes: u64::MAX,
            }
        }
    }
}

/// The networks on the disk, less those nobody of came for too long.
fn registry(workspace: &Workspace, keeps: usize) -> Result<Registry, node_home::Error> {
    workspace.forget_unasked()?;
    let mut registry = Registry::restored(workspace.remembered::<Entry>()?, keeps);
    let (day, _) = today();
    kept(workspace, &registry.dawns(day))?;
    Ok(registry)
}

/// `keeps` is how many networks that registered themselves it keeps.
pub(crate) fn introducer(
    workspace: &Workspace,
    carries: Carries,
    keeps: usize,
) -> Result<Introducer, node_home::Error> {
    let registry = registry(workspace, keeps)?;
    let (keeps, spends, counts) = (workspace.clone(), workspace.clone(), workspace.clone());
    let gone = Mutex::<BTreeMap<&str, u64>>::default();
    Ok(Introducer {
        registry,
        carries,
        keep: Box::new(move |taken| kept(&keeps, taken).map_err(std::io::Error::other)),
        spent: spent(workspace),
        keep_spent: Box::new(move |Spent { day, bytes }| {
            let kept = spends.keep_carried(&Carried { day, bytes });
            kept.map_err(std::io::Error::other)
        }),
        older: Box::new(move |old| {
            let (way, (day, _)) = (way(old), today());
            let mut gone = gone.lock().unwrap_or_else(PoisonError::into_inner);
            if gone.insert(way, day) == Some(day) {
                return;
            }
            if let Err(error) = counts.went_older_way(way) {
                tracing::warn!(target: "ducktape::halo", event = "older_way_unkept", way, %error, "the day an older build's way was last gone could not be written");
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
    let mut registry = registry(workspace, usize::MAX).map_err(|error| error.to_string())?;
    let entered = registry.enter(card.founding.genesis(), card.seated);
    let mut taken = entered.map_err(|unentered| unentered.to_string())?;
    kept(workspace, &taken).map_err(|error| error.to_string())?;
    let entry = taken.keep.pop();
    entry.ok_or_else(|| "the network was not entered".to_owned())
}

pub(crate) fn kept(workspace: &Workspace, taken: &Taken) -> Result<(), node_home::Error> {
    for network in &taken.keep {
        workspace.remember(&name(network.genesis()), network)?;
    }
    for gone in &taken.drop {
        workspace.forget(&name(gone))?;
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

#[cfg(test)]
mod tests;
