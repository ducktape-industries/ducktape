//! The sessions role's list as this node last read it, in pages: a page is read again only once a
//! block changed something it was answered from, and what comes of it is the sessions that changed.
use std::collections::BTreeMap;

use abi::session::{Row, Session};
use host::{ReadSet, Written};

pub(super) const PAGE: u32 = 64;

/// A page as the role answered it at the height `at`, with what it was answered from.
pub(super) struct Answered {
    pub at: u64,
    pub reads: ReadSet,
    pub rows: Vec<(Session, Row)>,
}

/// The sessions after the one it is kept by, up to `through` or, with none, to the list's end.
struct Page {
    through: Option<Session>,
    rows: BTreeMap<Session, Row>,
    read: Option<(u64, ReadSet)>,
}

pub(super) struct Listing {
    heard: Option<u64>,
    pages: BTreeMap<Option<Session>, Page>,
}

impl Listing {
    pub(super) fn new() -> Listing {
        let whole = Page {
            through: None,
            rows: BTreeMap::new(),
            read: None,
        };
        Listing {
            heard: None,
            pages: BTreeMap::from([(None, whole)]),
        }
    }

    pub(super) fn wrote(&mut self, height: u64, written: &Written) {
        let follows = self.heard.and_then(|heard| heard.checked_add(1)) == Some(height);
        self.heard = Some(height);
        for page in self.pages.values_mut() {
            page.read = page.read.take().filter(|(at, reads)| {
                let read_since = *at >= height;
                let untouched = follows && !reads.touched(written);
                read_since || untouched
            });
        }
    }

    pub(super) fn forget(&mut self) {
        for page in self.pages.values_mut() {
            page.read = None;
        }
    }

    pub(super) fn unread(&self) -> Option<Option<Session>> {
        self.pages
            .iter()
            .find(|(_, page)| page.read.is_none())
            .map(|(after, _)| after.clone())
    }

    pub(super) fn takes(
        &mut self,
        after: Option<Session>,
        answered: Answered,
    ) -> Vec<(Session, Row)> {
        let Some(page) = self.pages.remove(&after) else {
            return Vec::new();
        };
        let Answered { at, reads, rows } = answered;
        let full = rows.len() >= PAGE as usize;
        let last = rows
            .last()
            .filter(|_| full)
            .map(|(session, _)| session.clone());
        let through = match (last, page.through.clone()) {
            (Some(last), Some(through)) => Some(last.min(through)),
            (Some(last), None) => Some(last),
            (None, through) => through,
        };
        let within = |session: &Session| through.as_ref().is_none_or(|through| session <= through);
        let rows: BTreeMap<Session, Row> = rows
            .into_iter()
            .filter(|(session, _)| within(session))
            .collect();
        let (mut before, rest): (BTreeMap<_, _>, BTreeMap<_, _>) = page
            .rows
            .into_iter()
            .partition(|(session, _)| within(session));
        let mut changed = Vec::new();
        for (session, row) in &rows {
            let stands = before.remove(session).as_ref() == Some(row);
            if !stands {
                changed.push((session.clone(), row.clone()));
            }
        }
        let gone = before
            .into_iter()
            .map(|(session, row)| (session, Row { ended: true, ..row }));
        changed.extend(gone);
        if through != page.through {
            let unread = Page {
                through: page.through,
                rows: rest,
                read: None,
            };
            self.pages.insert(through.clone(), unread);
        }
        let read = Page {
            through,
            rows,
            read: Some((at, reads)),
        };
        self.pages.insert(after, read);
        changed
    }
}
