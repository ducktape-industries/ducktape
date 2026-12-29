//! The halo's peer book: every relay it has known, kept on disk and only ever added to, so no
//! chain row and no restart takes away a relay it could reach, with the last lanes table read,
//! the network's coordinators and, where it needs one to find its network by, the member it joined
//! through.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use halo::{Lane, Seat};
use serde::{Deserialize, Serialize};

use crate::mesh::TARGET;
use lanes::KeptLanes;

mod lanes;

pub(crate) const FILE: &str = node_home::names::HALO_PEERS;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Peer {
    key: String,
    halo: Option<String>,
    https: Option<String>,
    validator: bool,
    served_ms: u64,
    on_this_host: Option<String>,
    /// Where it was last known to be, on a network that lists no coordinator to say so.
    #[serde(default)]
    at: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    peers: Vec<Peer>,
    lanes: Option<String>,
    #[serde(default)]
    coordinators: Vec<Coordinator>,
    #[serde(default)]
    entry: Option<Entered>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Coordinator {
    key: String,
    at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entered {
    key: String,
    proof: Option<String>,
}

/// The member the halo joined through, and what lets this halo's key in there: an account's word, or
/// what an access text's invite gave it.
pub(crate) struct Entry {
    pub(crate) key: PublicKey,
    pub(crate) proof: Option<Vec<u8>>,
}

pub(crate) struct Book {
    path: PathBuf,
    kept: Kept,
}

fn read_kept(path: &Path) -> Kept {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Kept::default(),
        Err(error) => {
            tracing::warn!(target: TARGET, event = "egress_book_unread", reason = "unreadable", %error, "the halo node could not read its peer book; it starts from the Join seed");
            return Kept::default();
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(kept) => kept,
        Err(error) => {
            tracing::warn!(target: TARGET, event = "egress_book_unread", reason = "undecodable", %error, "the halo node could not decode its peer book; it starts from the Join seed");
            Kept::default()
        }
    }
}

fn key_of(hex: &str) -> Option<PublicKey> {
    let bytes = hex::decode(hex).ok()?;
    PublicKey::decode(Copying(bytes.as_slice())).ok()
}

fn listed(coordinators: &[Seat]) -> Vec<Coordinator> {
    coordinators
        .iter()
        .filter_map(|seat| {
            Some(Coordinator {
                key: hex::encode(seat.key.as_ref()),
                at: seat.halo.clone()?,
            })
        })
        .collect()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl Book {
    pub(crate) fn open(dir: &Path) -> Book {
        let path = dir.join(FILE);
        let kept = read_kept(&path);
        Book { path, kept }
    }

    pub(crate) fn add(&mut self, seats: impl IntoIterator<Item = Seat>) {
        let mut moved = false;
        for seat in seats {
            moved |= self.add_one(seat);
        }
        if moved {
            self.save();
        }
    }

    fn add_one(&mut self, seat: Seat) -> bool {
        let key = hex::encode(seat.key.as_ref());
        let known = self.kept.peers.iter().position(|peer| peer.key == key);
        let at = known.unwrap_or_else(|| {
            self.kept.peers.push(Peer {
                key,
                ..Peer::default()
            });
            self.kept.peers.len() - 1
        });
        let peer = &mut self.kept.peers[at];
        let before = peer.clone();
        if seat.halo.is_some() {
            peer.halo = seat.halo;
        }
        if seat.https.is_some() {
            peer.https = seat.https;
        }
        peer.validator = seat.validator;
        let halo_moved = before.halo.is_some() && peer.halo != before.halo;
        let https_moved = before.https.is_some() && peer.https != before.https;
        let the_member_moved = halo_moved || https_moved;
        if the_member_moved {
            peer.on_this_host = None;
        }
        known.is_none() || *peer != before
    }

    pub(crate) fn entered(&mut self, entry: &Entry, coordinators: &[Seat]) {
        self.kept.entry = Some(Entered {
            key: hex::encode(entry.key.as_ref()),
            proof: entry.proof.as_ref().map(hex::encode),
        });
        self.kept.coordinators = listed(coordinators);
        self.add_one(Seat {
            key: entry.key.clone(),
            halo: None,
            https: None,
            validator: false,
        });
        self.save();
    }

    pub(crate) fn entry(&self) -> Option<Entry> {
        let entered = self.kept.entry.as_ref()?;
        let proof = entered.proof.as_ref();
        Some(Entry {
            key: key_of(&entered.key)?,
            proof: proof.and_then(|proof| hex::decode(proof).ok()),
        })
    }

    pub(crate) fn keep_coordinators(&mut self, coordinators: &[Seat]) {
        let coordinators = listed(coordinators);
        let moved = self.kept.coordinators != coordinators;
        if moved {
            self.kept.coordinators = coordinators;
            self.save();
        }
    }

    pub(crate) fn coordinators(&self) -> Vec<Seat> {
        (self.kept.coordinators.iter())
            .filter_map(|coordinator| {
                Some(Seat {
                    key: key_of(&coordinator.key)?,
                    halo: Some(coordinator.at.clone()),
                    https: None,
                    validator: false,
                })
            })
            .collect()
    }

    /// Keeps that `key` is at the addresses `at`, in place of those kept of it before.
    pub(crate) fn keep_at(&mut self, key: &PublicKey, at: Vec<String>) {
        let is_known = self.peer_mut(key).is_some();
        if !is_known {
            self.kept.peers.push(Peer {
                key: hex::encode(key.as_ref()),
                ..Peer::default()
            });
        }
        let peer = self.peer_mut(key);
        if let Some(peer) = peer.filter(|peer| peer.at != at) {
            peer.at = at;
            self.save();
        }
    }

    /// Forgets where each member was, and answers which ones.
    pub(crate) fn forget_at(&mut self) -> Vec<PublicKey> {
        let kept: Vec<PublicKey> = self.kept_at().into_iter().map(|(key, _)| key).collect();
        for key in &kept {
            self.keep_at(key, Vec::new());
        }
        kept
    }

    /// Each member that is kept at addresses, and those.
    pub(crate) fn kept_at(&self) -> Vec<(PublicKey, Vec<String>)> {
        let peers = self.kept.peers.iter().filter(|peer| !peer.at.is_empty());
        peers
            .filter_map(|peer| Some((key_of(&peer.key)?, peer.at.clone())))
            .collect()
    }

    pub(crate) fn seats(&self) -> Vec<Seat> {
        self.kept
            .peers
            .iter()
            .filter_map(|peer| {
                Some(Seat {
                    key: key_of(&peer.key)?,
                    halo: peer.halo.clone(),
                    https: peer.https.clone(),
                    validator: peer.validator,
                })
            })
            .collect()
    }

    pub(crate) fn known_of(&self, seats: &[Seat]) -> Vec<Seat> {
        let mut known = self.seats();
        known.retain(|peer| seats.iter().any(|seat| seat.key == peer.key));
        known
    }

    pub(crate) fn answered_on_this_host(&mut self, key: &PublicKey, at: &str) {
        let key = hex::encode(key.as_ref());
        let Some(peer) = self.kept.peers.iter_mut().find(|peer| peer.key == key) else {
            return;
        };
        let moved = peer.on_this_host.as_deref() != Some(at);
        if moved {
            peer.on_this_host = Some(at.to_owned());
            self.save();
        }
    }

    pub(crate) fn on_this_host(&self) -> HashMap<PublicKey, String> {
        (self.kept.peers.iter())
            .filter_map(|peer| Some((key_of(&peer.key)?, peer.on_this_host.clone()?)))
            .collect()
    }

    pub(crate) fn by_last_served(&self) -> Vec<PublicKey> {
        let mut peers: Vec<&Peer> = self.kept.peers.iter().collect();
        peers.sort_by_key(|peer| std::cmp::Reverse(peer.served_ms));
        peers
            .into_iter()
            .filter_map(|peer| key_of(&peer.key))
            .collect()
    }

    fn peer_mut(&mut self, key: &PublicKey) -> Option<&mut Peer> {
        let key = hex::encode(key.as_ref());
        self.kept.peers.iter_mut().find(|peer| peer.key == key)
    }

    pub(crate) fn served(&mut self, key: &PublicKey) {
        let is_the_first = self.by_last_served().first() == Some(key);
        let Some(peer) = self.peer_mut(key) else {
            return;
        };
        let already_the_last = is_the_first && peer.served_ms > 0;
        if already_the_last {
            return;
        }
        peer.served_ms = now_ms();
        self.save();
    }

    pub(crate) fn keep_lanes(&mut self, lanes: &[Lane]) {
        let encoded = hex::encode(stored::encode(&KeptLanes::from(lanes)));
        if self.kept.lanes.as_deref() == Some(encoded.as_str()) {
            return;
        }
        self.kept.lanes = Some(encoded);
        self.save();
    }

    pub(crate) fn lanes(&self) -> Option<Vec<Lane>> {
        let bytes = hex::decode(self.kept.lanes.as_deref()?).ok()?;
        stored::decode::<KeptLanes>(&bytes).ok().map(Vec::from)
    }

    fn save(&self) {
        let saved = serde_json::to_vec_pretty(&self.kept)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                let written = self.path.with_extension("json.next");
                std::fs::write(&written, bytes)?;
                std::fs::rename(&written, &self.path)
            });
        if let Err(error) = saved {
            tracing::warn!(target: TARGET, event = "egress_book_unsaved", reason = "unwritable", %error, "the halo node could not save its peer book; it keeps serving from memory");
        }
    }
}

#[cfg(test)]
mod tests;
