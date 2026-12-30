//! What git's helper (`git-remote-duck`) says to forge and hears back, in the words of the interface
//! forge's live code carries, and how a repository is named in a duck:// link.
pub(crate) mod asks;

use abi::{BlobId, HashKind};
use gitcore::{Hash, Kind, Oid};
use serde::{Deserialize, Serialize};

pub const PACK_KIND: &str = "pack";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Query {
    Repo {
        repo: String,
    },
    Advertise {
        repo: String,
        service: Service,
    },
    Upload {
        repo: String,
        #[serde(with = "hexed")]
        request: Vec<u8>,
    },
    History {
        repo: String,
        walk: Walk,
    },
    Shallow {
        repo: String,
        walk: DeepWalk,
    },
    Bounds,
    Entries {
        repo: String,
        oids: Vec<String>,
        first_entry_from: u64,
    },
    Boundaries {
        repo: String,
        oids: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Repo {
        repo: RepoInfo,
        bounds: Bounds,
    },
    Closure {
        listed: Vec<Listed>,
        next: Walk,
    },
    Shallow {
        listed: Vec<Listed>,
        next: DeepWalk,
        shallow: Vec<String>,
        unshallow: Vec<String>,
    },
    Bounds {
        bounds: Bounds,
    },
    Entries {
        entries: Vec<ObjectEntry>,
    },
    Boundaries {
        boundaries: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Create {
        repo: String,
        hash: RepoHash,
    },
    Stage {
        repo: String,
        pack: Blob,
    },
    Push {
        repo: String,
        #[serde(with = "hexed")]
        request: Vec<u8>,
        pack: Option<Blob>,
    },
    Receive {
        repo: String,
        pack: Option<PackFrom>,
        shallow: Vec<String>,
        refs: Vec<RefMove>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackFrom {
    pub pack: Blob,
    pub from: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefMove {
    #[serde(with = "hexed")]
    pub name: Vec<u8>,
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Received {
    pub refs: Vec<RefDecided>,
    pub next: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefDecided {
    #[serde(with = "hexed")]
    pub name: Vec<u8>,
    pub refused: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    ReceivePack,
    UploadPack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoHash {
    Sha1,
    Sha256,
}

impl From<HashKind> for RepoHash {
    fn from(hash: HashKind) -> RepoHash {
        match hash {
            HashKind::Sha1 => RepoHash::Sha1,
            HashKind::Sha256 => RepoHash::Sha256,
        }
    }
}

impl From<RepoHash> for HashKind {
    fn from(hash: RepoHash) -> HashKind {
        match hash {
            RepoHash::Sha1 => HashKind::Sha1,
            RepoHash::Sha256 => HashKind::Sha256,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blob {
    Sha1(String),
    Sha256(String),
}

impl From<BlobId> for Blob {
    fn from(id: BlobId) -> Blob {
        match id {
            BlobId::Sha1(digest) => Blob::Sha1(abi::hex(&digest)),
            BlobId::Sha256(digest) => Blob::Sha256(abi::hex(&digest)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    pub repo: Repo,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub hash: RepoHash,
    pub settings: Settings,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub allow_force: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    pub max_object_size: u64,
    pub push_walk: u64,
    pub page_size: u32,
    pub tree_walk: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectEntry {
    pub oid: String,
    pub stored: StoredEntry,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredEntry {
    Loose,
    Packed {
        kind: ObjectKind,
        base: Option<String>,
        entry_len: u64,
        from: u64,
        #[serde(with = "hexed")]
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Commit,
    Tree,
    Blob,
    Tag,
}

impl From<Kind> for ObjectKind {
    fn from(kind: Kind) -> ObjectKind {
        match kind {
            Kind::Commit => ObjectKind::Commit,
            Kind::Tree => ObjectKind::Tree,
            Kind::Blob => ObjectKind::Blob,
            Kind::Tag => ObjectKind::Tag,
        }
    }
}

impl From<ObjectKind> for Kind {
    fn from(kind: ObjectKind) -> Kind {
        match kind {
            ObjectKind::Commit => Kind::Commit,
            ObjectKind::Tree => Kind::Tree,
            ObjectKind::Blob => Kind::Blob,
            ObjectKind::Tag => Kind::Tag,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Walk {
    pub haves: Vec<String>,
    pub commits: Vec<QueuedCommit>,
    pub objects: Vec<String>,
    pub trees: Vec<PendingTree>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedCommit {
    pub oid: String,
    pub time: i64,
    pub uninteresting: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTree {
    pub tree: String,
    pub against: Vec<String>,
    pub from: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeepWalk {
    pub walk: Walk,
    pub deepen: Option<u32>,
    pub client_shallows: Vec<String>,
    pub depths: Vec<(String, u32)>,
    pub frontier: Vec<(String, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub oid: String,
    pub kind: ObjectKind,
}

pub fn git_hash(hash: HashKind) -> Hash {
    match hash {
        HashKind::Sha1 => Hash::Sha1,
        HashKind::Sha256 => Hash::Sha256,
    }
}

pub fn blob_id_of(oid: &Oid) -> BlobId {
    match oid {
        Oid::Sha1(digest) => BlobId::Sha1(*digest),
        Oid::Sha256(digest) => BlobId::Sha256(*digest),
    }
}

fn hexes(ids: &[Oid]) -> Vec<String> {
    ids.iter().map(Oid::to_hex).collect()
}

fn oids(hash: Hash, hexes: &[String]) -> Option<Vec<Oid>> {
    hexes
        .iter()
        .map(|hex| Oid::from_hex(hash, hex).ok())
        .collect()
}

impl Listed {
    pub fn of(listed: gitcore::walk::Listed) -> Listed {
        Listed {
            oid: listed.id.to_hex(),
            kind: listed.kind.into(),
        }
    }

    pub fn parse(&self, hash: HashKind) -> Option<gitcore::walk::Listed> {
        Some(gitcore::walk::Listed {
            id: Oid::from_hex(git_hash(hash), &self.oid).ok()?,
            kind: self.kind.into(),
        })
    }
}

impl Walk {
    pub fn of(walk: gitcore::walk::Walk) -> Walk {
        Walk {
            haves: hexes(&walk.haves),
            commits: walk
                .commits
                .into_iter()
                .map(|queued| QueuedCommit {
                    oid: queued.id.to_hex(),
                    time: queued.time,
                    uninteresting: queued.uninteresting,
                })
                .collect(),
            objects: hexes(&walk.objects),
            trees: walk
                .trees
                .into_iter()
                .map(|pending| PendingTree {
                    tree: pending.tree.to_hex(),
                    against: hexes(&pending.against),
                    from: pending.from as u64,
                })
                .collect(),
        }
    }

    pub fn parse(&self, hash: HashKind) -> Option<gitcore::walk::Walk> {
        let hash = git_hash(hash);
        let mut trees = Vec::with_capacity(self.trees.len());
        for pending in &self.trees {
            trees.push(gitcore::walk::Pending {
                tree: Oid::from_hex(hash, &pending.tree).ok()?,
                against: oids(hash, &pending.against)?,
                from: usize::try_from(pending.from).ok()?,
            });
        }
        let mut commits = Vec::with_capacity(self.commits.len());
        for queued in &self.commits {
            commits.push(gitcore::walk::Queued {
                id: Oid::from_hex(hash, &queued.oid).ok()?,
                time: queued.time,
                uninteresting: queued.uninteresting,
            });
        }
        Some(gitcore::walk::Walk {
            haves: oids(hash, &self.haves)?,
            commits,
            objects: oids(hash, &self.objects)?,
            trees,
        })
    }
}

pub fn repo_segments(repo: &str) -> Vec<&str> {
    repo.split('/').collect()
}

pub fn repo_in(tail: &[String]) -> Option<(String, &[String])> {
    let [first, rest @ ..] = tail else {
        return None;
    };
    if plain_repo_name(first) {
        return Some((first.clone(), rest));
    }
    let [name, rest @ ..] = rest else {
        return None;
    };
    let in_a_space = names_a_space(first) && plain_repo_name(name);
    in_a_space.then(|| (format!("{first}/{name}"), rest))
}

fn names_a_space(segment: &str) -> bool {
    let Some(digits) = segment.strip_prefix('~') else {
        return false;
    };
    let account: Option<abi::AccountNumber> = digits.parse().ok();
    account.is_some_and(|account| account.to_string() == digits)
}

fn plain_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.starts_with('.')
        && !name.ends_with(".git")
}

mod hexed {
    use serde::{Deserialize as _, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&abi::hex(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        abi::unhex(&text).ok_or_else(|| de::Error::custom("no hex bytes"))
    }
}

#[cfg(test)]
mod tests;
