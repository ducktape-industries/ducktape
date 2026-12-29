//! The programs a programs archive offers (`catalog.toml` beside its founding file): what each
//! needs, which ones a network does not run without, the founding a founder's picks make of
//! them, and everything the archive holds as the blobs a network keeps it as, each under its kind.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use abi::Refusal;
use abi::open::Open;
use serde::Deserialize;

use crate::founding::{Blob, Founding, Listed, Program};
use crate::wire::{
    CatalogAsk, CatalogPage, Offered, OnboardingAsk, OnboardingFile, OnboardingPage, PackPage,
    Packed, Shape, ShapesAsk,
};
use crate::{Error, Result};

pub mod online;
mod shape;

const FILE: &str = "catalog.toml";
const GUEST: &str = ".halo.wasm";
const MANIFESTS: [&str; 2] = ["agent-ready.toml", "founding.toml"];

#[derive(Debug, Deserialize)]
pub struct Catalog {
    programs: Vec<Entry>,
    #[serde(default)]
    blobs: Vec<Beside>,
    #[serde(skip)]
    base: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
struct Entry {
    id: String,
    code: PathBuf,
    params: Option<PathBuf>,
    #[serde(default)]
    roles: Vec<String>,
    title: String,
    summary: String,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    view: bool,
}

/// A file of the archive that is no program's code, by the name and the kind the archive gives it.
#[derive(Clone, Debug, Deserialize)]
struct Beside {
    name: String,
    kind: String,
    file: PathBuf,
}

/// A file of the folder, by its name and the kind of blob a network keeps it as.
struct Listing {
    name: String,
    kind: String,
    path: PathBuf,
}

impl Listing {
    fn code(name: String, path: PathBuf) -> Listing {
        let kind = host::CODE_KIND.to_owned();
        Listing { name, kind, path }
    }

