//! Whom this node keeps a link to as coordinators: those the network lists, and any other it told of
//! the network until that one forgot it. Whoever learns either says it here alone, where it is written
//! and the links follow both, one change after another.
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::role::halo::{Coordinator, Coordinators};
use commonware_cryptography::ed25519::PublicKey;
use halo::Seat;
use tokio::sync::watch;

use crate::Workspace;

const TARGET: &str = "ducktape::card";

pub(crate) struct Introducers {
    workspace: Workspace,
    links: Box<dyn Fn(Vec<Seat>) + Send + Sync>,
    listed: watch::Sender<Coordinators>,
    /// Held while either changes, until the links follow.
    told: Mutex<Coordinators>,
}

impl Introducers {
    /// Both as the workspace has them from the node's last run.
    pub(crate) fn kept(
        workspace: Workspace,
        links: impl Fn(Vec<Seat>) + Send + Sync + 'static,
    ) -> Introducers {
        let told = workspace.told_coordinators().unwrap_or_else(|error| {
            tracing::error!(
                target: TARGET,
                event = "told_unread",
                %error,
                "which coordinators this node told of its network does not read, so it can have none of them forget it"
            );
            Coordinators::default()
        });
        Introducers {
            links: Box::new(links),
            listed: watch::Sender::new(crate::run::listed_before(&workspace)),
            told: Mutex::new(told),
            workspace,
        }
    }

    pub(crate) fn listed(&self) -> watch::Receiver<Coordinators> {
        self.listed.subscribe()
    }

    /// The network lists these now. Refused where only the workspace could not keep it.
    pub(crate) fn lists(&self, listed: Coordinators) -> Result<(), node_home::Error> {
        let told = self.held();
        let kept = self.workspace.write_listed_coordinators(&listed);
        self.listed.send_if_modified(|held| {
            let moved = *held != listed;
            *held = listed;
            moved
        });
        self.links_follow(&told);
        kept
    }

    /// The coordinators this node told of its network that have not said they forgot it.
    pub(crate) fn told(&self) -> Coordinators {
        self.held().clone()
    }

    /// Keeps that this one is told, before it is. False where that could not be kept, or the network
    /// lists it no more.
    pub(crate) fn tells(&self, introducer: &PublicKey) -> bool {
        let mut told = self.held();
        let listed = self.listed.borrow().clone();
        let listed = listed
            .list
            .into_iter()
            .find(|listed| is(listed, introducer));
        let Some(listed) = listed else {
            return false;
        };
        let is_kept = told.list.contains(&listed);
        if is_kept {
            return true;
        }
        let mut now = told.clone();
        now.list.retain(|told| !is(told, introducer));
        now.list.push(listed);
        let kept = self.keeps(&now);
        if kept {
            *told = now;
        }
        kept
    }

    pub(crate) fn forgotten_by(&self, introducer: &PublicKey) {
        let mut told = self.held();
        told.list.retain(|told| !is(told, introducer));
        self.keeps(&told);
        self.links_follow(&told);
    }

    fn held(&self) -> MutexGuard<'_, Coordinators> {
        self.told.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keeps(&self, told: &Coordinators) -> bool {
        let kept = self.workspace.write_told_coordinators(told);
        if let Err(error) = &kept {
            tracing::error!(
                target: TARGET,
                event = "told_unkept",
                %error,
                "which coordinators this node told of its network could not be written, so no other is told"
            );
        }
        kept.is_ok()
    }

    fn links_follow(&self, told: &Coordinators) {
        let mut seats = seating::coordinator_seats(&self.listed.borrow());
        let mut told = seating::coordinator_seats(told);
        told.retain(|told| seats.iter().all(|seat| seat.key != told.key));
        seats.extend(told);
        (self.links)(seats);
    }
}

fn is(coordinator: &Coordinator, introducer: &PublicKey) -> bool {
    let key: &[u8] = introducer.as_ref();
    coordinator.key == key
}

#[cfg(test)]
mod tests;
