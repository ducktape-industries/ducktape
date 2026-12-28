//! A client's half of the follows and the lanes it keeps on one session (`/v1/session`): which of its asks
//! stand, the heads that say its node is alive, and what each reader is owed, merged while that reader is
//! slow, so no reader holds back another. It does no I/O: a client sends what `poll_ask` gives and tells it
//! what it heard.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use abi::Refusal;

use crate::{
    Follow, Head, LaneCall, Outcome, Pushed, SessionAsk, SessionAsked, SessionTold, Told, Watch,
};

type Writes = Vec<(Vec<u8>, Option<Vec<u8>>)>;
type Answers = Vec<(u32, Outcome)>;

const SERVED: u16 = 200;
const REFUSED: u16 = 400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The follow was refused, as the route it stands for refuses a request.
    Refused { status: u16, body: Vec<u8> },
    /// What it carried was all told: a lane's far end finished its stream.
    Finished,
    /// The node ended this follow alone.
    Cut(String),
    /// The session ended, and every follow on it.
    Lost(String),
}

#[derive(Clone, Default)]
pub struct Follows(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    ids: u64,
    asks: VecDeque<Vec<u8>>,
    sender: Option<Waker>,
    over: bool,
    heads_asked: Option<u64>,
    newest: Option<Head>,
    heads: BTreeMap<u64, Hearing>,
    follows: BTreeMap<u64, Standing>,
}

#[derive(Default)]
struct Hearing {
    head: Option<Head>,
    ended: Option<Ended>,
    reader: Option<Waker>,
}

struct Standing {
    stage: Stage,
    owed: Owed,
    ended: Option<Ended>,
    reader: Option<Waker>,
}

enum Owed {
    Pushes(VecDeque<Pushed>),
    Bytes(Vec<u8>),
}

enum Stage {
    Asked,
    Refused { status: u16, body: Vec<u8> },
    Stands,
}

struct Kept {
    follows: Follows,
    id: u64,
}

pub struct Following(Kept);

/// What the far end of a lane writes on the stream its node opened there for this reader.
pub struct Listening(Kept);

pub struct Heads {
    follows: Follows,
    id: u64,
}

#[derive(Clone)]
pub struct Watching {
    follows: Follows,
    id: u64,
}

impl Follows {
    /// Asks `follow` on this session, or `None` once the session is over.
    pub fn follow(&self, pass: Option<String>, follow: Follow) -> Option<Following> {
        let owed = Owed::Pushes(VecDeque::new());
        self.keep(pass, owed, SessionAsked::Follow(follow))
            .map(Following)
    }

    /// Asks for a stream on a lane, or `None` once the session is over.
    pub fn listen(&self, pass: Option<String>, call: LaneCall) -> Option<Listening> {
        let owed = Owed::Bytes(Vec::new());
        self.keep(pass, owed, SessionAsked::Lane(call))
            .map(Listening)
    }

    fn keep(&self, pass: Option<String>, owed: Owed, asked: SessionAsked) -> Option<Kept> {
        let mut state = self.state();
        if state.over {
            return None;
        }
        state.hears_heads();
        let id = state.next_id();
        let standing = Standing {
            stage: Stage::Asked,
            owed,
            ended: None,
            reader: None,
        };
        state.follows.insert(id, standing);
        state.ask(id, pass, asked);
        Some(Kept {
            follows: self.clone(),
            id,
        })
    }

    /// Every head from the newest this session heard, or `None` once the session is over.
    pub fn heads(&self) -> Option<Heads> {
        let mut state = self.state();
        if state.over {
            return None;
        }
        state.hears_heads();
        let id = state.next_id();
        let hearing = Hearing {
            head: state.newest,
            ..Hearing::default()
        };
        state.heads.insert(id, hearing);
        Some(Heads {
            follows: self.clone(),
            id,
        })
    }