    fn held(&self) -> Result<Held> {
        let Listing { name, kind, path } = self;
        let bytes = crate::pack::read(path)
            .map_err(|error| Error::Setup(format!("{}: {error}", path.display())))?;
        let framed = blob::frame(kind, &bytes).map_err(Error::Refused)?;
        let entry = blob::contract::Entry::of(&framed)
            .ok_or_else(|| Error::Setup(format!("{name}'s framed bytes do not parse")))?;
        Ok(Held {
            name: name.clone(),
            entry,
            path: path.clone(),
        })
    }
}

struct Held {
    name: String,
    entry: blob::contract::Entry,
    path: PathBuf,
}

impl Held {
    fn packed(&self) -> Packed {
        Packed {
            name: self.name.clone(),
            kind: self.entry.kind.clone(),
            blob: self.entry.id,
            len: self.entry.len,
        }
    }
}

impl Entry {
    fn required(&self) -> bool {
        self.roles
            .iter()
            .any(|role| abi::role::REQUIRED.contains(&role.as_str()))
    }
}

pub fn manifest(folder: &Path) -> Result<PathBuf> {
    let found = MANIFESTS
        .iter()
        .map(|name| folder.join(name))
        .find(|path| path.exists());
    found.ok_or_else(|| {
        Error::Setup(format!(
            "{} holds no agent-ready.toml or founding.toml to found from",
            folder.display()
        ))
    })
}

pub fn offered_in(folder: &Path) -> Result<Vec<Offered>> {
    Ok(Shelf::read(folder)?.offered)
}

pub fn shapes_in(folder: &Path, asked: &ShapesAsk) -> Result<Vec<Shape>> {
    let catalog = Catalog::read(folder)?;
    let wanted = (catalog.programs.iter()).filter(|entry| asked.programs.contains(&entry.id));
    let mut shapes = Vec::new();
    for entry in wanted {
        let code = crate::pack::read(&catalog.base.join(&entry.code))?;
        shapes.extend(shape::shape_of(&entry.id, &code));
    }
    Ok(shapes)
}

pub struct Shelf {
    folder: PathBuf,
    offered: Vec<Offered>,
    held: Vec<Held>,
    onboarding: Vec<OnboardingFile>,
}

impl Shelf {
    pub fn read(folder: &Path) -> Result<Shelf> {
        let listed = Listed::read(&manifest(folder)?)?;
        let catalog = Catalog::read(folder)?;
        let mut files = catalog.codes();
        files.extend(guests(folder)?);
        files.extend(catalog.beside());
        let held = host::one_a_core(&files, Listing::held);
        let held = held.into_iter().collect::<Result<Vec<Held>>>()?;
        let offered = catalog.offered(&listed, &held)?;
        let onboarding = crate::onboarding::read(folder)?;
        Ok(Shelf {
            folder: folder.to_owned(),
            offered,
            held,
            onboarding,
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn page(&self, asked: &CatalogAsk) -> std::result::Result<CatalogPage, Refusal> {
        let (listed, next) = paged(&self.offered, |offered| &offered.id, asked)?;
        let offered = listed.to_vec();
        Ok(CatalogPage { offered, next })
    }

    pub fn pack(&self, asked: &CatalogAsk) -> std::result::Result<PackPage, Refusal> {
        let (listed, next) = paged(&self.held, |held| &held.name, asked)?;
        let packed = listed.iter().map(|held| Open::of(&held.packed())).collect();
        Ok(PackPage { packed, next })
    }

    pub fn onboarding(&self, asked: &OnboardingAsk) -> OnboardingPage {
        crate::onboarding::page(&self.onboarding, asked)
    }

    pub fn framed_for(
        &self,
        asked: &[blob::contract::Entry],
    ) -> std::result::Result<Vec<u8>, Refusal> {
        Ok(self.framed_each(asked)?.concat())
    }

    pub fn framed_each(
        &self,
        asked: &[blob::contract::Entry],
    ) -> std::result::Result<Vec<Vec<u8>>, Refusal> {
        let mut framed = Vec::new();
        for wanted in asked {
            let Some(held) = self.held.iter().find(|held| held.entry == *wanted) else {
                return Err(Refusal::new(
                    abi::reason::NOT_FOUND,
                    format!("this node's pack holds no {} {:?}", wanted.kind, wanted.id),
                ));
            };
            let bytes = crate::pack::read(&held.path).map_err(|error| {
                Refusal::new(
                    abi::reason::NOT_FOUND,
                    format!("{}: {error}", held.path.display()),
                )
            })?;
            framed.push(blob::frame(&held.entry.kind, &bytes)?);
        }
        Ok(framed)
    }
}

fn paged<'a, T>(
    listed: &'a [T],
    named: impl Fn(&T) -> &String,
    asked: &CatalogAsk,
) -> std::result::Result<(&'a [T], Option<String>), Refusal> {
    let rest = match &asked.after {
        Some(after) => {
            let at = listed
                .iter()
                .position(|one| named(one) == after)
                .ok_or_else(|| {
                    Refusal::new(
                        abi::reason::STALE,
                        format!(
                            "the catalog this node offers now lists no {after}: list it again from its first page"
                        ),
                    )
                })?;
            &listed[at + 1..]
        }
        None => listed,
    };
    let page = &rest[..rest.len().min(asked.limit as usize)];
    let more = page.len() < rest.len();
    let next = page.last().filter(|_| more).map(|last| named(last).clone());
    Ok((page, next))
}

fn guests(folder: &Path) -> Result<Vec<Listing>> {
    let mut guests = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let file = entry.file_name().to_string_lossy().into_owned();
        let name = crate::pack::named(&file);
        if name.ends_with(GUEST) {
            guests.push(Listing::code(name.to_owned(), folder.join(name)));
        }
    }
    guests.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(guests)
}

impl Catalog {
    pub fn read(folder: &Path) -> Result<Catalog> {
        let path = folder.join(FILE);
        if !path.exists() {
            return Ok(Catalog {
                programs: Vec::new(),
                blobs: Vec::new(),
                base: folder.to_path_buf(),
            });
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|error| Error::Setup(format!("{}: {error}", path.display())))?;
        let mut catalog: Catalog = toml::from_str(&text)?;
        catalog.base = folder.to_path_buf();
        let ids: BTreeSet<&str> = catalog.programs.iter().map(|e| e.id.as_str()).collect();
        for entry in &catalog.programs {
            let unoffered = entry.needs.iter().find(|need| !ids.contains(need.as_str()));
            if let Some(need) = unoffered {
                return Err(Error::Setup(format!(
                    "the catalog's {} needs {need}, which the catalog does not offer",
                    entry.id
                )));
            }
        }
        Ok(catalog)
    }

