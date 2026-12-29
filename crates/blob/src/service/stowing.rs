// How a node keeps the bodies no block reads: it asks each listed storage to have them, lets go of
// one once enough do, tells them which custodies are over, and brings back what it is to have again. A
// validator's also finds the next page of older blobs to stow. Work waits for a block, never on a timer.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::stowed::Unstowed;
use abi::{BlobHeader, BlobId};
use halo::{Class, Medium};
use tokio::sync::Notify;
use tokio::task::{JoinError, JoinSet};

use super::{Due, Inner, Kinded, Missed, Says};
use crate::contract::storage::{
    Ask, Kept, Label, PAGE, Page, SAID, Storage, Storages, Stowing as Pass,
};
use crate::stows::{Rule, Stows};

/// How many bodies a node brings back at once.
pub(super) const BROUGHT_AT_ONCE: usize = 8;

/// Blobs to look at with the kinds their holders said, the header of each body this node has, and
/// where the look goes on.
type Headed = (
    Vec<(BlobId, Vec<String>)>,
    Vec<Option<BlobHeader>>,
    Option<BlobId>,
);

/// The next page of blobs the network is still to stow, as this node found it: `sure` where every
/// member told it of each body it left out, and the frame that says the page once it sent one.
struct Ready {
    page: Page,
    id: BlobId,
    sure: bool,
    posted: Option<Vec<u8>>,
}

/// The page this node is to say, and the one a block last had it say to these validators.
#[derive(Default)]
struct Word {
    ready: Option<Ready>,
    said: Option<BlobId>,
    validators: Vec<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct Stowing {
    bell: Notify,
    /// Whether there is something new to ask, and not only answers to weigh.
    anew: AtomicBool,
    /// Rings as this node hears its network go on.
    went_on: Notify,
    word: Mutex<Word>,
    /// The storage that gave a body last.
    gave: Mutex<Option<Label>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Stowing {
    /// Something changed that a storage may be asked about.
    pub(super) fn anew(&self) {
        self.anew.store(true, Ordering::Release);
        self.bell.notify_one();
    }

    /// This node still hears its network: what a storage did not answer is asked of it again.
    pub(super) fn went_on(&self) {
        self.went_on.notify_waiters();
    }

    pub(super) fn gave(&self, storage: Label) {
        *locked(&self.gave) = Some(storage);
    }

    /// In the order they are listed but for the one that gave a body last, so one that hangs has a
    /// reader wait for it once and not at each body.
    pub(super) fn last_giver_first(&self, mut storages: Vec<Storage>) -> Vec<Storage> {
        let gave = *locked(&self.gave);
        storages.sort_by_key(|storage| Some(storage.label) != gave);
        storages
    }

    /// The network stowed a page, or has another to stow.
    pub(super) fn moved(&self) {
        *locked(&self.word) = Word::default();
    }

    pub(super) fn posted(&self, page: &Page, frame: Vec<u8>) {
        let mut word = locked(&self.word);
        if let Some(ready) = word.ready.as_mut().filter(|ready| ready.page == *page) {
            ready.posted = Some(frame);
        }
    }

    /// A block has a validator say the page of this id. Answers whether this node is to look anew:
    /// what another found otherwise may have changed since this node looked.
    pub(super) fn heard(&self, by_this_node: bool, page: BlobId) -> bool {
        let mut word = locked(&self.word);
        if by_this_node {
            word.said = Some(page);
            let unsaid = word.ready.as_mut().filter(|ready| ready.id != page);
            if let Some(ready) = unsaid {
                ready.posted = None;
            }
            return false;
        }
        let otherwise = word.ready.as_ref().is_some_and(|ready| ready.id != page);
        if otherwise {
            word.ready = None;
        }
        otherwise
    }

    /// The page this node is to say, until a block has it said to the validators there are: once one
    /// left, what the others said may be enough, which the blobs program counts as one says it.
    pub(super) fn due(&self, validators: &[Vec<u8>]) -> Option<Due> {
        let mut word = locked(&self.word);
        if word.validators != validators {
            word.validators = validators.to_vec();
            let said = word.said.take();
            let landed = word.ready.as_mut().filter(|ready| Some(ready.id) == said);
            if let Some(ready) = landed {
                ready.posted = None;
            }
        }
        let ready = word.ready.as_ref();
        let ready = ready.filter(|ready| Some(ready.id) != word.said)?;
        Some(Due {
            says: Says::Stow(ready.page.clone()),
            posted: ready.posted.clone(),
        })
    }
}

/// What runs beside the weighing, each at most once at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Job {
    Ask(Label),
    BringBack,
    Ready,
}

/// How a job ended: with nothing left that it could do, or with work a storage or a member that may
/// have a body did not answer for. Bringing back goes on after the body it rests at, or from the first
/// one again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Done,
    Rests { after: Option<BlobId> },
}

