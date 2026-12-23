//! A key this device made for itself: in the OS key store, in front of it a safer store its caller
//! has, or a file only its user reads. Only a store that answers it holds nothing lets one be made.
//! What stopped one is a [`Refusal`], worded by who shows it, since only they know who reads it.

#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use keyring_core::{CredentialStore, Entry, Error};
use keyscheme::Signer;
use zeroize::Zeroizing;

use crate::kind::{Kind, Seed, new_seed};

pub const FILE_ONLY: &str = "DUCKTAPE_DEVICE_KEY_STORE";

const MOVED: &[u8] = b"moved to the data protection keychain";

pub type Secret = Zeroizing<Vec<u8>>;

pub trait Front {
    type Refusal;
    fn copy(&self) -> Result<Option<Secret>, Shut<Self::Refusal>>;
    fn add(&self, seed: &[u8]) -> Result<Added, Shut<Self::Refusal>>;
    fn delete(&self) -> Result<bool, Shut<Self::Refusal>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    Kept,
    Occupied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shut<F> {
    NotEntitled,
    Refused(F),
}

/// What stopped a key from being opened, kept or forgotten; `F` is what the store in front answers.
#[derive(Debug)]
pub enum Refusal<F = Infallible> {
    Front(F),
    Locked,
    Several,
    Unanswered,
    Elsewhere,
    Damaged,
    Another,
    NotMoved(F),
    NotMarked,
    TakenAway,
    Unread(io::Error),
    Unkept(io::Error),
    NotForgotten(io::Error),
}

pub fn file_only() -> bool {
    std::env::var(FILE_ONLY).is_ok_and(|store| store == "file")
}

pub fn entry(service: &str, account: &str) -> Result<Entry, Error> {
    if keyring_core::get_default_store().is_none() {
        keyring_core::set_default_store(platform_store()?);
    }
    Entry::new(service, account)
}

#[cfg(target_os = "macos")]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    let store: Arc<CredentialStore> = apple_native_keyring_store::keychain::Store::new()?;
    Ok(store)
}

#[cfg(windows)]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    let store: Arc<CredentialStore> = windows_native_keyring_store::Store::new()?;
    Ok(store)
}

#[cfg(target_os = "linux")]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    let store: Arc<CredentialStore> = zbus_secret_service_keyring_store::Store::new()?;
    Ok(store)
}

pub fn refused<F>(error: Error) -> Refusal<F> {
    reset_failed_store(&error);
    tracing::info!(target: "ducktape::keys", %error, "OS key store refused");
    match error {
        Error::NoStorageAccess(_) => Refusal::Locked,
        Error::Ambiguous(_) => Refusal::Several,
        _ => Refusal::Unanswered,
    }
}

pub fn reset_failed_store(error: &Error) {
    if matches!(error, Error::PlatformFailure(_)) {
        keyring_core::unset_default_store();
    }
}

pub struct Place<F = Infallible> {
    kind: Kind,
    front: Option<Box<dyn Front<Refusal = F>>>,
    entry: Option<Entry>,
    file: PathBuf,
}

impl<F> Place<F> {
    pub fn in_os(
        service: &str,
        kind: Kind,
        account: &str,
        file: PathBuf,
    ) -> Result<Place<F>, Refusal<F>> {
        let entry = entry(service, account).map_err(refused::<F>)?;
        Ok(Place {
            kind,
            front: None,
            entry: Some(entry),
            file,
        })
    }

    pub fn in_file(kind: Kind, file: PathBuf) -> Place<F> {
        Place {
            kind,
            front: None,
            entry: None,
            file,
        }
    }

    pub fn behind(self, front: Box<dyn Front<Refusal = F>>) -> Place<F> {
        Place {
            front: Some(front),
            ..self
        }
    }

    pub fn open(&self) -> Result<Option<Arc<dyn Signer>>, Refusal<F>> {
        Ok(self.held()?.map(|seed| self.kind.signer(&seed)))
    }

    pub fn make(&self) -> Result<Arc<dyn Signer>, Refusal<F>> {
        let seed = match self.held()? {
            Some(seed) => seed,
            None => self.placed(new_seed())?,
        };
        Ok(self.kind.signer(&seed))
    }

    pub fn keep(&self, seed: Seed) -> Result<(), Refusal<F>> {
        let there = match self.in_front()? {
            Some(kept) => Some(kept),
            None => self.below()?,
        };
        let kept = match there {
            Some(kept) => kept,
            None => self.placed(seed.clone())?,
        };
        match kept == seed {
            true => Ok(()),
            false => Err(Refusal::Another),
        }
    }

