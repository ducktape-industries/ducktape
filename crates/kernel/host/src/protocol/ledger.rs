//! Reconcile the authenticated start with a particular ledger. Recovery follows only links
//! back to the trusted decision. A running node already checked the previous link. A ledger
//! founded before a founding wrote its start takes the import its validators vote as it is written.
use abi::protocol::{
    Adoption, CORES, Core, LATEST, START, Start, TURNS, Turns, change_key, core_key,
};
use abi::web::{WEB, Web};
use state::{View, Writes};

use super::{Activation, Error, Founding, Result, Schedule, Settlement, Verified};
use crate::{NETWORK, RECENT, bound, corrupt, namespace, network_of, program_id, roles_of};

/// The newest protocol version the validators' vote decided, from the block that recorded it, and
/// the core the vote adopted for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Voted {
    pub version: u64,
    pub core: Option<Core>,
    pub turns: Option<Turns>,
}

pub(crate) struct Protocol {
    pub(crate) genesis: [u8; 32],
    pub(crate) start: Start,
    pub(crate) schedule: Schedule,
    point: Option<Settlement>,
    unrecorded: bool,
}

impl Protocol {
    pub(crate) fn created(founding: Founding) -> Self {
        Self {
            genesis: founding.genesis,
            schedule: Schedule::initial(Activation {
                from: 0,
                version: founding.version,
            }),
            start: Start::Created(founding),
            point: None,
            unrecorded: false,
        }
    }

    pub(crate) fn recover(
        view: &View<'_>,
        height: u64,
        verified: Option<&Verified>,
    ) -> Result<Self> {
        let place = place(view)?;
        let row = view.get(&place, START.as_bytes())?;
        let (start, point, pin) = match verified {
            Some(proof) => {
                let origin = proof.origin();
                let name = match &proof.fork {
                    Some(fork) => {
                        let hash = view.get(NETWORK, namespace::FORK)?;
                        if height < fork.tip.height || hash.as_deref() != Some(fork.hash.as_slice())
                        {
                            return Err(Error::ProtocolHistory);
                        }
                        &fork.child
                    }
                    None => &origin.trust.network,
                };
                let same = network_of(view)? == name.as_bytes() && place == origin.place;
                if !same {
                    return Err(Error::ProtocolHistory);
                }
                let written = row.as_deref().filter(|_| proof.unrecorded());
                match written {
                    None => (proof.start().clone(), proof.settlement(), proof.latest()),
                    Some(row) => {
                        let start = imported(row, height)?;
                        let first = start.first().ok_or(Error::ProtocolHistory)?;
                        let founded_with = proof.start().first();
                        let latest = proof.latest();
                        let pin = match Some(latest) == founded_with {
                            true => first,
                            false => latest,
                        };
                        (start, None, pin)
                    }
                }
            }
            None => {
                let bytes = row.as_deref().ok_or(Error::ProtocolHistory)?;
                let Start::Created(founding) = abi::decode(bytes).map_err(corrupt)? else {
                    return Err(Error::ProtocolHistory);
                };
                let start = Start::Created(founding);
                let first = start.first().ok_or(Error::ProtocolHistory)?;
                (start, None, first)
            }
        };
        let founding = verified.map_or(&start, Verified::start).founding();
        if founding.epoch_length != epoch_length(view)? {
            return Err(Error::ProtocolHistory);
        }
        let first = start.first().ok_or(Error::ProtocolHistory)?;
        let length = start.founding().epoch_length;
        let fork = verified.and_then(|v| v.fork.as_ref());
        let genesis = fork.map_or(founding.genesis, |f| f.hash);
        let mut ledger = Self {
            genesis,
            start,
            point,
            schedule: Schedule::initial(first),
            unrecorded: verified.is_some_and(Verified::unrecorded),
        };
        if let Some(frozen) = fork.and_then(|f| f.frozen) {
            if row.is_some() || latest(view, &place)?.is_some() {
                return Err(Error::ProtocolHistory);
            }
            ledger.schedule.frozen = Some(frozen);
            return Ok(ledger);
        }
        ledger.check_start(row.as_deref(), height)?;
        ledger.schedule = linked(first, pin, latest(view, &place)?, height, length, |from| {
            change(view, &place, from)
        })?;
        ledger.schedule.execution(height)?;
        Ok(ledger)
    }

