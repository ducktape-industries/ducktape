//! The programs a programs archive offers (`catalog.toml` beside its founding file): what each
//! needs, which ones a network does not run without, the founding a founder's picks make of
//! them, and each one's code as the blob a later Set names.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use abi::Refusal;
use serde::Deserialize;

use crate::founding::{Founding, Program, View};
use crate::wire::{
    CatalogAsk, CatalogPage, Offered, OnboardingAsk, OnboardingFile, OnboardingPage, Shape,
    ShapesAsk,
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
        let code = std::fs::read(catalog.base.join(&entry.code))?;
        shapes.extend(shape::shape_of(&entry.id, &code));
    }
    Ok(shapes)
}

pub struct Shelf {
    folder: PathBuf,
    offered: Vec<Offered>,
    codes: Vec<(blob::contract::Entry, PathBuf)>,
    onboarding: Vec<OnboardingFile>,
}

impl Shelf {
    pub fn read(folder: &Path) -> Result<Shelf> {
        let (founding, _) = Founding::read(&manifest(folder)?)?;
        let shelved = Catalog::read(folder)?.shelved(&founding)?;
        let (offered, mut codes): (Vec<Offered>, Vec<_>) = shelved.into_iter().unzip();
        codes.extend(guests(folder)?);
        let onboarding = crate::onboarding::read(folder)?;
        Ok(Shelf {
            folder: folder.to_owned(),
            offered,
            codes,
            onboarding,
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn page(&self, asked: &CatalogAsk) -> std::result::Result<CatalogPage, Refusal> {
        let start = match &asked.after {
            Some(after) => {
                let at = (self.offered.iter())
                    .position(|offered| offered.id == *after)
                    .ok_or_else(|| {
                        Refusal::new(
                            abi::reason::STALE,
                            format!(
                                "the catalog this node offers now lists no {after}: list it again from its first page"
                            ),
                        )
                    })?;
                at + 1
            }
            None => 0,
        };
        let offered: Vec<Offered> = (self.offered.iter().skip(start))
            .take(asked.limit as usize)
            .cloned()
            .collect();
        let more = start + offered.len() < self.offered.len();
        let next = offered.last().filter(|_| more).map(|last| last.id.clone());
        Ok(CatalogPage { offered, next })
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
            let Some((_, path)) = self.codes.iter().find(|(entry, _)| entry == wanted) else {
                return Err(Refusal::new(
                    abi::reason::NOT_FOUND,
                    format!("the catalog holds no code {:?}", wanted.id),
                ));
            };
            let code = std::fs::read(path).map_err(|error| {
                Refusal::new(
                    abi::reason::NOT_FOUND,
                    format!("{}: {error}", path.display()),
                )
            })?;
            framed.push(blob::frame(host::CODE_KIND, &code)?);
        }
        Ok(framed)
    }
}

fn guests(folder: &Path) -> Result<Vec<(blob::contract::Entry, PathBuf)>> {
    let mut guests = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        let guest = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(GUEST));
        if !guest {
            continue;
        }
        let framed =
            blob::frame(host::CODE_KIND, &std::fs::read(&path)?).map_err(Error::Refused)?;
        let code = blob::contract::Entry::of(&framed).ok_or_else(|| {
            Error::Setup(format!("{}'s framed code does not parse", path.display()))
        })?;
        guests.push((code, path));
    }
    Ok(guests)
}

impl Catalog {
    pub fn read(folder: &Path) -> Result<Catalog> {
        let path = folder.join(FILE);
        if !path.exists() {
            return Ok(Catalog {
                programs: Vec::new(),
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

    fn shelved(
        &self,
        founding: &Founding,
    ) -> Result<Vec<(Offered, (blob::contract::Entry, PathBuf))>> {
        self.programs
            .iter()
            .map(|entry| {
                let path = self.base.join(&entry.code);
                let framed =
                    blob::frame(host::CODE_KIND, &std::fs::read(&path)?).map_err(Error::Refused)?;
                let code = blob::contract::Entry::of(&framed).ok_or_else(|| {
                    Error::Setup(format!("{}'s framed code does not parse", entry.id))
                })?;
                let shelved = (code.clone(), path);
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
                let offered = Offered {
                    id: entry.id.clone(),
                    title: entry.title.clone(),
                    summary: entry.summary.clone(),
                    roles: entry.roles.clone(),
                    view: entry.view,
                    founded: founding.programs.iter().any(|p| p.id == entry.id)
                        || founding.views.iter().any(|v| v.name == entry.id),
                    required: entry.required(),
                    needs: self.needs_of(&entry.id).into_iter().collect(),
                    needed_by,
                    code: code.id,
                    code_len: code.len,
                    params,
                };
                Ok((offered, shelved))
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
        founding.views.retain(|view| kept(&view.name));
        founding.hooks.retain(kept);
        let founded: BTreeSet<String> = founding
            .programs
            .iter()
            .map(|p| p.id.clone())
            .chain(founding.views.iter().map(|v| v.name.clone()))
            .collect();
        let added = self
            .programs
            .iter()
            .filter(|entry| chosen.contains(&entry.id) && !founded.contains(&entry.id));
        for entry in added {
            if entry.view {
                founding.views.push(View {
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
