//! What the commands of a program are shown of this computer: the system's folders and those its owner opened to the
//! program, and nothing a node or a halo keeps in its home. The program's own folder is its own, but for what the halo
//! keeps there of its commands. What a command may have written says nothing of what was opened: no link in a path the
//! owner gave is followed, and nothing in a folder open for writing is opened by itself.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use abi::role::halo::{Capability, Given, Steps};
use abi::{Refusal, reason};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::process;
use super::tenancy::Tenancy;

/// In the folder of a command or a run, what it has open.
const SHOWN: &str = "shown";

/// How many links Linux follows in one path.
const LINKS: usize = 40;

/// How far what a program asks to be opened is opened.
pub(crate) enum Opening {
    /// A program that runs commands as this computer's owner opens to them what it asks.
    Whole,
    Within(Within),
}

pub(crate) struct Within {
    own: PathBuf,
    /// Whether a command of the program may be writing in its own folder while another starts.
    writes_its_own: bool,
    given: Vec<Folder>,
    written: Written,
    /// As they are named and where they lead.
    system: Vec<PathBuf>,
    /// What nodes and halos keep on this computer.
    kept: Vec<PathBuf>,
}

/// A folder opened to a program or to what it started, links followed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Folder {
    path: PathBuf,
    writable: bool,
}

/// What a command or a run has open, kept beside it for as long as it goes on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Shown {
    to: To,
    folders: Vec<Folder>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum To {
    /// A command that is this computer's owner.
    Unconfined,
    Env,
    Run,
}

/// A path a program asked to be opened, once it was found to be let: where it leads, the name it has in a sandbox, and
/// what the sandbox is told of it.
pub(crate) struct Let {
    pub(crate) leads_to: Folder,
    named: PathBuf,
    pub(crate) told: Vec<PathBuf>,
}

/// The folders of this computer that a command or a run of any program may be writing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Written(BTreeSet<PathBuf>);

/// A program on this computer as its commands are judged: what its owner gave it, its folder here, and the halo's home.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    pub(crate) given: &'a Given,
    pub(crate) written: &'a Written,
    pub(crate) dir: &'a Path,
    pub(crate) home: &'a Path,
}

/// The same, asked again each time, since its owner may change what was given while a command starts.
#[derive(Clone)]
pub(crate) struct PlaceNow {
    pub(crate) tenancy: Arc<Tenancy>,
    pub(crate) written: watch::Receiver<Written>,
    pub(crate) dir: PathBuf,
    pub(crate) home: PathBuf,
}

/// A toolchain a run names: where it lies, and what a step that uses it reads.
pub(crate) struct Toolchain {
    pub(crate) at: PathBuf,
    pub(crate) read: Vec<PathBuf>,
}

/// What a run of steps reads of this computer: its folders, the system's where it names none, and its toolchains.
pub(crate) struct Read {
    pub(crate) folders: Vec<PathBuf>,
    pub(crate) toolchains: BTreeMap<String, Toolchain>,
    pub(crate) shown: Shown,
}

impl Written {
    /// What `given` opens for writing, and what `operators` opened to every run. Reads the disk.
    pub(crate) fn of<'a>(given: impl Iterator<Item = &'a Given>, operators: &[PathBuf]) -> Written {
        let owners = given
            .flat_map(|given| &given.folders)
            .filter(|folder| folder.writable)
            .map(|folder| PathBuf::from(&folder.path));
        let operators = (operators.iter()).filter_map(|folder| fs::canonicalize(folder).ok());
        Written(owners.chain(operators).collect())
    }

    pub(crate) fn joined(&mut self, more: &Written) {
        self.0.extend(more.0.iter().cloned());
    }

    /// Whether `path` lies in one of them, so that a command may put something else in its place.
    fn holds(&self, path: &Path) -> bool {
        let around = |folder: &PathBuf| folder != path && path.starts_with(folder);
        self.0.iter().any(around)
    }

    /// Whether one of them holds `path` or a link on the way to where it leads. Reads the disk.
    pub(crate) fn is_on_the_way_to(&self, path: &Path) -> bool {
        self.is_on_the_way(LINKS, path)
    }

    fn is_on_the_way(&self, links: usize, path: &Path) -> bool {
        let mut at = PathBuf::new();
        let mut names = path.components();
        while let Some(name) = names.next() {
            match name {
                Component::ParentDir => drop(at.pop()),
                name => at.push(name),
            }
            if self.holds(&at) {
                return true;
            }
            let Ok(link) = fs::read_link(&at) else {
                continue;
            };
            at.pop();
            let led = at.join(link).join(names.as_path());
            return links == 0 || self.is_on_the_way(links - 1, &led);
        }
        false
    }
}

impl Shown {
    pub(crate) fn unconfined() -> Shown {
        Shown {
            to: To::Unconfined,
            folders: Vec::new(),
        }
    }

