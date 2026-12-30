//! What an introducer does for whoever links to it beside passing introductions on: it takes the cards
//! computers hand in of their networks, answers who looks a network up, and carries links to a computer
//! whose card it holds, so many at once and so many bytes each: past that many, the one it carried
//! longest gives way. Once all of them took a day's bytes no other begins before the next day (UTC),
//! though the introducer starts again, and everything else goes on. It reads nothing of what it carries.
//! For a browser it carries nothing: it brings the offer to the computer and the answer back, and tells
//! the computer where the browser's checks to this introducer come from, which it neither passes on nor
//! answers.

use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use finding::{Answer, Ask, Genesis, Registry, Signed, Taken, Telling, Turned};
#[cfg(feature = "browsers")]
use finding::{MOST_OFFERED, Met, Offered};
use futures::future::Either;
use light::Header;
use tokio::sync::oneshot;

use crate::asking;
#[cfg(feature = "browsers")]
use crate::browsers::{ADDRESSES, Calls, name_given};
use crate::links::{Carried, Links, Older};
#[cfg(feature = "browsers")]
use crate::transport::Ends as _;
use crate::transport::Transport as _;

/// What a stream ends with once its link took as many bytes as one may, or gave way to a later one.
pub const LET_GO: u32 = 1;
/// How many bytes one link takes, both ways together. A way into a network takes under 200 KB, and
/// a wait for its owner's yes about 1 KB a block, so this is some two hours of that at a block a second.
pub const BYTES_A_LINK: u64 = 8 << 20;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How far the bytes on the disk are ahead of those taken, each time they are written.
const AHEAD: u64 = 1 << 20;
const PIECE: usize = 16 << 10;
/// Any number of asks as long as a card alone are read at once. A longer one may hold a whole block
/// for each step, so of those only so many are: past them the link the first came over is hung up on,
/// and its computer dials anew.
const SHORT: usize = 128 << 10;
const LONG_AT_ONCE: usize = 4;
/// How many computers that answered a browser are told at once where it is seen. It takes a second each,
/// and past that many the one that waits longest gives way.
#[cfg(feature = "browsers")]
const MEETING_AT_ONCE: usize = 256;

/// Puts what the registry says on the disk, before whoever changed it is answered.
pub type Keep = Box<dyn Fn(&Taken) -> io::Result<()> + Send + Sync>;

/// Puts on the disk what carried links took of a day, before they took it.
pub type KeepSpent = Box<dyn Fn(Spent) -> io::Result<()> + Send + Sync>;

/// The bytes carried links took of a day, which goes by its number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spent {
    pub day: u64,
    pub bytes: u64,
}

pub struct Introducer {
    pub registry: Registry,
    pub keep: Keep,
    pub carries: Carries,
    /// As the disk has it from the last run.
    pub spent: Spent,
    pub keep_spent: KeepSpent,
    pub older: Older,
}

#[cfg(feature = "sim")]
impl Introducer {
    /// One whose networks are forgotten as it stops.
    pub fn unkept(carries: Carries) -> Introducer {
        Introducer {
            registry: Registry::restored([], usize::MAX),
            keep: Box::new(|_| Ok(())),
            carries,
            spent: Spent::default(),
            keep_spent: Box::new(|_| Ok(())),
            older: Box::new(|_| {}),
        }
    }
}

/// How many links an introducer carries at once, how many bytes one may take, and past how many bytes
/// of a day no other begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carries {
    pub at_once: usize,
    pub bytes_each: u64,
    pub bytes_a_day: u64,
}

/// The day it is (UTC), by its number, and how long it goes on.
pub fn today() -> (u64, Duration) {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let since = since.unwrap_or_default().as_secs();
    let day = DAY.as_secs();
    (since / day, Duration::from_secs(day - since % day))
}

/// Places for so many at once: past that many, whoever took one longest ago gives it up.
struct Places {
    at_once: usize,
    takers: Mutex<Takers>,
}

/// By number as they came. Whoever gives way hears it by the end of its sender.
#[derive(Default)]
struct Takers {
    last: u64,
    here: BTreeMap<u64, oneshot::Sender<()>>,
}

struct Place<'a> {
    of: &'a Places,
    number: u64,
    gives_way: oneshot::Receiver<()>,
}