/// The jobs that run, each with whether something new came for it meanwhile, and those that rest
/// until this node hears its network go on.
#[derive(Default)]
pub(super) struct Jobs {
    running: BTreeMap<Job, bool>,
    pub(super) resting: BTreeSet<Job>,
    pub(super) tasks: JoinSet<(Job, Ended)>,
    bring_back: bool,
    brought_after: Option<BlobId>,
}

impl Jobs {
    pub(super) fn anew<M: Medium>(&mut self, inner: &Arc<Inner<M>>, network: &Storages) {
        for (storage, _) in network.listed() {
            self.start(inner, network, Job::Ask(storage.label));
        }
        self.start(inner, network, Job::Ready);
        self.bring_back = true;
        self.bring_back(inner, network);
    }

    pub(super) fn go_on<M: Medium>(&mut self, inner: &Arc<Inner<M>>, network: &Storages) {
        for job in std::mem::take(&mut self.resting) {
            match job {
                Job::BringBack => self.bring_back = true,
                Job::Ask(_) | Job::Ready => self.start(inner, network, job),
            }
        }
        self.bring_back(inner, network);
    }

    /// A body storages have is let go of, not brought back: so they are asked first.
    fn bring_back<M: Medium>(&mut self, inner: &Arc<Inner<M>>, network: &Storages) {
        let asking = self.running.keys().any(|job| matches!(job, Job::Ask(_)));
        if self.bring_back && !asking {
            self.bring_back = false;
            self.start(inner, network, Job::BringBack);
        }
    }

    fn start<M: Medium>(&mut self, inner: &Arc<Inner<M>>, network: &Storages, job: Job) {
        if let Some(again) = self.running.get_mut(&job) {
            *again = true;
            return;
        }
        self.running.insert(job, false);
        self.resting.remove(&job);
        let inner = inner.clone();
        let mut listed = network.listed().into_iter().map(|(storage, _)| storage);
        let storage = listed.find(|storage| job == Job::Ask(storage.label));
        let pass = network.pass();
        let brought_after = self.brought_after;
        self.tasks.spawn(async move {
            let ended = match (job, storage) {
                (Job::Ask(_), Some(storage)) => inner.fill(&storage).await,
                (Job::Ask(_), None) => Ended::Done,
                (Job::BringBack, _) => inner.bring_back(brought_after).await,
                (Job::Ready, _) => {
                    inner.get_ready(pass).await;
                    Ended::Done
                }
            };
            (job, ended)
        });
    }

    pub(super) fn ended<M: Medium>(
        &mut self,
        inner: &Arc<Inner<M>>,
        network: &Storages,
        ended: Result<(Job, Ended), JoinError>,
    ) {
        let Ok((job, ended)) = ended else {
            return;
        };
        if let (Job::BringBack, Ended::Rests { after }) = (job, ended) {
            self.brought_after = after;
        }
        let again = self.running.remove(&job) == Some(true);
        if again {
            self.start(inner, network, job);
        } else if ended != Ended::Done {
            self.resting.insert(job);
        }
        self.bring_back(inner, network);
    }
}