    /// The next message for the node; `None` once the session is over or nobody reads it any more,
    /// and it is over from then on.
    pub fn poll_ask(&self, cx: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        let mut state = self.state();
        let unread = state.heads.is_empty() && state.follows.is_empty();
        if state.over || unread {
            state.over = true;
            return Poll::Ready(None);
        }
        let Some(message) = state.asks.pop_front() else {
            state.sender = Some(cx.waker().clone());
            return Poll::Pending;
        };
        Poll::Ready(Some(message))
    }

    pub fn heard(&self, message: &[u8]) {
        let told = abi::decode::<SessionTold>(message);
        let mut state = self.state();
        match told {
            Ok(SessionTold { id, told }) if state.heads_asked == Some(id) => state.heads_told(told),
            Ok(SessionTold { id, told }) => state.follow_told(id, told),
            Err(refusal) => state.lost(&refusal.sentence),
        }
    }

    pub fn lost(&self, why: &str) {
        self.state().lost(why);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.ids += 1;
        self.ids
    }

    fn hears_heads(&mut self) {
        if self.heads_asked.is_some() {
            return;
        }
        let id = self.next_id();
        self.heads_asked = Some(id);
        self.ask(id, None, SessionAsked::Heads);
    }

    fn ask(&mut self, id: u64, pass: Option<String>, asked: SessionAsked) {
        let ask = SessionAsk { id, pass, asked };
        match ask.message() {
            Ok(message) => {
                self.asks.push_back(message);
                woken(&mut self.sender);
            }
            Err(refusal) => self.refused(ask, refusal),
        }
    }

    fn refused(&mut self, ask: SessionAsk, refusal: Refusal) {
        match ask.asked {
            SessionAsked::Follow(_) | SessionAsked::Lane(_) => {
                self.follow_told(ask.id, Told::Status(REFUSED));
                self.follow_told(ask.id, Told::Body(abi::encode(&refusal)));
                self.follow_told(ask.id, Told::Ended);
            }
            SessionAsked::Watch {
                follow,
                watch: Watch::Ask { id, .. },
            } => self.query_refused(follow, id, refusal),
            SessionAsked::Watch {
                watch: Watch::Drop { .. },
                ..
            }
            | SessionAsked::Route { .. }
            | SessionAsked::Release(_)
            | SessionAsked::Heads => self.lost(&refusal.sentence),
        }
    }

    fn query_refused(&mut self, follow: u64, id: u32, refusal: Refusal) {
        let answer = Pushed::Answer {
            id,
            height: self.newest.map_or(0, |head| head.height),
            outcome: Outcome::Refused(refusal),
        };
        if let Some(standing) = self.follows.get_mut(&follow) {
            standing.owed.pushed(answer);
            woken(&mut standing.reader);
        }
        let dropping = self.next_id();
        let watch = Watch::Drop { id };
        self.ask(dropping, None, SessionAsked::Watch { follow, watch });
    }

    fn heads_told(&mut self, told: Told) {
        match told {
            Told::Status(SERVED) => {}
            Told::Status(status) => self.lost(&format!("the node refused its heads ({status})")),
            Told::Body(head) => match abi::decode::<Head>(&head) {
                Ok(head) => self.head(head),
                Err(refusal) => self.lost(&refusal.sentence),
            },
            Told::Ended => self.lost("the node ended its heads"),
            Told::Cut(why) => self.lost(&why),
        }
    }

    fn head(&mut self, head: Head) {
        self.newest = Some(head);
        for hearing in self.heads.values_mut() {
            hearing.head = Some(head);
            woken(&mut hearing.reader);
        }
    }

    fn follow_told(&mut self, id: u64, told: Told) {
        let Some(standing) = self.follows.get_mut(&id) else {
            return;
        };
        standing.told(told);
        woken(&mut standing.reader);
    }