impl Places {
    fn of(at_once: usize) -> Places {
        Places {
            at_once,
            takers: Mutex::default(),
        }
    }

    fn takers(&self) -> MutexGuard<'_, Takers> {
        self.takers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self) -> Place<'_> {
        let (taker, gives_way) = oneshot::channel();
        let mut takers = self.takers();
        takers.last += 1;
        let number = takers.last;
        takers.here.insert(number, taker);
        while takers.here.len() > self.at_once {
            takers.here.pop_first();
        }
        Place {
            of: self,
            number,
            gives_way,
        }
    }
}

impl Place<'_> {
    /// What `work` comes to, or none once the place went to somebody else.
    async fn holds<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        futures::pin_mut!(work);
        match futures::future::select(work, &mut self.gives_way).await {
            Either::Left((done, _)) => Some(done),
            Either::Right(_) => None,
        }
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.of.takers().here.remove(&self.number);
    }
}

pub(crate) struct Desk {
    links: Weak<Links>,
    registry: Mutex<Registry>,
    keep: Keep,
    carrying: Places,
    bytes_each: u64,
    day: Budget,
    long: Places,
    #[cfg(feature = "browsers")]
    meeting: Places,
    tellings: AtomicU64,
}

impl Desk {
    pub(crate) fn at(
        links: &Arc<Links>,
        registry: Registry,
        keep: Keep,
        carries: Carries,
        day: Budget,
    ) -> Desk {
        Desk {
            links: Arc::downgrade(links),
            registry: Mutex::new(registry),
            keep,
            carrying: Places::of(carries.at_once),
            bytes_each: carries.bytes_each,
            day,
            long: Places::of(LONG_AT_ONCE),
            #[cfg(feature = "browsers")]
            meeting: Places::of(MEETING_AT_ONCE),
            tellings: AtomicU64::new(0),
        }
    }

    pub(crate) async fn serving(self, links: Arc<Links>) {
        let desk = Arc::new(self);
        let goes_on = desk.dawns();
        links.runs(desk.clone().days(goes_on));
        while let Some((from, stream)) = links.accept().await {
            links.runs(desk.clone().serves(from, stream));
        }
    }

    /// Begins the day it is, and says how long that goes on.
    fn dawns(&self) -> Duration {
        let (day, goes_on) = today();
        self.day.dawns(day);
        let mut registry = self.registry();
        let taken = registry.dawns(day);
        self.kept(&taken);
        goes_on
    }