pub(super) async fn weighing<M: Medium>(inner: Arc<Inner<M>>) {
    let mut jobs = Jobs::default();
    let mut network = None;
    loop {
        tokio::select! {
            () = inner.stowing.bell.notified() => {
                let anew = inner.stowing.anew.swap(false, Ordering::AcqRel);
                if anew {
                    network = inner.network().await;
                }
                let Some(network) = &network else {
                    continue;
                };
                if let Err(why) = inner.weigh(network).await {
                    tracing::warn!(target: "ducktape::blob", event = "blobs_unweighed", %why, "a node did not go through the bodies no block reads");
                }
                if anew {
                    jobs.anew(&inner, network);
                }
            }
            () = inner.stowing.went_on.notified(), if !jobs.resting.is_empty() => {
                if let Some(network) = &network {
                    jobs.go_on(&inner, network);
                }
            }
            Some(ended) = jobs.tasks.join_next() => {
                if let Some(network) = &network {
                    jobs.ended(&inner, network, ended);
                }
            }
        }
    }
}

impl<M: Medium> Inner<M> {
    fn stows(&self) -> &Arc<Stows> {
        self.store.stows()
    }

    /// The storages of the network, once it had one.
    async fn network(&self) -> Option<Storages> {
        let network = self.looked(|places| places.storages()).await;
        network.ok().filter(|network| network.stowing.is_some())
    }

    pub(super) async fn weigh(self: &Arc<Self>, network: &Storages) -> Result<(), String> {
        while self.walk().await? {}
        let rule = Rule {
            listed: (network.listed().iter())
                .map(|(storage, _)| storage.label)
                .collect(),
            copies: network.copies,
        };
        loop {
            let (inner, rule) = (self.clone(), rule.clone());
            let more = move || inner.weigh_a_page(&rule);
            let more = tokio::task::spawn_blocking(more).await;
            if !more.map_err(|error| error.to_string())?? {
                return Ok(());
            }
        }
    }

    /// Goes one page on through the state's rosters, where this node was not told of a block: true
    /// while there is more. A page counts only where no block was told since the one it is read at.
    async fn walk(self: &Arc<Self>) -> Result<bool, String> {
        let unread = |error: crate::Error| error.to_string();
        let Some(after) = self.stows().walk().map_err(unread)? else {
            return Ok(false);
        };
        let mut applied = self.applied.subscribe();
        applied.mark_unchanged();
        let page = self.looked(move |places| places.walked(after)).await?;
        let walked = (self.stows())
            .walked(after, page.height, &page.stowed, page.last)
            .map_err(unread)?;
        if !walked {
            let _ = applied.changed().await;
        }
        Ok(true)
    }

    fn weigh_a_page(&self, rule: &Rule) -> Result<bool, String> {
        let unread = |error: crate::Error| error.to_string();
        let places = self.places.get().ok_or("the node only starts")?;
        let mut page = self.stows().unweighed(PAGE).map_err(unread)?;
        if page.rows.is_empty() {
            return Ok(false);
        }
        let mut over = Vec::new();
        for (id, row) in &page.rows {
            let (height, stowed) = places.stowed(id)?;
            let kept = Kept {
                id: *id,
                since: row.since,
            };
            let ended = row.since <= height && !kept.stands(stowed.as_ref());
            over.extend(ended.then_some(kept));
        }
        self.stows().ended(&over).map_err(unread)?;
        let let_go = (self.stows())
            .weigh(&mut page, rule, |id| self.store.has(id))
            .map_err(unread)?;
        let height = self.stows().height().map_err(unread)?.unwrap_or_default();
        (self.store.retention())
            .keep(&let_go, height)
            .map_err(unread)?;
        self.stows().weighed(&page).map_err(unread)?;
        Ok(true)
    }

