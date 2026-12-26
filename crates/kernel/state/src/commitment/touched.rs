//! Which of a commitment's files were touched since somebody last asked. Every file is made,
//! written and removed through `Partitions`, which says so here, so whoever keeps a copy of the
//! files looks at none it has already.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Touched {
    /// Nobody had asked before, or a partition went whole.
    #[default]
    Any,
    /// The files made, written or removed, by their paths in the runtime's directory.
    Only(BTreeSet<PathBuf>),
}

#[derive(Clone, Default)]
pub(crate) struct Touches(Arc<Mutex<Touched>>);

impl Touches {
    fn since(&self) -> MutexGuard<'_, Touched> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn touch(&self, file: &Path) {
        let mut since = self.since();
        let Touched::Only(files) = &mut *since else {
            return;
        };
        if !files.contains(file) {
            files.insert(file.to_owned());
        }
    }

    pub(crate) fn taken(&self) -> Touched {
        std::mem::replace(&mut *self.since(), Touched::Only(BTreeSet::new()))
    }

    pub(crate) fn forget(&self) {
        *self.since() = Touched::Any;
    }
}
