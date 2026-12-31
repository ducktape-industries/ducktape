//! A command a computer's owner approved for a program (`abi::role::halo::Approved`): its rows, read
//! proven from halo's own, and the command they name judged against this computer as it stands.
//! Nothing of either comes from the program that asks.
#[cfg(test)]
mod tests;

use std::fs;
use std::io;
use std::net::SocketAddrV4;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use abi::open::Open;
use abi::role::halo::{APPROVED, APPROVED_PLACES, Approved, ApprovedPlace};
use abi::{Refusal, reason, role};
use borsh::BorshSerialize;
use commonware_cryptography::Signer as _;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::opening::Written;
use super::run::{Served, held_roles};
use crate::mesh::vouched::keyed;
use crate::{Seek, Sought};

/// An approval as halo's rows hold it: the command's own and, where its owner named a place it reaches
/// beside, that place's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Rows {
    pub(crate) row: Vec<u8>,
    #[serde(default)]
    pub(crate) place: Option<Vec<u8>>,
}

impl Rows {
    pub(crate) fn read(&self) -> Result<(Approved, Option<SocketAddrV4>), Refusal> {
        let approved = abi::decode(&self.row)?;
        let place = self.place.as_deref().map(place_in).transpose()?;
        Ok((approved, place))
    }
}

fn place_in(row: &[u8]) -> Result<SocketAddrV4, Refusal> {
    let place: Open<ApprovedPlace> = abi::decode(row)?;
    let ApprovedPlace { ip, port } = place.read().ok_or_else(|| {
        let said = "the place this command may reach is written as this halo can't read it";
        Refusal::new(reason::WRONG_STATE, said)
    })?;
    Ok(SocketAddrV4::new(ip.into(), port))
}

/// Where a computer's approvals are read: the rows of one, as they stand at `after` or later.
pub(crate) trait Approvals: Sync {
    fn read<'a>(
        &'a self,
        program: &'a str,
        command: &'a str,
        after: u64,
    ) -> BoxFuture<'a, Result<Option<Rows>, String>>;
}

/// halo's rows of this computer, through its light node, as they stand at the newest head it knows.
pub(crate) struct Proven<'a>(pub(crate) &'a Served);

impl Approvals for Proven<'_> {
    fn read<'a>(
        &'a self,
        program: &'a str,
        command: &'a str,
        after: u64,
    ) -> BoxFuture<'a, Result<Option<Rows>, String>> {
        Box::pin(async move {
            let Proven(served) = self;
            let roles = held_roles(served).await?;
            let halo = (roles.get(role::HALO)).ok_or("the network's roles bind no halo program")?;
            let node = served.key.public_key();
            let sought = keys(node.as_ref(), program, command).map(|key| Seek { key, value: None });
            let newest = (*served.newest.borrow()).map_or(after, |head| head.height.max(after));
            let found = served.light.seek(halo, &sought, newest).await?;
            let mut found = found.into_iter().map(|sought| match sought {
                Sought::Written(row) => Some(row),
                Sought::Missing => None,
            });
            let (row, place) = (found.next().flatten(), found.next().flatten());
            Ok(row.map(|row| Rows { row, place }))
        })
    }
}

pub(crate) fn rows_of(node: &[u8]) -> [Vec<u8>; 2] {
    [APPROVED, APPROVED_PLACES].map(|table| keyed(table.as_bytes(), node))
}

fn keys(node: &[u8], program: &str, command: &str) -> [Vec<u8>; 2] {
    rows_of(node).map(|of_the_computer| {
        let of_the_program = keyed(&of_the_computer, program.as_bytes());
        keyed(&of_the_program, command.as_bytes())
    })
}

/// An approved command's files as this computer holds them, every link followed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) file: PathBuf,
    pub(crate) parts: Option<PathBuf>,
    pub(crate) sha256: [u8; 32],
}

impl Found {
    pub(crate) fn argv(&self, approved: &Approved) -> Result<Vec<String>, Refusal> {
        let file = self.file.to_str();
        let file = file.ok_or_else(|| invalid(format!("{} is no text", self.file.display())))?;
        let words = approved.words.iter().cloned();
        Ok(std::iter::once(file.to_owned()).chain(words).collect())
    }
}

fn invalid(why: String) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, why)
}