    /// Tells a storage every custody that is over, then asks it to have every body it did not say
    /// it has. It rests at the first ask it does not answer, until this node hears its network go on.
    pub(super) async fn fill(self: &Arc<Self>, storage: &Storage) -> Ended {
        let rested = async {
            self.drop_from(storage).await?;
            self.have_at(storage).await
        };
        let unanswered = rested.await.err();
        let kept = self.stows().answered(&storage.label, unanswered.as_deref());
        match (kept, &unanswered) {
            (Ok(true), Some(why)) => {
                tracing::warn!(target: "ducktape::blob", event = "storage_unanswered", storage = %storage.name, %why, "a storage did not answer this node, which asks it again at each block")
            }
            (Ok(true), None) => {
                tracing::info!(target: "ducktape::blob", event = "storage_answers", storage = %storage.name, "a storage answers this node again")
            }
            (Ok(false), _) => {}
            (Err(error), _) => {
                tracing::warn!(target: "ducktape::blob", event = "storage_unkept", %error, "what a storage answered was not kept")
            }
        }
        match unanswered {
            Some(_) => Ended::Rests { after: None },
            None => Ended::Done,
        }
    }

    async fn drop_from(&self, storage: &Storage) -> Result<(), String> {
        let unread = |error: crate::Error| error.to_string();
        let mut after = None;
        loop {
            let blobs = (self.stows())
                .over(&storage.label, after.as_ref(), PAGE)
                .map_err(unread)?;
            let Some(last) = blobs.last() else {
                return Ok(());
            };
            after = Some(*last);
            let seen = self.stows().height().map_err(unread)?.unwrap_or_default();
            let ask = Ask::Drop {
                seen,
                blobs: blobs.clone(),
            };
            let said = self.each_of(storage, &ask, blobs.len()).await?;
            let dropped = as_asked(&blobs, &said);
            (self.stows())
                .dropped(&storage.label, &dropped)
                .map_err(unread)?;
        }
    }

    async fn have_at(&self, storage: &Storage) -> Result<(), String> {
        let unread = |error: crate::Error| error.to_string();
        let mut after = None;
        loop {
            let blobs = (self.stows())
                .lacked(&storage.label, after.as_ref(), PAGE)
                .map_err(unread)?;
            let Some(last) = blobs.last() else {
                return Ok(());
            };
            after = Some(last.id);
            let seen = self.stows().height().map_err(unread)?.unwrap_or_default();
            let ask = Ask::Have {
                seen,
                blobs: blobs.clone(),
            };
            let said = self.each_of(storage, &ask, blobs.len()).await?;
            for (blob, why) in blobs.iter().zip(&said) {
                if let Some(why) = why {
                    tracing::warn!(target: "ducktape::blob", event = "blob_untaken", id = ?blob.id, storage = %storage.name, %why, "a storage did not take a body");
                }
            }
            let has = as_asked(&blobs, &said);
            (self.stows()).said(&storage.label, &has).map_err(unread)?;
            self.stowing.bell.notify_one();
        }
    }

    /// Brings back each body this node is to have and has not, from a storage or from a member. It
    /// rests at the first page with a body that one of them may have and did not answer for, and the
    /// next time goes on after that page: so what one that is away costs at each block is a page of
    /// asks, however many bodies wait, and none of them waits behind the same few.
    pub(super) async fn bring_back(self: &Arc<Self>, from: Option<BlobId>) -> Ended {
        let mut after = from;
        loop {
            let Ok(missing) = self.stows().missing(after.as_ref(), BROUGHT_AT_ONCE) else {
                return Ended::Done;
            };
            let Some(last) = missing.last().copied() else {
                return match from {
                    Some(_) => Ended::Rests { after: None },
                    None => Ended::Done,
                };
            };
            after = Some(last);
            let mut rounds = JoinSet::new();
            for id in missing {
                let inner = self.clone();
                rounds.spawn(async move { (id, inner.round(&id, None, Class::Member).await) });
            }
            let mut found = Vec::new();
            let mut is_all_answered = true;
            for (id, round) in rounds.join_all().await {
                match round {
                    Ok(()) => found.push(id),
                    Err(Missed::Unanswered(_)) => is_all_answered = false,
                    Err(_) => {}
                }
            }
            if self.stows().found(&found).is_err() {
                return Ended::Done;
            }
            if !is_all_answered {
                return Ended::Rests { after };
            }
        }
    }