    async fn days(self: Arc<Self>, mut goes_on: Duration) {
        loop {
            tokio::time::sleep(goes_on).await;
            goes_on = self.dawns();
        }
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn serves(self: Arc<Self>, from: PublicKey, mut stream: Carried) {
        let by = self.tellings.fetch_add(1, Ordering::Relaxed);
        let answered = self.answers(by, &from, &mut stream).await;
        self.registry().left(by);
        if let Ok(Some(computer)) = answered {
            let meter = Meter {
                left: AtomicU64::new(self.bytes_each),
                day: &self.day,
            };
            passed_between(stream, computer, &meter, self.carrying.take()).await;
        }
    }

    /// Answers one ask after another until the stream ends or carries a link.
    async fn answers(
        self: &Arc<Self>,
        by: Telling,
        from: &PublicKey,
        stream: &mut Carried,
    ) -> io::Result<Option<Carried>> {
        while let Some(length) = asking::length(stream).await? {
            let said = asking::said::<Ask>(stream, length);
            let said = match length > SHORT {
                true => self.long.take().holds(said).await,
                false => Some(said.await),
            };
            let Some(said) = said else {
                stream.hang_up();
                return Err(io::ErrorKind::ResourceBusy.into());
            };
            let answer = match said? {
                Some(Ask::Register { card, steps }) => self.registers(by, from, card, steps),
                Some(Ask::Forget { network, steps }) => self.forgets(from, &network, steps),
                Some(Ask::Find { network, since }) => self.registry().find(&network, since),
                Some(Ask::Carry { network, computer }) => {
                    match self.reaches(&network, &computer).await {
                        Ok(computer) => {
                            asking::tell(stream, &Answer::Carrying).await?;
                            return Ok(Some(computer));
                        }
                        Err(turned) => Answer::Not(turned),
                    }
                }
                #[cfg(feature = "browsers")]
                Some(Ask::Meet {
                    network,
                    computer,
                    offered,
                }) => match self.brings(&network, &computer, offered).await {
                    Ok(met) => Answer::Met(met),
                    Err(turned) => Answer::Not(turned),
                },
                _ => Answer::Not(Turned::Unread),
            };
            asking::tell(stream, &answer).await?;
        }
        Ok(None)
    }

    fn registers(&self, by: Telling, from: &PublicKey, card: Signed, steps: Vec<Header>) -> Answer {
        let mut registry = self.registry();
        let (answer, taken) = registry.register(by, from.as_ref(), card, steps);
        match self.kept(&taken) {
            true => answer,
            false => {
                registry.left(by);
                Answer::Not(Turned::Unkept)
            }
        }
    }

    fn forgets(&self, from: &PublicKey, network: &Genesis, steps: Vec<Header>) -> Answer {
        let mut registry = self.registry();
        let (answer, taken) = registry.forget(from.as_ref(), network, steps);
        match self.kept(&taken) {
            true => answer,
            false => Answer::Not(Turned::Unkept),
        }
    }

    fn kept(&self, taken: &Taken) -> bool {
        if *taken == Taken::default() {
            return true;
        }
        let kept = (self.keep)(taken);
        if let Err(error) = &kept {
            tracing::error!(target: "ducktape::halo", event = "network_unkept", %error, "the introducer could not write what changed of the networks it keeps");
        }
        kept.is_ok()
    }

    async fn reaches(&self, network: &[u8; 32], computer: &[u8]) -> Result<Carried, Turned> {
        let carries = self.carrying.at_once > 0 && !self.day.is_spent();
        if !carries {
            return Err(Turned::Uncarried);
        }
        let mut computer = self.opens(network, computer).await?;
        let begun = asking::tell(&mut computer, &Ask::Carried).await;
        begun.map_err(|_| Turned::Away)?;
        Ok(computer)
    }

    /// A stream to a computer whose card stands here.
    async fn opens(&self, network: &[u8; 32], computer: &[u8]) -> Result<Carried, Turned> {
        if !self.registry().holds(network, computer) {
            return Err(Turned::Away);
        }
        let links = self.links.upgrade().ok_or(Turned::Away)?;
        let computer = PublicKey::decode(Copying(computer)).map_err(|_| Turned::Away)?;
        links.open_if_linked(&computer).await.ok_or(Turned::Away)
    }
}

#[cfg(feature = "browsers")]
impl Desk {
    /// Brings a browser's offer to a computer and its answer back, and from then on tells the computer
    /// where whoever calls the name in that answer is seen.
    async fn brings(
        self: &Arc<Self>,
        network: &[u8; 32],
        computer: &[u8],
        offered: Offered,
    ) -> Result<Met, Turned> {
        let is_long = abi::encode(&offered).len() > MOST_OFFERED;
        if is_long {
            let sentence = format!("the offer is longer than {MOST_OFFERED} bytes");
            return Err(Turned::Unmet(sentence));
        }
        let away = |_| Turned::Away;
        let mut computer = self.opens(network, computer).await?;
        let offer = Ask::Offered(offered);
        asking::tell(&mut computer, &offer).await.map_err(away)?;
        let length = asking::length(&mut computer).await.map_err(away)?;
        let length = length.ok_or(Turned::Unheard)?;
        if length > MOST_OFFERED {
            let sentence = format!("its answer is longer than {MOST_OFFERED} bytes");
            return Err(Turned::Unmet(sentence));
        }
        let answer = asking::said::<Answer>(&mut computer, length).await;
        let met = match answer.map_err(away)? {
            Some(Answer::Met(met)) => met,
            Some(Answer::Not(turned)) => return Err(turned),
            _ => return Err(Turned::Unheard),
        };
        let links = self.links.upgrade().ok_or(Turned::Away)?;
        let name = name_given(&met.answer).unwrap_or_default();
        let calls = links.browsers().called(name);
        let calls = calls.map_err(|taken| Turned::Unmet(taken.to_string()))?;
        links.runs(self.clone().tells(calls, computer));
        Ok(met)
    }

