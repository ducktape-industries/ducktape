//! The frames this node has at hand, by the sha256 of all their bytes: each from the moment it arrives
//! until nothing holds it any more. A block a member sends as the list of its frames is put together
//! from them.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use bytes::Bytes;
use chain_frame::block::Digest;
use commonware_cryptography::{Hasher as _, Sha256};
use commonware_utils::sync::Mutex;
use tokio::sync::mpsc;

/// The sha256 of all of a frame's bytes, its signature too, which a frame's id leaves out.
pub(crate) type Name = Digest;

#[derive(Clone, Default)]
pub struct Arrived(Arc<Mutex<Table>>);

#[derive(Default)]
struct Table {
    held: HashMap<Name, Weak<Held>>,
    wanted: HashSet<Name>,
    told: Option<mpsc::UnboundedSender<(Name, Bytes)>>,
}

/// A frame somebody holds. Letting go of the last hold takes it out of the table.
struct Held {
    name: Name,
    frame: Bytes,
    arrived: Arrived,
}

struct Lent(Arc<Held>);

impl AsRef<[u8]> for Lent {
    fn as_ref(&self) -> &[u8] {
        &self.0.frame
    }
}

fn lent(held: Arc<Held>) -> Bytes {
    Bytes::from_owner(Lent(held))
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut table = self.arrived.0.lock();
        let gone = (table.held.get(&self.name)).is_some_and(|held| held.strong_count() == 0);
        if gone {
            table.held.remove(&self.name);
        }
    }
}

impl Arrived {
    /// Has `frame` found from now on, for as long as what this answers or a copy of it is held.
    pub fn keep(&self, frame: Bytes) -> Bytes {
        let name = Sha256::hash(&[&frame]);
        let mut table = self.0.lock();
        let known = table.held.get(&name).and_then(Weak::upgrade);
        if let Some(held) = known {
            drop(table);
            return lent(held);
        }
        let held = Arc::new(Held {
            name,
            frame,
            arrived: self.clone(),
        });
        table.held.insert(name, Arc::downgrade(&held));
        let teller = match table.wanted.remove(&name) {
            true => table.told.clone(),
            false => None,
        };
        drop(table);
        if let Some(teller) = teller {
            let _ = teller.send((name, lent(held.clone())));
        }
        lent(held)
    }

    /// The frame `name` names, or nothing where it is told of once it arrives.
    pub(crate) fn want(&self, name: Name) -> Option<Bytes> {
        let mut table = self.0.lock();
        let held = table.held.get(&name).and_then(Weak::upgrade);
        if held.is_none() {
            table.wanted.insert(name);
        }
        drop(table);
        held.map(lent)
    }

    pub(crate) fn want_no_more(&self, name: &Name) {
        self.0.lock().wanted.remove(name);
    }

    /// Where each wanted frame is told of as it arrives, from now on to nobody else.
    pub(crate) fn told(&self) -> mpsc::UnboundedReceiver<(Name, Bytes)> {
        let (teller, told) = mpsc::unbounded_channel();
        let mut table = self.0.lock();
        table.wanted.clear();
        table.told = Some(teller);
        told
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(frame: &[u8]) -> Name {
        Sha256::hash(&[frame])
    }

    fn finds(arrived: &Arrived, frame: &'static [u8]) -> bool {
        let found = arrived.want(name(frame));
        arrived.want_no_more(&name(frame));
        found.is_some_and(|found| found == frame)
    }

    #[test]
    fn a_frame_is_found_for_as_long_as_any_copy_or_part_of_it_is_held() {
        let arrived = Arrived::default();
        assert!(!finds(&arrived, b"signed"));
        let kept = arrived.keep(Bytes::from_static(b"signed"));
        let part = kept.slice(2..4);
        let again = arrived.keep(Bytes::copy_from_slice(b"signed"));
        assert_eq!(kept.as_ptr(), again.as_ptr(), "its bytes are held once");
        drop((kept, again));
        assert!(finds(&arrived, b"signed"));
        drop(part);
        assert!(!finds(&arrived, b"signed"));
        assert!(arrived.0.lock().held.is_empty());
    }

    #[test]
    fn a_frame_wanted_before_it_arrives_is_told_of_once() {
        let arrived = Arrived::default();
        let mut told = arrived.told();
        for frame in [b"wanted", b"spared"] {
            assert!(arrived.want(name(frame)).is_none());
        }
        arrived.want_no_more(&name(b"spared"));
        drop(arrived.keep(Bytes::from_static(b"spared")));
        drop(arrived.keep(Bytes::from_static(b"wanted")));
        let (named, frame) = told.try_recv().unwrap();
        assert_eq!((named, frame.as_ref()), (name(b"wanted"), &b"wanted"[..]));
        assert!(finds(&arrived, b"wanted"), "who was told of it holds it");
        drop(frame);
        drop(arrived.keep(Bytes::from_static(b"wanted")));
        assert!(told.try_recv().is_err());
    }
}