    /// Where the next page starts and how many kinds its pass covers, or none where the last pass
    /// covered every kind.
    async fn next_page(&self, pass: Pass) -> Option<(Option<BlobId>, u64)> {
        let covered = match pass {
            Pass::Past {
                after: Some(after),
                kinds,
            } => return Some((Some(after), kinds)),
            Pass::Past { after: None, .. } => None,
            Pass::Done { kinds } => Some(kinds),
        };
        let said = self.looked(|places| places.kinds_unread()).await.ok()?;
        let begins = covered.is_none_or(|covered| said > covered);
        begins.then_some((None, said))
    }

    /// Finds the next page of blobs the network is still to stow, for this node to say. The body of
    /// each is read here and never by a block, which would wait for one no member has any more.
    pub(super) async fn get_ready(self: &Arc<Self>, pass: Option<Pass>) {
        let validates = self.halo.members().validator(self.halo.me());
        let Some(pass) = pass.filter(|_| validates) else {
            return;
        };
        let Some((after, kinds)) = self.next_page(pass).await else {
            return;
        };
        let is_ready = locked(&self.stowing.word)
            .ready
            .as_ref()
            .filter(|ready| ready.sure)
            .is_some_and(|ready| (ready.page.after, ready.page.kinds) == (after, kinds));
        if is_ready {
            return;
        }
        let page = Page {
            after,
            last: None,
            kinds,
            blobs: Vec::new(),
        };
        let ready = self.filled(page).await;
        locked(&self.stowing.word).ready = ready;
    }

    /// Fills a page with the blobs that follow where it starts. One whose body no member this node
    /// reaches has is left out: it stays with the members, and a later pass looks at it again.
    async fn filled(self: &Arc<Self>, mut page: Page) -> Option<Ready> {
        let mut sure = true;
        let mut from = page.after;
        let last = 'pages: loop {
            let (blobs, headers, next) = self.unstowed_headers(from).await?;
            for ((id, kinds), here) in blobs.into_iter().zip(headers) {
                let header = match here {
                    Some(header) => header,
                    None => match self.round(&id, None, Class::Member).await {
                        Ok(()) => self.store.stat(&id).ok()??,
                        Err(Missed::Unheld) => continue,
                        Err(Missed::Unreached(_) | Missed::Unanswered(_)) => {
                            sure = false;
                            continue;
                        }
                        Err(Missed::Unlaned | Missed::Unstored) => return None,
                    },
                };
                let BlobHeader { kind, len } = header;
                if kinds.contains(&kind) {
                    page.blobs.push(Unstowed { id, kind, len });
                }
                if page.blobs.len() == PAGE {
                    break 'pages Some(id);
                }
            }
            if next.is_none() {
                break None;
            }
            from = next;
        };
        page.last = last;
        Some(Ready {
            id: page.id(),
            page,
            sure,
            posted: None,
        })
    }

    /// A page of rosters to look at, with the header of each body this node has.
    async fn unstowed_headers(&self, after: Option<BlobId>) -> Option<Headed> {
        let store = self.store.clone();
        let looked = self.looked(move |places| {
            let (blobs, last): Kinded = places.unstowed(after)?;
            let here = blobs.iter().map(|(id, _)| store.stat(id));
            let here: crate::Result<Vec<_>> = here.collect();
            Ok((blobs, here.map_err(|error| error.to_string())?, last))
        });
        looked.await.ok()
    }

    /// Hears the pages a block has validators say. Answers whether one found it otherwise than this
    /// node.
    pub(super) fn heard_pages(&self, writes: &BTreeMap<Vec<u8>, Option<Vec<u8>>>) -> bool {
        let me: &[u8] = self.halo.me().as_ref();
        let mut otherwise = false;
        for (key, value) in writes {
            let by = key.strip_prefix(SAID);
            let page = value.as_deref().and_then(|page| abi::decode(page).ok());
            if let (Some(by), Some(page)) = (by, page) {
                otherwise |= self.stowing.heard(by == me, page);
            }
        }
        otherwise
    }
}

/// The blobs a storage did as asked with.
fn as_asked(blobs: &[Kept], said: &[Option<String>]) -> Vec<Kept> {
    let each = blobs.iter().zip(said);
    each.filter(|(_, why)| why.is_none())
        .map(|(blob, _)| *blob)
        .collect()
}