    pub(crate) fn in_an_env(folders: Vec<Folder>) -> Shown {
        Shown {
            to: To::Env,
            folders,
        }
    }

    pub(crate) fn of_a_run(folders: Vec<Folder>) -> Shown {
        Shown {
            to: To::Run,
            folders,
        }
    }

    pub(crate) fn kept(&self, folder: &Path) -> Result<(), String> {
        let unkept = |why: String| format!("what it is shown was not kept in its folder: {why}");
        let text = serde_json::to_vec(self).map_err(|error| unkept(error.to_string()))?;
        fs::write(folder.join(SHOWN), text).map_err(|error| unkept(error.to_string()))
    }

    /// None where a halo from before started what is in `folder`.
    pub(crate) fn of(folder: &Path) -> Option<Shown> {
        let text = fs::read(folder.join(SHOWN)).ok()?;
        serde_json::from_slice(&text).ok()
    }
}

impl Place<'_> {
    /// Whether what has these open may go on. Reads the disk.
    pub(crate) fn lets(&self, shown: &Shown) -> bool {
        let has = |power| self.given.has(power);
        let is_given = match shown.to {
            To::Unconfined => has(Capability::Shell),
            To::Env => has(Capability::Shell) || has(Capability::Confined),
            To::Run => has(Capability::Process),
        };
        is_given && Opening::of(self).is_ok_and(|opening| opening.holds(&shown.folders))
    }
}

impl PlaceNow {
    pub(crate) fn now<T>(&self, judged: impl FnOnce(Place<'_>) -> T) -> T {
        let given = self.tenancy.given();
        let written = self.written.borrow().clone();
        judged(Place {
            given: &given,
            written: &written,
            dir: &self.dir,
            home: &self.home,
        })
    }
}

impl Opening {
    /// Reads the disk.
    pub(crate) fn of(place: &Place<'_>) -> Result<Opening, Refusal> {
        let Place {
            given,
            written,
            dir,
            home,
        } = place;
        if given.has(Capability::Shell) {
            return Ok(Opening::Whole);
        }
        let own = real(dir)?.ok_or_else(|| {
            Refusal::new(reason::WRONG_STATE, "the placement has no folder here yet")
        })?;
        let is_no_link =
            |folder: &Folder| fs::canonicalize(&folder.path).is_ok_and(|real| real == folder.path);
        let given_here = (given.folders.iter())
            .map(|folder| Folder {
                path: PathBuf::from(&folder.path),
                writable: folder.writable,
            })
            .filter(is_no_link);
        let system = sandbox::system().read.into_iter();
        let kept = node_home::kept_here(home, |why| {
            tracing::warn!(
                target: super::TARGET,
                event = "kept_unread",
                %why,
                "where nodes keep their keys on this computer was not read whole, so what is there is not left out of what a command is shown"
            );
        });
        Ok(Opening::Within(Within {
            own,
            writes_its_own: given.has(Capability::Confined),
            given: given_here.collect(),
            written: (*written).clone(),
            system: system
                .flat_map(|path| [fs::canonicalize(&path).ok(), Some(path)])
                .flatten()
                .collect(),
            kept,
        }))
    }

    /// The system's folders as a command reads them.
    pub(crate) fn system(&self) -> Vec<PathBuf> {
        let folders = sandbox::system().read;
        match self {
            Opening::Whole => folders,
            Opening::Within(within) => (folders.into_iter())
                .flat_map(|folder| within.without_the_kept(folder))
                .collect(),
        }
    }

