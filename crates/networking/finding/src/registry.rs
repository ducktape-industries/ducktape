//! The networks an introducer knows, by the whole digest of their first block. Which computers run
//! each, and how that set changed, is kept until one of them has it forgotten, or none of them came for
//! `REMEMBERED_DAYS`; the cards of the computers connected now are held until each leaves. It reads and
//! writes nothing: whoever runs it keeps what `Taken` says and tells it of each day.
use std::cmp::Reverse;
use std::collections::BTreeMap;

use abi::role::halo::REMEMBERED_DAYS;
use borsh::{BorshDeserialize, BorshSerialize};
use ducklink::ChainId;
use light::{Header, Refused, SetDigest, Stood, Trust};
use stored::Stored;

use crate::asks::{Answer, Named, Turned};
use crate::card::{Card, Signed};
use crate::goes_by::Found;

const MOST_IN_A_CARD: usize = 64 << 10;
/// A network's place, however little of it is in use: nobody makes room for what another grows by.
const MOST_KEPT: usize = 1 << 20;
const LEAST_SALT: usize = 4;
const OUTGROWN: &str = "its network has more computers than an introducer keeps of one";

pub type Genesis = [u8; 32];

/// One stream a computer hands its cards in over, by the number whoever serves it gave it. The newest
/// card stands while the stream does.
pub type Telling = u64;

/// A change of a network's computers, and the set it led to.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct Step {
    header: Header,
    reached: Trust,
}

/// A network as an introducer keeps it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Entry {
    genesis: Genesis,
    /// The earliest set still kept.
    earliest: Trust,
    steps: Vec<Step>,
    came: u64,
    /// Zero until an operator entered the network, and then the greater the later.
    entered: u64,
    /// The last day a computer of it was connected.
    seen: u64,
}

#[derive(Debug)]
struct Connected {
    computer: Vec<u8>,
    signed: Signed,
    set: SetDigest,
    stood: Stood,
}

#[derive(Debug)]
struct Network {
    entry: Entry,
    here: BTreeMap<Telling, Connected>,
}

/// What a computer, an operator or a new day changed: what is to be on the disk before the answer
/// goes out.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Taken {
    pub keep: Vec<Entry>,
    pub drop: Vec<Genesis>,
}

#[derive(Debug)]
pub struct Registry {
    networks: BTreeMap<Genesis, Network>,
    told_by: BTreeMap<Telling, Genesis>,
    places: usize,
    came: u64,
    entered: u64,
    today: u64,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("a network has at least one computer, and names none twice")]
pub struct Unentered;

impl Stored for Entry {
    const RECORD: &'static str = "a network an introducer keeps";
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let seated = self.seated();
        write!(f, "{} {}", seated.network, abi::hex(&self.genesis))?;
        for computer in &seated.validators {
            write!(f, "\ncomputer {}", abi::hex(computer))?;
        }
        Ok(())
    }
}

impl Entry {
    pub fn genesis(&self) -> &Genesis {
        &self.genesis
    }

    pub fn id(&self) -> Option<ChainId> {
        ChainId::of(&self.earliest.network, &self.genesis)
    }

    /// The computers that run the network now, as far as this introducer was told.
    pub fn seated(&self) -> &Trust {
        let newest = self.steps.last().map(|step| &step.reached);
        newest.unwrap_or(&self.earliest)
    }

    /// Whether an operator entered it, on the word of the people who run it.
    pub fn is_entered(&self) -> bool {
        self.entered > 0
    }

    /// Among networks of one id, the least is the one the id opens.
    fn standing(&self) -> (Reverse<u64>, u64) {
        (Reverse(self.entered), self.came)
    }