    fn lost(&mut self, why: &str) {
        self.over = true;
        let lost = || Some(Ended::Lost(why.to_owned()));
        for hearing in self.heads.values_mut() {
            hearing.ended = hearing.ended.take().or_else(lost);
            woken(&mut hearing.reader);
        }
        for standing in self.follows.values_mut() {
            standing.ended = standing.ended.take().or_else(lost);
            woken(&mut standing.reader);
        }
        woken(&mut self.sender);
    }
}

impl Standing {
    fn told(&mut self, told: Told) {
        match (&mut self.stage, told) {
            (Stage::Asked, Told::Status(SERVED)) => self.stage = Stage::Stands,
            (Stage::Asked, Told::Status(status)) => {
                let body = Vec::new();
                self.stage = Stage::Refused { status, body };
            }
            (Stage::Refused { body, .. }, Told::Body(more)) => body.extend(more),
            (Stage::Refused { status, body }, Told::Ended | Told::Cut(_)) => {
                self.ended = Some(Ended::Refused {
                    status: *status,
                    body: std::mem::take(body),
                });
            }
            (Stage::Stands, Told::Body(body)) => {
                if let Err(refusal) = self.owed.told(body) {
                    self.ended = Some(Ended::Cut(refusal.sentence));
                }
            }
            (_, Told::Cut(why)) => self.ended = Some(Ended::Cut(why)),
            (Stage::Stands, Told::Ended) => self.ended = Some(Ended::Finished),
            (_, Told::Status(_) | Told::Body(_) | Told::Ended) => {
                let why = "the node answered the follow out of order".to_owned();
                self.ended = Some(Ended::Cut(why));
            }
        }
    }
}

impl Owed {
    fn told(&mut self, body: Vec<u8>) -> Result<(), Refusal> {
        match self {
            Owed::Pushes(owed) => owe(owed, abi::decode(&body)?),
            Owed::Bytes(owed) => owed.extend(body),
        }
        Ok(())
    }

    fn pushed(&mut self, pushed: Pushed) {
        if let Owed::Pushes(owed) = self {
            owe(owed, pushed);
        }
    }

    fn push(&mut self) -> Option<Pushed> {
        match self {
            Owed::Pushes(owed) => owed.pop_front(),
            Owed::Bytes(_) => None,
        }
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        match self {
            Owed::Bytes(owed) if !owed.is_empty() => Some(std::mem::take(owed)),
            Owed::Bytes(_) | Owed::Pushes(_) => None,
        }
    }
}