    pub fn forget(&self) -> Result<bool, Refusal<F>> {
        let in_front = match self.front.as_ref().map(|front| front.delete()) {
            Some(Ok(deleted)) => deleted,
            Some(Err(Shut::Refused(refusal))) => return Err(Refusal::Front(refusal)),
            Some(Err(Shut::NotEntitled)) | None => {
                self.in_the_store()?;
                false
            }
        };
        let in_store = match self.entry.as_ref().map(Entry::delete_credential) {
            Some(Ok(())) => true,
            Some(Err(Error::NoEntry)) | None => false,
            Some(Err(error)) => return Err(refused(error)),
        };
        let in_file = match std::fs::remove_file(&self.file) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(Refusal::NotForgotten(error)),
        };
        Ok(in_front || in_store || in_file)
    }

    fn held(&self) -> Result<Option<Seed>, Refusal<F>> {
        match self.in_front()? {
            Some(seed) => Ok(Some(seed)),
            None => self.below()?.map(|seed| self.moved(seed)).transpose(),
        }
    }

    fn in_front(&self) -> Result<Option<Seed>, Refusal<F>> {
        let Some(front) = &self.front else {
            return Ok(None);
        };
        match front.copy() {
            Ok(Some(seed)) => seed_of(&seed).map(Some),
            Ok(None) | Err(Shut::NotEntitled) => Ok(None),
            Err(Shut::Refused(refusal)) => Err(Refusal::Front(refusal)),
        }
    }

    fn below(&self) -> Result<Option<Seed>, Refusal<F>> {
        match self.in_the_store()? {
            Some(seed) => seed_of(&seed).map(Some),
            None => self.in_the_file(),
        }
    }

    fn in_the_store(&self) -> Result<Option<Secret>, Refusal<F>> {
        match self.entry.as_ref().map(Entry::get_secret) {
            Some(Ok(moved)) if moved == MOVED => Err(Refusal::Elsewhere),
            Some(Ok(seed)) => Ok(Some(Zeroizing::new(seed))),
            Some(Err(Error::NoEntry)) | None => Ok(None),
            Some(Err(error)) => Err(refused(error)),
        }
    }

    fn in_the_file(&self) -> Result<Option<Seed>, Refusal<F>> {
        match std::fs::read(&self.file) {
            Ok(seed) => seed_of(&Zeroizing::new(seed)).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Refusal::Unread(error)),
        }
    }

    fn moved(&self, seed: Seed) -> Result<Seed, Refusal<F>> {
        let Some(front) = &self.front else {
            return Ok(seed);
        };
        match front.add(seed.as_slice()) {
            Ok(Added::Kept) => {}
            Ok(Added::Occupied) => return self.occupant(),
            Err(Shut::NotEntitled) => return Ok(seed),
            Err(Shut::Refused(refusal)) => return Err(Refusal::NotMoved(refusal)),
        }
        match self.entry.as_ref().map(|entry| entry.set_secret(MOVED)) {
            Some(Ok(())) | None => Ok(seed),
            Some(Err(error)) => {
                tracing::info!(target: "ducktape::keys", %error, "the OS key store's copy of a moved key was not marked");
                Err(Refusal::NotMarked)
            }
        }
    }

    fn occupant(&self) -> Result<Seed, Refusal<F>> {
        self.in_front()?.ok_or(Refusal::TakenAway)
    }

    fn placed(&self, seed: Seed) -> Result<Seed, Refusal<F>> {
        if let Some(front) = &self.front {
            match front.add(seed.as_slice()) {
                Ok(Added::Kept) => return Ok(seed),
                Ok(Added::Occupied) => return self.occupant(),
                Err(Shut::NotEntitled) => {}
                Err(Shut::Refused(refusal)) => return Err(Refusal::Front(refusal)),
            }
        }
        if let Some(entry) = &self.entry {
            return match entry.set_secret(seed.as_slice()) {
                Ok(()) => Ok(seed),
                Err(error) => Err(refused(error)),
            };
        }
        match crate::new_file(&self.file, seed.as_slice()) {
            Ok(()) => Ok(seed),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                self.in_the_file()?.ok_or(Refusal::TakenAway)
            }
            Err(error) => Err(Refusal::Unkept(error)),
        }
    }
}

fn seed_of<F>(bytes: &[u8]) -> Result<Seed, Refusal<F>> {
    match bytes.try_into() {
        Ok(seed) => Ok(Zeroizing::new(seed)),
        Err(_) => Err(Refusal::Damaged),
    }
}