    /// Follows the steps on from the newest set. True where one led to another set, refused where that
    /// set takes more than a network's place.
    fn follow(&mut self, steps: Vec<Header>) -> Result<bool, Turned> {
        let before = self.steps.len();
        for header in steps {
            let reached = match self.seated().accept(&header) {
                Ok((reached, _)) => reached,
                Err(Refused::Earlier { .. }) => continue,
                Err(_) => break,
            };
            if reached.set() != self.seated().set() {
                self.steps.push(Step { header, reached });
            }
        }
        let moved = self.steps.len() > before;
        self.forget_past_its_place();
        let outgrown = moved && size(self) > MOST_KEPT;
        match outgrown {
            true => Err(Turned::Unfit(OUTGROWN.into())),
            false => Ok(moved),
        }
    }

    fn forget_past_its_place(&mut self) {
        let mut held = size(self);
        let mut earliest = size(&self.earliest);
        let mut forgotten = 0;
        for step in &self.steps {
            if held <= MOST_KEPT {
                break;
            }
            let reached = size(&step.reached);
            held = held + reached - earliest - size(step);
            earliest = reached;
            forgotten += 1;
        }
        if let Some(last) = self.steps.drain(..forgotten).next_back() {
            self.earliest = last.reached;
        }
    }

    /// The set whose digest is given and what changed since, or all that is kept where the set is not
    /// among it.
    fn since(&self, set: SetDigest) -> (Trust, Vec<Header>) {
        let at = self
            .steps
            .iter()
            .rposition(|step| step.reached.set() == set);
        let (from, after) = match at {
            Some(at) => (&self.steps[at].reached, at + 1),
            None => (&self.earliest, 0),
        };
        let steps = self.steps[after..].iter().map(|step| step.header.clone());
        (from.clone(), steps.collect())
    }
}

fn size<T: BorshSerialize>(value: &T) -> usize {
    abi::encode(value).len()
}

impl Network {
    fn of(entry: Entry) -> Network {
        Network {
            entry,
            here: BTreeMap::new(),
        }
    }

    /// The card that stood last, of the computers that run the network now.
    fn newest(&self) -> Option<&Signed> {
        let set = self.entry.seated().set();
        let current = self.here.values().filter(|connected| connected.set == set);
        let newest = current.max_by_key(|connected| connected.stood)?;
        Some(&newest.signed)
    }
}

impl Registry {
    /// The networks kept on the disk, and how many that registered themselves may be kept: with none,
    /// no network registers itself.
    pub fn restored(kept: impl IntoIterator<Item = Entry>, places: usize) -> Registry {
        let networks: BTreeMap<Genesis, Network> = kept
            .into_iter()
            .map(|entry| (entry.genesis, Network::of(entry)))
            .collect();
        let last =
            |of: fn(&Entry) -> u64| networks.values().map(|network| of(&network.entry)).max();
        Registry {
            came: last(|entry| entry.came).unwrap_or(0),
            entered: last(|entry| entry.entered).unwrap_or(0),
            networks,
            told_by: BTreeMap::new(),
            places,
            today: 0,
        }
    }

    /// A day began, by its number: a network with a computer connected is seen on it too, and one that
    /// had none for `REMEMBERED_DAYS` goes.
    pub fn dawns(&mut self, today: u64) -> Taken {
        self.today = today;
        let mut taken = Taken::default();
        self.networks.retain(|genesis, network| {
            let entry = &mut network.entry;
            let seen = match network.here.is_empty() {
                true => entry.seen,
                false => today,
            };
            let is_kept = today.saturating_sub(seen) <= REMEMBERED_DAYS;
            if !is_kept {
                taken.drop.push(*genesis);
                return false;
            }
            if entry.seen != seen {
                entry.seen = seen;
                taken.keep.push(entry.clone());
            }
            true
        });
        taken
    }

    pub fn networks(&self) -> impl Iterator<Item = &Entry> {
        self.networks.values().map(|network| &network.entry)
    }

    /// An operator's word for which computers run a network, in place of what was held of it. Its id
    /// opens it before any other network that begins with the same characters.
    pub fn enter(&mut self, genesis: Genesis, seated: Trust) -> Result<Taken, Unentered> {
        let validators = light::seated(&seated.validators).map_err(|_| Unentered)?;
        self.entered += 1;
        let came = self.networks.get(&genesis).map(|held| held.entry.came);
        let entry = Entry {
            genesis,
            earliest: Trust {
                validators,
                ..seated
            },
            steps: Vec::new(),
            came: came.unwrap_or(self.came + 1),
            entered: self.entered,
            seen: self.today,
        };
        Ok(self.keep(entry))
    }