impl Kept {
    async fn opened(&self) -> Result<(), Ended> {
        std::future::poll_fn(|cx| {
            let mut state = self.follows.state();
            let Some(standing) = state.follows.get_mut(&self.id) else {
                return Poll::Pending;
            };
            if matches!(standing.stage, Stage::Stands) {
                return Poll::Ready(Ok(()));
            }
            if let Some(ended) = standing.ended.take() {
                return Poll::Ready(Err(ended));
            }
            standing.reader = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    fn poll_next<Next>(
        &mut self,
        cx: &mut Context<'_>,
        owed: fn(&mut Owed) -> Option<Next>,
    ) -> Poll<Option<Result<Next, Ended>>> {
        let mut state = self.follows.state();
        let over = state.over;
        let Some(standing) = state.follows.get_mut(&self.id) else {
            return Poll::Ready(None);
        };
        if let Some(next) = owed(&mut standing.owed) {
            return Poll::Ready(Some(Ok(next)));
        }
        if let Some(ended) = standing.ended.take() {
            state.release(self.id, over);
            return Poll::Ready(Some(Err(ended)));
        }
        standing.reader = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Following {
    /// Waits until the node took the follow.
    pub async fn opened(&self) -> Result<(), Ended> {
        self.0.opened().await
    }

    /// What the follow is owed next, then why it ended, then `None`.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Pushed, Ended>>> {
        self.0.poll_next(cx, Owed::push)
    }

    pub fn watching(&self) -> Watching {
        Watching {
            follows: self.0.follows.clone(),
            id: self.0.id,
        }
    }
}

impl Listening {
    /// Waits until the node opened the stream.
    pub async fn opened(&self) -> Result<(), Ended> {
        self.0.opened().await
    }

    /// Every byte told since the last read, in pieces of no meaning, then why they ended, then `None`.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Vec<u8>, Ended>>> {
        self.0.poll_next(cx, Owed::bytes)
    }
}

impl Watching {
    /// Sends `watch` to the follow; `false` once the follow is gone.
    pub fn send(&self, watch: Watch) -> bool {
        let mut state = self.follows.state();
        let gone = state.over || !state.follows.contains_key(&self.id);
        if gone {
            return false;
        }
        let follow = self.id;
        let id = state.next_id();
        state.ask(id, None, SessionAsked::Watch { follow, watch });
        true
    }
}

impl State {
    fn release(&mut self, id: u64, over: bool) {
        let held = self.follows.remove(&id).is_some();
        if held && !over {
            let released = self.next_id();
            self.ask(released, None, SessionAsked::Release(id));
        }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let mut state = self.follows.state();
        let over = state.over;
        state.release(self.id, over);
        woken(&mut state.sender);
    }
}

impl Heads {
    /// The newest head this reader has not taken, then why the heads ended, then `None`.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Head, Ended>>> {
        let mut state = self.follows.state();
        let Some(hearing) = state.heads.get_mut(&self.id) else {
            return Poll::Ready(None);
        };
        if let Some(head) = hearing.head.take() {
            return Poll::Ready(Some(Ok(head)));
        }
        if let Some(ended) = hearing.ended.take() {
            state.heads.remove(&self.id);
            return Poll::Ready(Some(Err(ended)));
        }
        hearing.reader = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for Heads {
    fn drop(&mut self) {
        let mut state = self.follows.state();
        state.heads.remove(&self.id);
        woken(&mut state.sender);
    }
}

fn woken(waiting: &mut Option<Waker>) {
    if let Some(waker) = waiting.take() {
        waker.wake();
    }
}

fn owe(owed: &mut VecDeque<Pushed>, next: Pushed) {
    let Some(last) = owed.pop_back() else {
        return owed.push_back(next);
    };
    let (kept, next) = joined(last, next);
    owed.extend(kept);
    owed.push_back(next);
}

fn joined(last: Pushed, next: Pushed) -> (Option<Pushed>, Pushed) {
    use Pushed::{Block, Flushed, Seed};
    let (height, root, (writes, answers), (later_writes, later_answers)) = match (last, next) {
        (
            Seed { mut entries, .. },
            Seed {
                height,
                entries: later,
            },
        ) => {
            entries.extend(later);
            return (None, Seed { height, entries });
        }
        (
            Flushed {
                writes, answers, ..
            },
            Flushed {
                height,
                writes: later_writes,
                answers: later_answers,
            },
        ) => (
            height,
            None,
            (writes, answers),
            (later_writes, later_answers),
        ),
        (
            Block {
                writes, answers, ..
            }
            | Flushed {
                writes, answers, ..
            },
            Block {
                height,
                root,
                writes: later_writes,
                answers: later_answers,
            },
        )
        | (
            Block {
                height,
                root,
                writes,
                answers,
            },
            Flushed {
                writes: later_writes,
                answers: later_answers,
                ..
            },
        ) => (
            height,
            Some(root),
            (writes, answers),
            (later_writes, later_answers),
        ),
        (last, next) => return (Some(last), next),
    };
    let writes: Writes = newer(writes, later_writes);
    let answers: Answers = newer(answers, later_answers);
    let pushed = match root {
        Some(root) => Block {
            height,
            root,
            writes,
            answers,
        },
        None => Flushed {
            height,
            writes,
            answers,
        },
    };
    (None, pushed)
}

fn newer<K: Ord, V>(before: Vec<(K, V)>, later: Vec<(K, V)>) -> Vec<(K, V)> {
    let mut all: BTreeMap<K, V> = before.into_iter().collect();
    all.extend(later);
    all.into_iter().collect()
}
