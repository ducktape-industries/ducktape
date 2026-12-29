//! What an introducer does for whoever links to it beside passing introductions on: it takes the cards
//! computers hand in of their networks, answers who looks a network up, and carries links to a computer
//! whose card it holds, so many at once and so many bytes each: past that many, the one it carried
//! longest gives way. It reads nothing of what it carries.

use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use finding::{Answer, Ask, Registry, Signed, Taken, Telling, Turned};
use futures::future::Either;
use light::Header;
use tokio::sync::oneshot;

use crate::asking;
use crate::links::{Carried, Links, Older};
use crate::transport::Transport as _;

/// What a stream ends with once its link took as many bytes as one may, or gave way to a later one.
pub const LET_GO: u32 = 1;
/// How many bytes one link takes, both ways together. A way into a network takes under 200 KB, and
/// a wait for its owner's yes about 1 KB a block, so this is some two hours of that at a block a second.
pub const BYTES_A_LINK: u64 = 8 << 20;

const PIECE: usize = 16 << 10;
/// Any number of asks as long as a card alone are read at once. A longer one may hold a whole block
/// for each step, so of those only so many are: past them the link the first came over is hung up on,
/// and its computer dials anew.
const SHORT: usize = 128 << 10;
const LONG_AT_ONCE: usize = 4;

/// Puts what the registry says on the disk, before whoever changed it is answered.
pub type Keep = Box<dyn Fn(&Taken) -> io::Result<()> + Send + Sync>;

pub struct Introducer {
    pub registry: Registry,
    pub keep: Keep,
    pub carries: Carries,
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
            older: Box::new(|_, _| {}),
        }
    }
}

/// How many links an introducer carries at once, and how many bytes one may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carries {
    pub at_once: usize,
    pub bytes_each: u64,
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
    long: Places,
    tellings: AtomicU64,
}

impl Desk {
    pub(crate) fn at(links: &Arc<Links>, registry: Registry, keep: Keep, carries: Carries) -> Desk {
        Desk {
            links: Arc::downgrade(links),
            registry: Mutex::new(registry),
            keep,
            carrying: Places::of(carries.at_once),
            bytes_each: carries.bytes_each,
            long: Places::of(LONG_AT_ONCE),
            tellings: AtomicU64::new(0),
        }
    }

    pub(crate) async fn serving(self, links: Arc<Links>) {
        let desk = Arc::new(self);
        while let Some((from, stream)) = links.accept().await {
            links.runs(desk.clone().serves(from, stream));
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
            passed_between(stream, computer, self.bytes_each, self.carrying.take()).await;
        }
    }

    /// Answers one ask after another until the stream ends or carries a link.
    async fn answers(
        &self,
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
                Some(Ask::Carried) | None => Answer::Not(Turned::Unread),
            };
            asking::tell(stream, &answer).await?;
        }
        Ok(None)
    }

    fn registers(&self, by: Telling, from: &PublicKey, card: Signed, steps: Vec<Header>) -> Answer {
        let mut registry = self.registry();
        let (answer, taken) = registry.register(by, from.as_ref(), card, steps);
        if taken == Taken::default() {
            return answer;
        }
        match (self.keep)(&taken) {
            Ok(()) => answer,
            Err(error) => {
                tracing::error!(target: "ducktape::halo", event = "network_unkept", %from, %error, "the introducer could not keep what a computer told of its network");
                registry.left(by);
                Answer::Not(Turned::Unkept)
            }
        }
    }

    async fn reaches(&self, network: &[u8; 32], computer: &[u8]) -> Result<Carried, Turned> {
        if self.carrying.at_once == 0 {
            return Err(Turned::Uncarried);
        }
        if !self.registry().holds(network, computer) {
            return Err(Turned::Away);
        }
        let links = self.links.upgrade().ok_or(Turned::Away)?;
        let computer = PublicKey::decode(Copying(computer)).map_err(|_| Turned::Away)?;
        let mut computer = links.open_if_linked(&computer).await.ok_or(Turned::Away)?;
        let begun = asking::tell(&mut computer, &Ask::Carried).await;
        begun.map_err(|_| Turned::Away)?;
        Ok(computer)
    }
}

/// How one way of a carried link ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Passed {
    Over,
    LetGo,
}

async fn passed_between(mut one: Carried, mut other: Carried, most: u64, mut place: Place<'_>) {
    let left = AtomicU64::new(most);
    let ended = {
        let there = passed(&mut one.recv, &mut other.send, &left);
        let back = passed(&mut other.recv, &mut one.send, &left);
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
    left: &AtomicU64,
) -> Passed {
    while let Ok(Some(piece)) = from.read_chunk(PIECE, true).await {
        let bytes = piece.bytes.len() as u64;
        let takes = |left: u64| left.checked_sub(bytes);
        let within = left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, takes);
        if within.is_err() {
            return Passed::LetGo;
        }
        if to.write_chunk(piece.bytes).await.is_err() {
            return Passed::Over;
        }
    }
    Passed::Over
}