    /// A card a computer of a network handed in over a link of its own key.
    pub fn register(
        &mut self,
        by: Telling,
        from: &[u8],
        signed: Signed,
        steps: Vec<Header>,
    ) -> (Answer, Taken) {
        let read = match size(&signed) > MOST_IN_A_CARD {
            true => Err(Turned::Unfit("the card is too long".into())),
            false => signed
                .read()
                .map_err(|unfit| Turned::Unfit(unfit.to_string())),
        };
        let card = match read {
            Ok(card) => card,
            Err(turned) => return refused(turned),
        };
        if card.computer != from {
            return refused(Turned::Unfit("the card is another computer's".into()));
        }
        let genesis = card.founding.genesis();
        let Some(mut entry) = self.held_or_begun(genesis, &card) else {
            return refused(Turned::Unentered);
        };
        let has_no_place = self.places == 0 && !entry.is_entered();
        if has_no_place {
            return refused(Turned::KeepsNone);
        }
        let new = !self.networks.contains_key(&genesis);
        let sent = !steps.is_empty();
        let moved = match entry.follow(steps) {
            Ok(moved) => moved,
            Err(turned) => return refused(turned),
        };
        let seated = entry.seated().clone();
        let set = seated.set();
        let changed = new || moved;
        let mut taken = match changed {
            true => self.keep(entry),
            false => Taken::default(),
        };
        if set != card.seated.set() {
            let led_nowhere = sent && !moved;
            let answer = match led_nowhere {
                true => Answer::Not(Turned::Unfollowed),
                false => Answer::Behind { set },
            };
            return (answer, taken);
        }
        let stood = match card.stood(&seated) {
            Ok(stood) => stood,
            Err(refused) => return (Answer::Not(Turned::Unfit(refused.to_string())), taken),
        };
        let connected = Connected {
            computer: card.computer,
            signed,
            set,
            stood,
        };
        self.connects(by, genesis, connected);
        if let Some(seen) = self.first_seen_today(&genesis) {
            taken.keep = vec![seen];
        }
        (Answer::Registered, taken)
    }

    /// What a computer asked over a link of its own key: that nothing is kept of its network. Any that
    /// runs the network now may say so, and how far its steps led is kept for the next. One not known
    /// here is dropped all the same: an earlier ask may have failed at the disk.
    pub fn forget(
        &mut self,
        from: &[u8],
        genesis: &Genesis,
        steps: Vec<Header>,
    ) -> (Answer, Taken) {
        let gone = Taken {
            keep: Vec::new(),
            drop: vec![*genesis],
        };
        let Some(held) = self.networks.get(genesis) else {
            return (Answer::Forgotten, gone);
        };
        let mut entry = held.entry.clone();
        let sent = !steps.is_empty();
        let moved = match entry.follow(steps) {
            Ok(moved) => moved,
            Err(turned) => return refused(turned),
        };
        let seated = entry.seated();
        let runs_it = seated.validators.iter().any(|computer| computer == from);
        if runs_it {
            self.networks.remove(genesis);
            return (Answer::Forgotten, gone);
        }
        let led_nowhere = sent && !moved;
        if led_nowhere {
            return refused(Turned::Unfollowed);
        }
        let behind = Answer::Behind { set: seated.set() };
        match moved {
            true => (behind, self.keep(entry)),
            false => (behind, Taken::default()),
        }
    }

    pub fn find(&self, network: &Named, since: Option<SetDigest>) -> Answer {
        let Some(network) = self.named(network) else {
            return Answer::Not(Turned::Unknown);
        };
        let Some(card) = network.newest() else {
            return Answer::Not(Turned::Away);
        };
        let entry = &network.entry;
        let (since, steps) = match since {
            Some(set) => entry.since(set),
            None => (entry.seated().clone(), Vec::new()),
        };
        Answer::Found(Found {
            card: card.clone(),
            since,
            steps,
        })
    }