    /// One path a program asks to be opened, none where nothing stands there.
    pub(crate) fn opened(&self, path: &Path, writable: bool) -> Result<Option<Let>, Refusal> {
        if !path.is_absolute() {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                format!("a path opened to an env is absolute, not {path:?}"),
            ));
        }
        let Some(real) = real(path)? else {
            return Ok(None);
        };
        let (named, told) = match self {
            Opening::Whole => (path.to_owned(), vec![path.to_owned()]),
            Opening::Within(within) => {
                within.judged(path, &real, writable)?;
                let is_the_systems = !writable && within.is_the_systems(path);
                let named = match is_the_systems && !within.written.is_on_the_way_to(path) {
                    true => path.to_owned(),
                    false => real.clone(),
                };
                (named.clone(), within.without_the_kept(named))
            }
        };
        let leads_to = Folder {
            path: real,
            writable,
        };
        Ok(Some(Let {
            leads_to,
            named,
            told,
        }))
    }

    /// What `steps` read beside the folders `operators` opened to every run of this computer, which a run has whole.
    pub(crate) fn read_by(&self, steps: &Steps, operators: &[PathBuf]) -> Result<Read, Refusal> {
        let mut shown = Vec::new();
        let mut read = |path: &str| {
            let path = Path::new(path);
            let unread = |at| Toolchain {
                at,
                read: Vec::new(),
            };
            if let Some(at) = in_one_of(operators, path) {
                return Ok::<_, Refusal>(unread(at));
            }
            let Some(Let {
                leads_to,
                named,
                told,
            }) = self.opened(path, false)?
            else {
                return Ok(unread(path.to_owned()));
            };
            shown.push(leads_to);
            Ok(Toolchain {
                at: named,
                read: told,
            })
        };
        let mut folders = Vec::new();
        for path in &steps.read {
            folders.extend(read(path)?.read);
        }
        let mut toolchains = BTreeMap::new();
        for (name, path) in &steps.toolchains {
            toolchains.insert(name.clone(), read(path)?);
        }
        if steps.read.is_empty() {
            folders = self.system();
        }
        Ok(Read {
            folders,
            toolchains,
            shown: Shown::of_a_run(shown),
        })
    }

    /// Whether these may stay open to what was started with them.
    fn holds(&self, folders: &[Folder]) -> bool {
        (folders.iter()).all(|folder| self.opened(&folder.path, folder.writable).is_ok())
    }

    /// The name of an env's folder in the placement's, as far as it names one of the program's own.
    pub(crate) fn names_an_env(&self, folder: &Path) -> bool {
        let mut names = folder.components();
        let first = names.next().map(|name| name.as_os_str());
        let is_its_own = first.is_some_and(|name| !process::is_the_halos(name));
        let may_be_swapped = matches!(
            self,
            Opening::Within(Within {
                writes_its_own: true,
                ..
            })
        );
        is_its_own && (!may_be_swapped || names.next().is_none())
    }
}

impl Within {
    fn judged(&self, asked: &Path, real: &Path, writable: bool) -> Result<(), Refusal> {
        let no = |why: &str| {
            let leads_to = match asked == real {
                true => String::new(),
                false => format!(" leads to {}, which", real.display()),
            };
            let asked = asked.display();
            Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("{asked}{leads_to} {why}"),
            ))
        };
        if let Ok(inside) = real.strip_prefix(&self.own) {
            let first = inside.components().next().map(|name| name.as_os_str());
            let holds_the_halos = first.is_none_or(process::is_the_halos);
            return match holds_the_halos || self.writes_its_own {
                true => no(
                    "is where the halo keeps the program's commands and secrets, and each command has its own folder there",
                ),
                false => Ok(()),
            };
        }
        if self.kept.iter().any(|kept| real.starts_with(kept)) {
            return no("is what a node keeps on this computer, which no command is shown");
        }
        // A command that writes there could put a link in the place of what was judged before a sandbox opens it.
        if self.written.holds(real) {
            return no(
                "lies in a folder that commands on this computer may write, which is opened whole or not at all",
            );
        }
        if !writable && self.is_the_systems(real) {
            return Ok(());
        }
        let holds =
            |folder: &Folder| real.starts_with(&folder.path) && (folder.writable || !writable);
        match self.given.iter().any(holds) {
            true => Ok(()),
            false => no(
                "is in none of the folders this computer's owner opened to the program, each of which counts by a path with no link in it",
            ),
        }
    }

    fn is_the_systems(&self, path: &Path) -> bool {
        self.system.iter().any(|folder| path.starts_with(folder))
    }

    /// `path`, or all it holds beside what nodes and halos keep in it.
    fn without_the_kept(&self, path: PathBuf) -> Vec<PathBuf> {
        let real = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let hides = |kept: &PathBuf| real.starts_with(kept);
        if self.kept.iter().any(hides) && !real.starts_with(&self.own) {
            return Vec::new();
        }
        let holds_one = (self.kept.iter()).any(|kept| kept.starts_with(&real) && *kept != real);
        let is_opened_whole = !holds_one || real.starts_with(&self.own);
        if is_opened_whole {
            return vec![path];
        }
        let Ok(entries) = fs::read_dir(&real) else {
            return Vec::new();
        };
        // A link leads to what is opened where it lies, or to what was not asked for.
        (entries.flatten())
            .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink()))
            .flat_map(|entry| self.without_the_kept(entry.path()))
            .collect()
    }
}

/// Where `path` leads by the name one of `folders` has, none where it leads into none of them.
fn in_one_of(folders: &[PathBuf], path: &Path) -> Option<PathBuf> {
    let real = fs::canonicalize(path).ok()?;
    folders.iter().find_map(|folder| {
        let inside = (real.strip_prefix(fs::canonicalize(folder).ok()?)).ok()?;
        Some(folder.components().chain(inside.components()).collect())
    })
}

/// Where a path leads, none where nothing stands there.
fn real(path: &Path) -> Result<Option<PathBuf>, Refusal> {
    match fs::canonicalize(path) {
        Ok(real) => Ok(Some(real)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("{}: {error}", path.display()),
        )),
    }
}