    fn check_start(&self, row: Option<&[u8]>, height: u64) -> Result<()> {
        let unwritten = match self.start {
            Start::Created(_) => self.unrecorded,
            Start::Imported { at, .. } => height < at,
        };
        let expected = (!unwritten).then(|| abi::encode(&self.start));
        if row != expected.as_deref() {
            return Err(Error::ProtocolHistory);
        }
        Ok(())
    }

    pub(crate) fn reconcile(
        &self,
        view: &View<'_>,
        height: u64,
        root: impl FnOnce() -> Result<[u8; 32]>,
    ) -> Result<()> {
        let Some(point) = self.point else {
            return Ok(());
        };
        let expected = if height == point.close {
            if root()? != point.root {
                return Err(Error::ProtocolHistory);
            }
            point.parent
        } else if height == point.close + 1 {
            point.opening
        } else {
            return Ok(());
        };
        let id = view
            .get(RECENT, &namespace::height(height))?
            .ok_or(Error::ProtocolHistory)?;
        if id != abi::encode(&expected) {
            return Err(Error::ProtocolHistory);
        }
        Ok(())
    }

    fn begins(&mut self, view: &View<'_>, height: u64, writes: &Writes) -> Result<()> {
        let start = START.as_bytes();
        let awaits_it = self.unrecorded && matches!(self.start, Start::Created(_));
        let mut written = writes.programs.values();
        let arrives = awaits_it && written.any(|rows| rows.contains_key(start));
        if !arrives {
            return Ok(());
        }
        let Some(row) = view.get(&place(view)?, start)? else {
            return Ok(());
        };
        self.start = imported(&row, height)?;
        let first = self.start.first().ok_or(Error::ProtocolHistory)?;
        self.schedule = Schedule::initial(first);
        Ok(())
    }