    /// Whether a computer of that network is connected here, by its own card.
    pub fn holds(&self, genesis: &Genesis, computer: &[u8]) -> bool {
        let network = self.networks.get(genesis);
        let mut here = network
            .into_iter()
            .flat_map(|network| network.here.values());
        here.any(|connected| connected.computer == computer)
    }

    pub fn left(&mut self, by: Telling) {
        let network = self.told_by.remove(&by);
        if let Some(network) = network.and_then(|genesis| self.networks.get_mut(&genesis)) {
            network.here.remove(&by);
        }
    }

    fn connects(&mut self, by: Telling, genesis: Genesis, connected: Connected) {
        self.left(by);
        if let Some(network) = self.networks.get_mut(&genesis) {
            network.here.insert(by, connected);
            self.told_by.insert(by, genesis);
        }
    }

    /// The network as it is to be kept, where no computer of it was seen earlier today.
    fn first_seen_today(&mut self, genesis: &Genesis) -> Option<Entry> {
        let today = self.today;
        let entry = &mut self.networks.get_mut(genesis)?.entry;
        let seen = std::mem::replace(&mut entry.seen, today);
        (seen != today).then(|| entry.clone())
    }

    fn named(&self, network: &Named) -> Option<&Network> {
        let (label, salt) = match network {
            Named::Whole(genesis) => return self.networks.get(genesis),
            Named::Id { label, salt } => (label, salt),
        };
        if salt.len() < LEAST_SALT {
            return None;
        }
        let mut first = Genesis::default();
        first.get_mut(..salt.len())?.copy_from_slice(salt);
        self.networks
            .range(first..)
            .take_while(|(genesis, _)| genesis.starts_with(salt))
            .map(|(_, network)| network)
            .filter(|network| network.entry.earliest.network == *label)
            .min_by_key(|network| network.entry.standing())
    }

    fn held_or_begun(&self, genesis: Genesis, card: &Card) -> Option<Entry> {
        if let Some(held) = self.networks.get(&genesis) {
            return Some(held.entry.clone());
        }
        Some(Entry {
            genesis,
            earliest: card.founding.first_seated()?,
            steps: Vec::new(),
            came: self.came + 1,
            entered: 0,
            seen: self.today,
        })
    }

    /// The networks a newcomer that registers itself takes the place of: the last to have done so,
    /// connected or not. So whoever floods the introducer drives out its own, and nobody who came
    /// before. One kept already has its place, and one an operator enters takes nobody's.
    fn gives_way_to(&self, entry: &Entry) -> Vec<Genesis> {
        let keeps_its_place = entry.is_entered() || self.networks.contains_key(&entry.genesis);
        if keeps_its_place {
            return Vec::new();
        }
        let of_their_own = self.networks().filter(|kept| !kept.is_entered());
        let mut of_their_own: Vec<&Entry> = of_their_own.collect();
        of_their_own.sort_unstable_by_key(|kept| kept.came);
        let stay = self.places.saturating_sub(1);
        let gone = of_their_own.into_iter().skip(stay);
        gone.map(|kept| kept.genesis).collect()
    }

    fn keep(&mut self, entry: Entry) -> Taken {
        let gone = self.gives_way_to(&entry);
        for genesis in &gone {
            self.networks.remove(genesis);
        }
        self.came = self.came.max(entry.came);
        let genesis = entry.genesis;
        let mut kept = Network::of(entry.clone());
        if let Some(held) = self.networks.remove(&genesis) {
            kept.here = held.here;
        }
        self.networks.insert(genesis, kept);
        Taken {
            keep: vec![entry],
            drop: gone,
        }
    }
}

fn refused(turned: Turned) -> (Answer, Taken) {
    (Answer::Not(turned), Taken::default())
}

#[cfg(test)]
mod tests;
