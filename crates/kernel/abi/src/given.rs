//! What a computer's owner gave one program placed there, as the halo role's program keeps it, and
//! whether what the program asks lies within it.
use std::net::SocketAddr;
use std::path::{Component, Path};

use crate::open::Open;
use crate::role::halo::{Capability, Opened, PlacementId};
use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

/// A program's `Given` on one computer, with the slot it was given for: once another stands there, it is no
/// word of the owner's any more.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct GivenTo {
    pub slot: PlacementId,
    pub given: Open<Given>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Given {
    pub powers: Vec<Capability>,
    /// The other programs it may write to as this computer. Itself it always may.
    pub targets: Vec<String>,
    /// What its commands may open beside the program's folder and the system's.
    pub folders: Vec<Opened>,
    pub servers: Open<Servers>,
}

/// Servers that listen on this computer's loopback.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Servers {
    /// Each by its IP address and port, like `127.0.0.1:8080`.
    These(Vec<String>),
    Every,
}

impl Default for Servers {
    fn default() -> Servers {
        Servers::These(Vec::new())
    }
}

impl Given {
    /// The most bytes of it the halo role's program keeps.
    pub const BYTES: usize = 1 << 16;

    pub fn has(&self, power: Capability) -> bool {
        self.powers.contains(&power)
    }

    pub fn reaches(&self, own: &str, target: &str) -> bool {
        target == own || self.targets.iter().any(|named| named == target)
    }

    /// Whether one of its folders holds all that `asked` opens, by the paths as they are written: whoever opens
    /// one follows its links first.
    pub fn opens(&self, asked: &Opened) -> bool {
        self.folders.iter().any(|folder| folder.holds(asked))
    }

    /// Whether it may call `server`. A kind of `Servers` this build has no name for gives it none.
    pub fn calls(&self, server: SocketAddr) -> bool {
        self.servers
            .read()
            .is_some_and(|servers| servers.hold(server))
    }
}

impl Opened {
    /// Whether what `asked` opens lies in this folder, a path from the root: one that is none holds nothing.
    pub fn holds(&self, asked: &Opened) -> bool {
        let is_written = |path: &str| {
            let mut parts = Path::new(path).components();
            !parts.any(|part| part == Component::ParentDir)
        };
        let may_write = self.writable || !asked.writable;
        let is_whole = Path::new(&self.path).has_root();
        let lies_within = Path::new(&asked.path).starts_with(&self.path);
        is_whole && may_write && lies_within && is_written(&asked.path)
    }
}

impl Servers {
    pub fn hold(&self, server: SocketAddr) -> bool {
        match self {
            Servers::Every => true,
            Servers::These(named) => named.iter().any(|named| named.parse() == Ok(server)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(path: &str, writable: bool) -> Opened {
        Opened {
            path: path.into(),
            writable,
        }
    }

    #[test]
    fn a_program_opens_what_lies_in_a_folder_it_was_given_and_nothing_beside_it() {
        let given = Given {
            folders: vec![opened("/srv/films", false), opened("/srv/out", true)],
            ..Given::default()
        };
        for within in [
            opened("/srv/films", false),
            opened("/srv/films/r1/chat", false),
            opened("/srv/out/r1", false),
            opened("/srv/out/r1", true),
        ] {
            assert!(given.opens(&within), "{within:?}");
        }
        for beyond in [
            opened("/srv/films", true),
            opened("/srv/films-of-ada", false),
            opened("/srv", false),
            opened("/", false),
            opened("/srv/films/../keys", false),
            opened("srv/films", false),
        ] {
            assert!(!given.opens(&beyond), "{beyond:?}");
        }
        for unnamed in ["", "srv", "./srv"] {
            let given = opened(unnamed, true);
            assert!(!given.holds(&opened("/srv/films", false)), "{unnamed:?}");
            assert!(!given.holds(&opened(unnamed, false)), "{unnamed:?}");
        }
        let whole = Given {
            folders: vec![opened("/", false)],
            ..Given::default()
        };
        assert!(whole.opens(&opened("/home/ada", false)));
        assert!(!whole.opens(&opened("/home/ada", true)));
    }

    #[test]
    fn a_program_calls_the_servers_its_owner_named_and_no_other() {
        let calls = |servers: Servers, server: &str| {
            let given = Given {
                servers: Open::of(&servers),
                ..Given::default()
            };
            given.calls(server.parse().unwrap())
        };
        let model = || Servers::These(vec!["127.0.0.1:8080".into(), "[::1]:9000".into()]);
        assert!(calls(model(), "127.0.0.1:8080"));
        assert!(calls(model(), "[0:0:0:0:0:0:0:1]:9000"));
        for other in ["127.0.0.1:5432", "127.0.0.2:8080", "[::1]:8080"] {
            assert!(!calls(model(), other), "{other}");
            assert!(calls(Servers::Every, other), "{other}");
            assert!(!calls(Servers::default(), other), "{other}");
        }
    }

    #[test]
    fn a_kind_of_servers_a_later_build_named_gives_none_and_takes_nothing_else_away() {
        let given = Given {
            powers: vec![Capability::Loopback, Capability::of_byte(200)],
            targets: vec!["o/bell".into()],
            folders: Vec::new(),
            servers: Open::carried(vec![9, 1]),
        };
        let read: Given = crate::decode(&crate::encode(&given)).unwrap();
        assert_eq!(read, given);
        assert!(!read.calls("127.0.0.1:8080".parse().unwrap()));
        assert!(read.has(Capability::Loopback) && read.reaches("o/till", "o/bell"));
        assert!(read.reaches("o/till", "o/till") && !read.reaches("o/till", "blobs"));
    }
}