    /// Tells a computer each address the browser calls from, until it needs to hear no more or this one's
    /// place goes to a later one.
    async fn tells(self: Arc<Self>, mut calls: Calls, mut computer: Carried) {
        let let_go = computer.ended();
        let telling = async {
            let mut told = Vec::new();
            while let Some(at) = calls.seen().await {
                let is_news = !told.contains(&at) && told.len() < ADDRESSES;
                if !is_news {
                    continue;
                }
                told.push(at);
                if asking::tell(&mut computer, &Ask::Seen { at })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        };
        let mut place = self.meeting.take();
        futures::pin_mut!(let_go, telling);
        place.holds(futures::future::select(let_go, telling)).await;
    }
}

/// How one way of a carried link ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Passed {
    Over,
    LetGo,
}

/// What all carried links together may take of a day.
pub(crate) struct Budget {
    most: u64,
    keep: KeepSpent,
    today: Mutex<Today>,
}

struct Today {
    day: u64,
    taken: u64,
    /// What the disk has them at, never less than they took.
    kept: u64,
}

impl Budget {
    pub(crate) fn of(most: u64, spent: Spent, keep: KeepSpent) -> Budget {
        Budget {
            most,
            keep,
            today: Mutex::new(Today {
                day: spent.day,
                taken: spent.bytes,
                kept: spent.bytes,
            }),
        }
    }

    fn today(&self) -> MutexGuard<'_, Today> {
        self.today.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_spent(&self) -> bool {
        self.today().taken >= self.most
    }

    fn dawns(&self, day: u64) {
        let mut today = self.today();
        let is_another = today.day != day;
        if is_another {
            *today = Today {
                day,
                taken: 0,
                kept: 0,
            };
        }
    }

    fn takes(&self, bytes: u64) {
        let mut today = self.today();
        let was_spent = today.taken >= self.most;
        today.taken = today.taken.saturating_add(bytes);
        let is_past_the_disk = today.taken > today.kept;
        if is_past_the_disk {
            self.keeps(&mut today);
        }
        let is_the_last = !was_spent && today.taken >= self.most;
        if is_the_last {
            tracing::warn!(target: "ducktape::halo", event = "day_spent", bytes = self.most, "carried links took the bytes of a day, so no other begins before midnight UTC; everything else goes on");
        }
    }

    /// Puts the day on the disk ahead of what was taken of it. A day that cannot be kept is spent.
    fn keeps(&self, today: &mut Today) {
        let ahead = Spent {
            day: today.day,
            bytes: today.taken.saturating_add(AHEAD),
        };
        today.kept = ahead.bytes;
        if let Err(error) = (self.keep)(ahead) {
            tracing::error!(target: "ducktape::halo", event = "day_unkept", %error, "what carried links took today could not be written, so no other begins before midnight UTC");
            *today = Today {
                day: today.day,
                taken: today.taken.max(self.most),
                kept: u64::MAX,
            };
        }
    }
}

/// What one carried link may still take, both ways together, each byte of it the day's too.
struct Meter<'a> {
    left: AtomicU64,
    day: &'a Budget,
}

impl Meter<'_> {
    fn takes(&self, bytes: u64) -> bool {
        let rest = |left: u64| left.checked_sub(bytes);
        let within = self
            .left
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, rest);
        let is_within = within.is_ok();
        if is_within {
            self.day.takes(bytes);
        }
        is_within
    }
}

async fn passed_between(
    mut one: Carried,
    mut other: Carried,
    meter: &Meter<'_>,
    mut place: Place<'_>,
) {
    let ended = {
        let there = passed(&mut one.recv, &mut other.send, meter);
        let back = passed(&mut other.recv, &mut one.send, meter);
        futures::pin_mut!(there, back);
        match place.holds(futures::future::select(there, back)).await {
            Some(Either::Left((ended, _)) | Either::Right((ended, _))) => ended,
            None => Passed::LetGo,
        }
    };
    if ended == Passed::LetGo {
        for send in [&mut one.send, &mut other.send] {
            let _ = send.reset(LET_GO.into());
        }
    }
}

async fn passed(
    from: &mut quinn::RecvStream,
    to: &mut quinn::SendStream,
    meter: &Meter<'_>,
) -> Passed {
    while let Ok(Some(piece)) = from.read_chunk(PIECE, true).await {
        if !meter.takes(piece.bytes.len() as u64) {
            return Passed::LetGo;
        }
        if to.write_chunk(piece.bytes).await.is_err() {
            return Passed::Over;
        }
    }
    Passed::Over
}