    pub(crate) fn advance(
        &mut self,
        view: &View<'_>,
        height: u64,
        closes: bool,
        writes: &Writes,
    ) -> Result<()> {
        if self.schedule.frozen.is_some() {
            return Ok(());
        }
        self.begins(view, height, writes)?;
        let decides = matches!(self.start, Start::Imported { at, .. } if at == height);
        if !closes && !decides {
            return Ok(());
        }
        let place = place(view)?;
        self.check_start(view.get(&place, START.as_bytes())?.as_deref(), height)?;
        if closes {
            let first = self.start.first().ok_or(Error::ProtocolHistory)?;
            let head = latest(view, &place)?;
            let current = self.schedule.next;
            if head != (current != first).then_some(current.from) {
                self.schedule = linked(
                    first,
                    current,
                    head,
                    height,
                    self.start.founding().epoch_length,
                    |from| change(view, &place, from),
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn voted(&self, view: &View<'_>) -> Result<Option<Voted>> {
        if self.schedule.frozen.is_some() {
            return Ok(None);
        }
        let place = place(view)?;
        let version = match latest(view, &place)? {
            Some(from) => change(view, &place, from)?.upgrade.next.version,
            None => self.start.first().ok_or(Error::ProtocolHistory)?.version,
        };
        let core = view
            .get(&place, &core_key(version))?
            .map(|value| abi::decode(&value).map_err(corrupt))
            .transpose()?;
        let turns = view.get(&place, TURNS.as_bytes())?;
        let turns = turns.and_then(|row| abi::open::read::<Turns>(&row));
        let turns = turns.filter(|turns| turns.version == version);
        Ok(Some(Voted {
            version,
            core,
            turns,
        }))
    }

    pub(crate) fn activations(&self) -> Result<namespace::Activations> {
        if self.unrecorded {
            return Ok(namespace::Activations::default());
        }
        let first = self.start.first().ok_or(Error::ProtocolHistory)?;
        match &self.start {
            Start::Created(_) => Ok(namespace::Activations::default()),
            Start::Imported { proposal, .. } => Ok(match self.schedule.frozen {
                Some(height) => namespace::Activations::frozen(&proposal.history, height),
                None => namespace::Activations::until(&proposal.history, first.from),
            }),
        }
    }
}

pub(super) fn place(view: &View<'_>) -> Result<String> {
    let roles = roles_of(view)?;
    let validator = bound(&roles, abi::role::VALIDATORS)?;
    Ok(view
        .get(NETWORK, &namespace::place(validator))?
        .map(program_id)
        .transpose()?
        .unwrap_or_else(|| validator.clone()))
}

pub(super) fn epoch_length(view: &View<'_>) -> Result<u64> {
    let row = view.get(NETWORK, namespace::EPOCH_LENGTH)?;
    let length: u64 = abi::decode(&row.ok_or(Error::ProtocolHistory)?).map_err(corrupt)?;
    match length {
        0 => Err(Error::ProtocolHistory),
        length => Ok(length),
    }
}

pub(super) fn start(view: &View<'_>, place: &str) -> Result<Option<Start>> {
    view.get(place, START.as_bytes())?
        .map(|row| abi::decode(&row).map_err(corrupt))
        .transpose()
}

fn imported(row: &[u8], height: u64) -> Result<Start> {
    match abi::decode(row).map_err(corrupt)? {
        start @ Start::Imported { at, .. } if at <= height => Ok(start),
        _ => Err(Error::ProtocolHistory),
    }
}

fn latest(view: &View<'_>, place: &str) -> Result<Option<u64>> {
    view.get(place, LATEST.as_bytes())?
        .map(|value| abi::decode(&value).map_err(corrupt))
        .transpose()
}

pub(crate) fn adopts_core(view: &View<'_>, writes: &Writes) -> Result<bool> {
    let place = place(view)?;
    let Some(written) = writes.programs.get(&place) else {
        return Ok(false);
    };
    let adopts = [CORES.as_bytes(), TURNS.as_bytes()];
    let mut keys = written.keys();
    Ok(keys.any(|key| adopts.iter().any(|row| key.starts_with(row))))
}

pub(crate) fn adopted_web(view: &View<'_>) -> Result<Option<abi::open::Open<Web>>> {
    let place = place(view)?;
    Ok(view
        .get(&place, WEB.as_bytes())?
        .map(abi::open::Open::carried))
}

pub(crate) fn adopts_web(view: &View<'_>, writes: &Writes) -> Result<bool> {
    let place = place(view)?;
    let written = writes.programs.get(&place);
    Ok(written.is_some_and(|written| written.contains_key(WEB.as_bytes())))
}

fn change(view: &View<'_>, place: &str, from: u64) -> Result<Adoption> {
    let bytes = view
        .get(place, &change_key(from))?
        .ok_or(Error::ProtocolHistory)?;
    abi::decode(&bytes).map_err(corrupt)
}

fn linked(
    first: Activation,
    pin: Activation,
    latest: Option<u64>,
    height: u64,
    length: u64,
    mut read: impl FnMut(u64) -> Result<Adoption>,
) -> Result<Schedule> {
    let Some(from) = latest else {
        if first != pin {
            return Err(Error::ProtocolHistory);
        }
        return Ok(Schedule::initial(first));
    };
    let head = read(from)?;
    let schedule = Schedule::following(first, head, length)?;
    if schedule.next.from != from || head.at > height {
        return Err(Error::ProtocolHistory);
    }
    let mut cursor = schedule.next;
    let mut adoption = head;
    while cursor != pin {
        cursor = adoption.upgrade.previous;
        if cursor == first || cursor.from < pin.from {
            break;
        }
        adoption = read(cursor.from)?;
        let older = Schedule::following(first, adoption, length)?;
        if older.next != cursor {
            return Err(Error::ProtocolHistory);
        }
    }
    if cursor != pin {
        return Err(Error::ProtocolHistory);
    }
    Ok(schedule)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use abi::{BlobId, Roles};
    use state::{Overlay, Storage};

    use super::*;
    use abi::protocol::Upgrade;

    #[test]
    fn the_web_app_a_vote_adopted_is_read_and_heard_at_the_place_the_validators_program_has() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut overlay = Overlay::default();
        let roles: Roles = [(abi::role::VALIDATORS, "validators-now")]
            .into_iter()
            .collect();
        overlay.set(NETWORK, namespace::ROLES.to_vec(), abi::encode(&roles));
        overlay.set(
            NETWORK,
            namespace::place("validators-now"),
            b"valset".to_vec(),
        );
        assert_eq!(
            adopted_web(&View::new(&storage, vec![&overlay])).unwrap(),
            None
        );
        let web = Web {
            archive: BlobId::Sha256([2; 32]),
            before: Some(BlobId::Sha256([1; 32])),
        };
        let grown = [abi::encode(&web), abi::encode(&7u64)].concat();
        overlay.set("valset", WEB.as_bytes().to_vec(), grown);
        let view = View::new(&storage, vec![&overlay]);
        let named = adopted_web(&view).unwrap().unwrap();
        assert_eq!(named.read(), Some(web));
        let wrote = |program: &str, key: &str| {
            let written = BTreeMap::from([(key.as_bytes().to_vec(), Some(Vec::new()))]);
            let writes = Writes {
                programs: BTreeMap::from([(program.to_owned(), written)]),
                local: BTreeMap::new(),
            };
            adopts_web(&view, &writes).unwrap()
        };
        assert!(wrote("valset", WEB));
        assert!(!wrote("valset", LATEST));
        assert!(!wrote("chat", WEB));
    }

    #[test]
    fn inherited_history_changes_at_the_decision_not_the_network_name() {
        use crate::protocol::{CURRENT, Execution, History};
        use abi::protocol::Import;

        let start = Start::Imported {
            at: 2,
            proposal: Box::new(Import {
                network: b"sample".to_vec(),
                founding: Founding {
                    genesis: [1; 32],
                    epoch_length: 4,
                    version: CURRENT,
                },
                requested: 10,
                history: History {
                    reads: Some(1),
                    layout: Some(3),
                    ..History::default()
                },
            }),
        };
        let first = start.first().unwrap();
        let mut ledger = Protocol {
            start,
            schedule: Schedule::initial(first),
            point: None,
            genesis: [1; 32],
            unrecorded: false,
        };
        let row = abi::encode(&ledger.start);
        ledger.check_start(None, 1).unwrap();
        assert!(ledger.check_start(Some(&row), 1).is_err());
        assert!(ledger.check_start(None, 2).is_err());
        ledger.check_start(Some(&row), 2).unwrap();
        let history = ledger.activations().unwrap();
        assert_eq!(history.layout_from, 3);
        assert_eq!(crate::deepest_nesting(history.measured_depth_from, 9), 8);
        assert_eq!(ledger.schedule.execution(9).unwrap(), Execution::Historical);
        assert_eq!(
            ledger.schedule.execution(10).unwrap(),
            Execution::Version(CURRENT)
        );
        assert_eq!(
            crate::deepest_nesting(history.measured_depth_from, 10),
            crate::MAX_DEPTH
        );
        ledger.schedule.frozen = Some(1);
        let history = ledger.activations().unwrap();
        assert_eq!(history.reads_from, 1);
        assert!(history.layout_from > 10);
        assert_eq!(
            ledger.schedule.execution(10).unwrap(),
            Execution::Historical
        );
        assert_eq!(crate::deepest_nesting(history.measured_depth_from, 10), 8);
    }

    #[test]
    fn every_successor_links_to_the_trusted_head() {
        let first = Activation {
            from: 0,
            version: 2,
        };
        let middle = Activation {
            from: 5,
            version: 3,
        };
        let latest = Activation {
            from: 9,
            version: 4,
        };
        let read = |from| match from {
            5 => Ok(Adoption {
                at: 1,
                upgrade: Upgrade {
                    previous: first,
                    next: middle,
                },
            }),
            9 => Ok(Adoption {
                at: 6,
                upgrade: Upgrade {
                    previous: middle,
                    next: latest,
                },
            }),
            _ => Err(Error::ProtocolHistory),
        };
        for pin in [first, middle, latest] {
            let schedule = linked(first, pin, Some(9), 7, 4, read).unwrap();
            assert_eq!(schedule.next, latest);
            assert_eq!(schedule.active, Some(middle));
        }
        assert!(linked(first, first, Some(9), 5, 4, read).is_err());
        assert!(linked(first, latest, Some(5), 7, 4, read).is_err());
        assert!(linked(first, middle, None, 7, 4, read).is_err());
        assert!(
            linked(first, first, Some(9), 7, 4, |from| {
                let mut adoption = read(from)?;
                if from == 5 {
                    adoption.upgrade.next.version += 1;
                }
                Ok(adoption)
            })
            .is_err()
        );
    }
}
