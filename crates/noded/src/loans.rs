// What a request reads of this node stays on the disk until the request ends, while blocks replace
// more and more of it, and so does what a watch's first answer, its seed, reads. The disk bounds that,
// whoever asks, however many and however long: each ends once the disk has lost more room since it
// began than it has left.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use axum::body::{Body, BodyDataStream, Bytes, HttpBody as _};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use connections::http::Caller;
use connections::{Held, Owner};
use futures::channel::oneshot;
use futures::{FutureExt as _, Stream, StreamExt as _};
use tokio::sync::watch;

use crate::wire::health::Requests;

const LET_GO: &str = "this node ended the request: it kept what the request read for as long as its \
                      disk had the room, and a new request reads what is there now";

/// Every request a node is answering, and every seed it is sending.
pub(crate) struct Loans {
    open: Mutex<Open>,
    tips: watch::Receiver<u64>,
}

#[derive(Default)]
struct Open {
    next: u64,
    loans: BTreeMap<u64, Loan>,
}

type Pieces = Arc<Mutex<Option<BodyDataStream>>>;

struct Loan {
    route: String,
    over: Option<Held>,
    began_at: u64,
    /// The most room the disk had since the request began.
    roomiest: u64,
    /// The rest of an answer sent piece by piece, with all it reads from. Its reader may have stopped
    /// taking it, and then nothing polls it any more, so it is let go from here.
    pieces: Pieces,
    _ends: oneshot::Sender<Infallible>,
}

struct Borrowed {
    loans: Arc<Loans>,
    number: u64,
    ended: oneshot::Receiver<Infallible>,
}

struct Answer {
    pieces: Pieces,
    loan: Borrowed,
}

impl Loans {
    pub(crate) fn new(tips: watch::Receiver<u64>) -> Loans {
        Loans {
            open: Mutex::default(),
            tips,
        }
    }

    /// Does what reads the node for another, unless its loan ends first.
    pub(crate) async fn lending<T>(
        self: &Arc<Self>,
        route: &str,
        over: Option<Held>,
        reads: impl Future<Output = T>,
    ) -> Option<T> {
        let mut loan = self.lend(route.to_owned(), over);
        tokio::select! {
            biased;
            read = reads => Some(read),
            _ = &mut loan.ended => None,
        }
    }

    fn lend(self: &Arc<Self>, route: String, over: Option<Held>) -> Borrowed {
        let (ends, ended) = oneshot::channel();
        let loan = Loan {
            route,
            over,
            began_at: *self.tips.borrow(),
            roomiest: 0,
            pieces: Pieces::default(),
            _ends: ends,
        };
        let mut open = self.open();
        let number = open.next;
        open.next += 1;
        open.loans.insert(number, loan);
        Borrowed {
            loans: self.clone(),
            number,
            ended,
        }
    }

    /// The disk has this much room left now. How many requests that ended.
    pub(crate) fn measured(&self, available: u64) -> usize {
        let mut open = self.open();
        for loan in open.loans.values_mut() {
            loan.roomiest = loan.roomiest.max(available);
        }
        let stands = |loan: &Loan| loan.roomiest - available <= available;
        let (standing, ended): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut open.loans)
            .into_iter()
            .partition(|(_, loan)| stands(loan));
        open.loans = standing;
        drop(open);
        ended.len()
    }

    pub(crate) fn under_way(&self) -> Vec<Requests> {
        let mut rows: BTreeMap<(String, Option<String>), Requests> = BTreeMap::new();
        for loan in self.open().loans.values() {
            let halo = loan.over.as_ref().and_then(halo_of);
            let row = rows.entry((loan.route.clone(), halo.clone()));
            let row = row.or_insert_with(|| Requests {
                route: loan.route.clone(),
                halo,
                open: 0,
                oldest_began_at: loan.began_at,
            });
            row.open += 1;
            row.oldest_began_at = row.oldest_began_at.min(loan.began_at);
        }
        let mut rows: Vec<Requests> = rows.into_values().collect();
        rows.sort_by_key(|row| row.oldest_began_at);
        rows
    }

    /// Ends every request, for a node that is about to throw away what they read.
    pub(crate) fn end_all(&self) {
        let ended = std::mem::take(&mut self.open().loans);
        drop(ended);
    }

    fn open(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn halo_of(connection: &Held) -> Option<String> {
    match connection.known().now_or_never()? {
        Owner::Node(key) => Some(hex::encode(key)),
        Owner::Account(_) | Owner::Program(_) | Owner::Stranger => None,
    }
}

impl Drop for Loan {
    fn drop(&mut self) {
        let pieces = held(&self.pieces).take();
        drop(pieces);
    }
}

impl Borrowed {
    fn answers(self, pieces: BodyDataStream) -> Option<Answer> {
        let open = self.loans.open();
        let mine = open.loans.get(&self.number)?.pieces.clone();
        *held(&mine) = Some(pieces);
        drop(open);
        Some(Answer {
            pieces: mine,
            loan: self,
        })
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        let ended = self.loans.open().loans.remove(&self.number);
        drop(ended);
    }
}

impl Stream for Answer {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let broken_off = || Poll::Ready(Some(Err(axum::Error::new(io::Error::other(LET_GO)))));
        if self.loan.ended.poll_unpin(cx).is_ready() {
            return broken_off();
        }
        match held(&self.pieces).as_mut() {
            Some(pieces) => pieces.poll_next_unpin(cx),
            None => broken_off(),
        }
    }
}

fn held(pieces: &Pieces) -> MutexGuard<'_, Option<BodyDataStream>> {
    pieces.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every request goes through here, before anything reads the node for it.
pub(crate) async fn lent(
    State(loans): State<Arc<Loans>>,
    request: Request,
    next: Next,
) -> Response {
    let let_go = || (StatusCode::SERVICE_UNAVAILABLE, LET_GO).into_response();
    let over = Caller::found(request.extensions()).map(|caller| caller.held().clone());
    let mut loan = loans.lend(crate::server::route_of(&request), over);
    let answer = tokio::select! {
        biased;
        answer = next.run(request) => answer,
        _ = &mut loan.ended => return let_go(),
    };
    if answer.body().size_hint().exact().is_some() {
        return answer;
    }
    let (head, body) = answer.into_parts();
    match loan.answers(body.into_data_stream()) {
        Some(answer) => Response::from_parts(head, Body::from_stream(answer)),
        None => let_go(),
    }
}

/// Measures the disk at each block, since between two of them nothing a request reads is replaced.
pub(crate) async fn bounded(loans: Arc<Loans>, dir: PathBuf, mut tips: watch::Receiver<u64>) {
    while tips.changed().await.is_ok() {
        let at = dir.clone();
        let measured = crate::offload(move || disk::space(&at)).await;
        let space = match measured
            .map_err(|error| io::Error::other(error.to_string()))
            .flatten()
        {
            Ok(Some(space)) => space,
            Ok(None) => return,
            Err(error) => {
                unmeasured(&error);
                continue;
            }
        };
        let ended = loans.measured(space.available);
        if ended > 0 {
            tracing::warn!(
                target: "ducktape::http",
                event = "requests_let_go",
                ended,
                available_bytes = space.available,
                "requests ended: since they began the disk lost more room than it has left"
            );
        }
    }
}

fn unmeasured(error: &io::Error) {
    tracing::warn!(
        target: "ducktape::http",
        event = "disk_unmeasured",
        %error,
        "this node could not read how much room its disk has, and measures it again at the next block"
    );
}