    fn entry(&self, id: &str) -> Option<&Entry> {
        self.programs.iter().find(|entry| entry.id == id)
    }

    fn needs_of(&self, of: &str) -> BTreeSet<String> {
        let mut needed = BTreeSet::new();
        let mut next = vec![of.to_owned()];
        while let Some(id) = next.pop() {
            let Some(entry) = self.entry(&id) else {
                continue;
            };
            for need in &entry.needs {
                if needed.insert(need.clone()) {
                    next.push(need.clone());
                }
            }
        }
        needed.remove(of);
        needed
    }

    fn beside(&self) -> impl Iterator<Item = Listing> + '_ {
        self.blobs.iter().map(|blob| Listing {
            name: blob.name.clone(),
            kind: blob.kind.clone(),
            path: self.base.join(&blob.file),
        })
    }

    fn codes(&self) -> Vec<Listing> {
        let programs = self.programs.iter();
        programs
            .map(|entry| Listing::code(entry.id.clone(), self.base.join(&entry.code)))
            .collect()
    }

    /// What is offered of each program, its code held as `held` lists the `codes` first.
    fn offered(&self, listed: &Listed, held: &[Held]) -> Result<Vec<Offered>> {
        self.programs
            .iter()
            .zip(held)
            .map(|(entry, held)| {
                let params = match &entry.params {
                    Some(path) => std::fs::read(self.base.join(path))?,
                    None => Vec::new(),
                };
                let needed_by = self
                    .programs
                    .iter()
                    .filter(|other| self.needs_of(&other.id).contains(&entry.id))
                    .map(|other| other.id.clone())
                    .collect();
                Ok(Offered {
                    id: entry.id.clone(),
                    title: entry.title.clone(),
                    summary: entry.summary.clone(),
                    roles: entry.roles.clone(),
                    view: entry.view,
                    founded: listed.names(&entry.id),
                    required: entry.required(),
                    needs: self.needs_of(&entry.id).into_iter().collect(),
                    needed_by,
                    code: held.entry.id,
                    code_len: held.entry.len,
                    params,
                })
            })
            .collect()
    }

    pub fn pick(&self, founding: &mut Founding, picked: &[String]) -> Result<()> {
        let unoffered = picked.iter().find(|id| self.entry(id).is_none());
        if let Some(id) = unoffered {
            return Err(Error::Setup(format!("the catalog offers no program {id}")));
        }
        let mut chosen: BTreeSet<String> = picked.iter().cloned().collect();
        let required = self.programs.iter().filter(|entry| entry.required());
        chosen.extend(required.map(|entry| entry.id.clone()));
        let needed: Vec<String> = chosen.iter().flat_map(|id| self.needs_of(id)).collect();
        chosen.extend(needed);
        let kept = |id: &String| chosen.contains(id) || self.entry(id).is_none();
        founding.programs.retain(|program| kept(&program.id));
        founding.blobs.retain(|blob| kept(&blob.name));
        founding.hooks.retain(kept);
        let founded: BTreeSet<String> = founding
            .programs
            .iter()
            .map(|p| p.id.clone())
            .chain(founding.blobs.iter().map(|b| b.name.clone()))
            .collect();
        let added = self
            .programs
            .iter()
            .filter(|entry| chosen.contains(&entry.id) && !founded.contains(&entry.id));
        for entry in added {
            if entry.view {
                founding.blobs.push(Blob {
                    name: entry.id.clone(),
                    code: entry.code.clone(),
                });
                continue;
            }
            founding.programs.push(Program {
                id: entry.id.clone(),
                code: entry.code.clone(),
                params: entry.params.clone(),
                roles: entry.roles.clone(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