fn canonical(named: &str) -> Result<PathBuf, Refusal> {
    let path = Path::new(named);
    if !path.is_absolute() {
        return Err(invalid(format!(
            "an approved command names absolute paths, not {named:?}"
        )));
    }
    fs::canonicalize(path).map_err(|error| invalid(format!("{named}: {error}")))
}

pub(crate) fn found(approved: &Approved) -> Result<Found, Refusal> {
    let file = canonical(&approved.file)?;
    let parts = approved.parts.as_deref().map(canonical).transpose()?;
    let sha256 = summed(&file, parts.as_deref()).map_err(|error| {
        let said = format!("the checksum of {} was not taken: {error}", approved.file);
        Refusal::new(reason::WRONG_STATE, said)
    })?;
    Ok(Found {
        file,
        parts,
        sha256,
    })
}

/// The folder an approved command writes, made where it is not there yet. Neither the command nor its
/// parts may lie where it writes, or it would be what it made of itself at the next start, and none
/// of `own`, the folders this halo keeps itself and its secrets in. Nor may another command write
/// where any of them lies (`written`), or it could put something else in its place.
pub(crate) fn folder(
    approved: &Approved,
    found: &Found,
    own: &[PathBuf],
    written: &Written,
) -> Result<PathBuf, Refusal> {
    let mut of_it = [&approved.file, &approved.folder]
        .into_iter()
        .chain(&approved.parts);
    if let Some(named) = of_it.find(|named| written.is_on_the_way_to(Path::new(named))) {
        return Err(invalid(format!(
            "{named} lies where commands of other programs may write, and so put something else in its place"
        )));
    }
    let named = Path::new(&approved.folder);
    if named.is_absolute() {
        fs::create_dir_all(named)
            .map_err(|error| invalid(format!("{}: {error}", approved.folder)))?;
    }
    let folder = canonical(&approved.folder)?;
    let replaceable = [Some(&found.file), found.parts.as_ref()];
    if let Some(inside) = (replaceable.into_iter().flatten()).find(|at| overlap(at, &folder)) {
        return Err(invalid(format!(
            "{} lies where the command it starts may write, in {}",
            inside.display(),
            folder.display()
        )));
    }
    if own.iter().any(|own| overlap(own, &folder)) {
        return Err(invalid(format!(
            "{} is no folder for a command: this computer's halo keeps its own files there",
            folder.display()
        )));
    }
    Ok(folder)
}

fn overlap(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

#[derive(BorshSerialize)]
enum Part {
    File([u8; 32]),
    Link(Vec<u8>),
}

/// With parts, the checksum of the file's own and, in the order of their paths, each part's path and
/// checksum, or where a link leads.
fn summed(file: &Path, parts: Option<&Path>) -> io::Result<[u8; 32]> {
    let own = sum_of(file)?;
    let Some(root) = parts else {
        return Ok(own);
    };
    let mut parts = Vec::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let (at, kind) = (entry.path(), entry.file_type()?);
            if kind.is_dir() {
                folders.push(at);
                continue;
            }
            let part = match kind.is_symlink() {
                true => Part::Link(leads_within(root, &at)?),
                false => Part::File(sum_of(&at)?),
            };
            let path = at.strip_prefix(root).map_err(io::Error::other)?;
            parts.push((path.as_os_str().as_bytes().to_vec(), part));
        }
    }
    parts.sort_unstable_by(|(one, _), (other, _)| one.cmp(other));
    Ok(Sha256::digest(abi::encode(&(own, parts))).into())
}

fn leads_within(root: &Path, link: &Path) -> io::Result<Vec<u8>> {
    let leads_out = fs::canonicalize(link).is_ok_and(|end| !end.starts_with(root));
    if leads_out {
        return Err(io::Error::other(format!(
            "{} leads out of the folder its checksum covers",
            link.display()
        )));
    }
    Ok(fs::read_link(link)?.as_os_str().as_bytes().to_vec())
}

fn sum_of(at: &Path) -> io::Result<[u8; 32]> {
    if !fs::metadata(at)?.is_file() {
        return Err(io::Error::other(format!("{} is no file", at.display())));
    }
    let mut sum = Sha256::new();
    io::copy(&mut fs::File::open(at)?, &mut sum)?;
    Ok(sum.finalize().into())
}
