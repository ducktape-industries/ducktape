//! The address a command the halo runs finds its node at: this computer's own door under a path told to that command
//! alone, which says what the command may read of a network whose members alone read it, and which answers only while
//! the command runs. What it says is signed, so it holds over a halo's restart and no command makes a wider one.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::ProgramId;
use abi::role::halo::Reads;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, Signature};
use commonware_cryptography::{Signer as _, Verifier as _};

use crate::placed::{FOLDERS, keeper, started_with_no_address};

const LENT: &[u8] = b"ducktape:halo-lent-address";
/// The path a halo from before told every command, the same to all of them and for good.
const LENT_TO_ALL: &[u8] = b"ducktape:halo-lent-reads";
/// In a command's folder, which start of a command there its address was told at.
pub(crate) const BEGAN: &str = "address";
pub(super) const UNDER: &str = "/command";

/// The path one command is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lent(String);

impl Lent {
    pub(super) fn path(&self) -> &str {
        &self.0
    }

    #[cfg(test)]
    pub(crate) fn told(path: &str) -> Lent {
        Lent(path.to_owned())
    }
}

/// A command as its keeper keeps it: its folder from the halo's home, told apart from what was kept there before.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(crate) struct Began {
    folder: String,
    draw: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(super) struct Says {
    began: Began,
    /// The step of a run it was told, by its place among them.
    step: Option<u32>,
    pub(super) reads: Reads,
}

pub(crate) struct Lender {
    key: PrivateKey,
    home: PathBuf,
    /// The programs each run that goes on read as this computer, by its folder.
    read: Mutex<BTreeMap<String, BTreeSet<ProgramId>>>,
    earlier: Mutex<Earlier>,
}

/// Whether a command a halo from before started runs still, which knows only the path told to all.
enum Earlier {
    Unasked,
    Runs(PathBuf),
    None,
}

impl Lender {
    pub(crate) fn new(key: PrivateKey, home: PathBuf) -> Lender {
        Lender {
            key,
            home,
            read: Mutex::default(),
            earlier: Mutex::new(Earlier::Unasked),
        }
    }

    /// The key this computer asks its node with.
    pub(super) fn computer(&self) -> &PrivateKey {
        &self.key
    }

    /// Before the command of `folder` starts, once for each start.
    pub(crate) fn began(&self, folder: &Path) -> Result<Began, String> {
        let from_home = folder.strip_prefix(&self.home).ok();
        let from_home = from_home
            .and_then(Path::to_str)
            .ok_or_else(|| format!("{} is no folder in this halo's home", folder.display()))?;
        let draw: [u8; 16] = rand::random();
        std::fs::write(folder.join(BEGAN), draw)
            .map_err(|error| format!("the command's address was not kept: {error}"))?;
        Ok(Began {
            folder: from_home.to_owned(),
            draw,
        })
    }

    pub(crate) fn lends(&self, began: &Began, step: Option<u32>, reads: Reads) -> Lent {
        let says = abi::encode(&Says {
            began: began.clone(),
            step,
            reads,
        });
        let signed = self.key.sign(LENT, &says);
        let signed: &[u8] = signed.as_ref();
        Lent(format!(
            "{UNDER}/{}{}",
            hex::encode(signed),
            hex::encode(says)
        ))
    }

    /// What an address under `UNDER` says, while the command it was told runs.
    pub(super) fn answers(&self, told: &str) -> Option<Says> {
        const SIGNED: usize = 64;
        let told = hex::decode(told).ok()?;
        let (signed, says) = told.split_at_checked(SIGNED)?;
        let signed = Signature::decode(Copying(signed)).ok()?;
        if !self.key.public_key().verify(LENT, says, &signed) {
            return None;
        }
        let says: Says = abi::decode(says).ok()?;
        let folder = self.home.join(&says.began.folder);
        let is_that_start = std::fs::read(folder.join(BEGAN)).ok()? == says.began.draw;
        let is_its_turn = says.step.is_none() || says.step == keeper::step_now(&folder);
        (is_that_start && is_its_turn && keeper::running(&folder)).then_some(says)
    }

    /// The one path every command of a halo from before was told.
    pub(super) fn told_to_all(&self) -> String {
        use sha2::{Digest as _, Sha256};
        let signed = self.key.sign(LENT_TO_ALL, &[]);
        let signed: &[u8] = signed.as_ref();
        format!("/{}", hex::encode(Sha256::digest(signed)))
    }

    /// Whether a command that was told that path runs still. None comes to be once none is left, since each is told an
    /// address of its own from then on.
    pub(super) fn answers_all(&self) -> bool {
        let mut earlier = self.earlier.lock().unwrap_or_else(PoisonError::into_inner);
        if let Earlier::Runs(folder) = &*earlier
            && keeper::running(folder)
        {
            return true;
        }
        if let Earlier::None = *earlier {
            return false;
        }
        *earlier = match started_with_no_address(&self.home.join(FOLDERS)) {
            Ok(Some(folder)) => Earlier::Runs(folder),
            Ok(None) => Earlier::None,
            Err(_) => Earlier::Unasked,
        };
        matches!(*earlier, Earlier::Runs(_))
    }

    pub(super) fn read_by(&self, says: &Says, program: &ProgramId) {
        let is_a_runs = says.step.is_some();
        if is_a_runs {
            let mut read = self.read();
            (read.entry(says.began.folder.clone()).or_default()).insert(program.clone());
        }
    }

    /// The programs the steps of the run in `folder` read as this computer since this halo started, told once.
    pub(crate) fn told_read(&self, folder: &Path) -> BTreeSet<ProgramId> {
        let from_home = folder.strip_prefix(&self.home).ok();
        let from_home = from_home.and_then(Path::to_str).unwrap_or_default();
        self.read().remove(from_home).unwrap_or_default()
    }

    fn read(&self) -> MutexGuard<'_, BTreeMap<String, BTreeSet<ProgramId>>> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
