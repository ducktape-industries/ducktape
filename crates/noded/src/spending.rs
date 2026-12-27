//! What answering each route takes of this node, for `/v1/health`: processor time and bytes, by who asked. A
//! thread works for one ask at a time, and for another within it for that one alone, so a time is in one row;
//! what the threads that answer do for no ask is in a row without a route.
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use arc_swap::ArcSwapOption;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;
use connections::http::{CountedBy, Counts};
use http_body::{Body as _, Frame, SizeHint};

#[cfg(test)]
use self::tests::processor;
use crate::wire::health::{By, Served};
use crate::work::us;

type Rows = BTreeMap<(String, By), Arc<Row>>;

#[derive(Default)]
pub(crate) struct Spending {
    rows: Mutex<Rows>,
    for_no_ask: Row,
}

#[derive(Default)]
struct Row {
    answers: AtomicU64,
    bytes: AtomicU64,
    sent_bytes: AtomicU64,
    making_ns: AtomicU64,
    coding_ns: AtomicU64,
}

/// An ask until it is answered or its websocket closes. What it took before its signature was checked is
/// `unplaced`: only then is it known whose row it belongs in.
struct Ask {
    spending: Arc<Spending>,
    route: String,
    unplaced: Row,
    row: ArcSwapOption<Row>,
}

#[derive(Clone, Copy)]
enum Part {
    Making,
    Coding,
}

struct Working {
    ask: Arc<Ask>,
    for_others: Duration,
}

#[derive(Clone, Copy)]
struct Thread {
    told: Duration,
    for_asks: Duration,
}

thread_local! {
    static WORKING: RefCell<Option<Working>> = const { RefCell::new(None) };
    static THREAD: Cell<Thread> = const {
        Cell::new(Thread {
            told: Duration::ZERO,
            for_asks: Duration::ZERO,
        })
    };
}

struct Turn {
    part: Part,
    outer: Option<Working>,
    began: Duration,
}

/// One way of an answer's bytes: as its route makes them, and as they leave, in a coding or as they are.
#[derive(Clone, Copy)]
enum Leg {
    Made,
    SentCoded,
    SentPlain,
}

struct Passing {
    body: Body,
    ask: Arc<Ask>,
    leg: Leg,
}

fn add(count: &AtomicU64, more: u64) {
    count.fetch_add(more, Ordering::Relaxed);
}

impl Row {
    fn takes_all(&self, other: &Row) {
        let counts = [
            (&self.answers, &other.answers),
            (&self.bytes, &other.bytes),
            (&self.sent_bytes, &other.sent_bytes),
            (&self.making_ns, &other.making_ns),
            (&self.coding_ns, &other.coding_ns),
        ];
        for (here, there) in counts {
            add(here, there.swap(0, Ordering::Relaxed));
        }
    }

    fn took(&self, part: Part, spent: Duration) {
        let clock = match part {
            Part::Making => &self.making_ns,
            Part::Coding => &self.coding_ns,
        };
        add(clock, spent.as_nanos() as u64);
    }

    fn passed(&self, leg: Leg, bytes: u64) {
        match leg {
            Leg::Made => add(&self.bytes, bytes),
            Leg::SentCoded | Leg::SentPlain => add(&self.sent_bytes, bytes),
        }
    }

    fn told(&self, route: Option<String>, by: By) -> Served {
        let read = |count: &AtomicU64| count.load(Ordering::Relaxed);
        let coding = read(&self.coding_ns);
        let whole = read(&self.making_ns) + coding;
        Served {
            route,
            by,
            answers: read(&self.answers),
            bytes: read(&self.bytes),
            sent_bytes: read(&self.sent_bytes),
            cpu_us: us(Duration::from_nanos(whole)),
            coding_cpu_us: us(Duration::from_nanos(coding)),
        }
    }
}

impl Spending {
    fn ask(self: &Arc<Self>, route: String) -> Arc<Ask> {
        Arc::new(Ask {
            spending: self.clone(),
            route,
            unplaced: Row::default(),
            row: ArcSwapOption::empty(),
        })
    }

    fn rows(&self) -> MutexGuard<'_, Rows> {
        self.rows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn told(&self) -> Vec<Served> {
        let rows = self.rows();
        let routes = rows
            .iter()
            .map(|((route, by), row)| row.told(Some(route.clone()), *by));
        let for_no_ask = self.for_no_ask.told(None, By::Node);
        let mut told: Vec<Served> = routes.chain([for_no_ask]).collect();
        told.sort_by_key(|row| Reverse(row.cpu_us));
        told
    }

    pub(crate) fn parks(&self) {
        let now = processor();
        let parked = Thread {
            told: now,
            for_asks: Duration::ZERO,
        };
        let since = THREAD.replace(parked);
        let worked = now.saturating_sub(since.told);
        let for_no_ask = worked.saturating_sub(since.for_asks);
        self.for_no_ask.took(Part::Making, for_no_ask);
    }
}

impl Ask {
    fn counts(&self, count: impl FnOnce(&Row)) {
        match &*self.row.load() {
            Some(row) => count(row),
            None => count(&self.unplaced),
        }
    }

    fn placed(&self, by: By) {
        let row = {
            let mut rows = self.spending.rows();
            rows.entry((self.route.clone(), by)).or_default().clone()
        };
        row.takes_all(&self.unplaced);
        self.row.store(Some(row));
    }

    fn placed_at_last(&self) {
        let unproven = self.row.load().is_none();
        if unproven {
            self.placed(By::Stranger);
        }
    }
}

impl Drop for Ask {
    fn drop(&mut self) {
        self.placed_at_last();
        self.counts(|row| row.takes_all(&self.unplaced));
    }
}

impl Counts for Ask {
    fn polls(
        self: Arc<Self>,
        serving: Pin<&mut (dyn Future<Output = ()> + Send)>,
        cx: &mut Context<'_>,
    ) -> Poll<()> {
        during(self, Part::Making, || serving.poll(cx))
    }

    fn sends(&self, bytes: u64) {
        self.counts(|row| {
            row.passed(Leg::Made, bytes);
            row.passed(Leg::SentPlain, bytes);
        });
    }
}

#[cfg(all(unix, not(test)))]
fn processor() -> Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::try_from(now).unwrap_or_default()
}

#[cfg(not(any(unix, test)))]
fn processor() -> Duration {
    Duration::ZERO
}

fn during<T>(ask: Arc<Ask>, part: Part, work: impl FnOnce() -> T) -> T {
    let working = Working {
        ask,
        for_others: Duration::ZERO,
    };
    let _turn = Turn {
        part,
        outer: WORKING.replace(Some(working)),
        began: processor(),
    };
    work()
}

impl Drop for Turn {
    fn drop(&mut self) {
        let whole = processor().saturating_sub(self.began);
        let done = WORKING.replace(self.outer.take());
        if let Some(Working { ask, for_others }) = done {
            let own = whole.saturating_sub(for_others);
            ask.counts(|row| row.took(self.part, own));
        }
        WORKING.with_borrow_mut(|outer| match outer {
            Some(outer) => outer.for_others += whole,
            None => {
                let mut thread = THREAD.get();
                thread.for_asks += whole;
                THREAD.set(thread);
            }
        });
    }
}

fn worked_for() -> Option<Arc<Ask>> {
    WORKING.with_borrow(|working| working.as_ref().map(|working| working.ask.clone()))
}

pub(crate) fn proved(by: impl FnOnce() -> By) {
    if let Some(ask) = worked_for() {
        ask.placed(by());
    }
}

pub(crate) fn aside<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let ask = worked_for();
    move || match ask {
        Some(ask) => during(ask, Part::Making, work),
        None => work(),
    }
}

pub(crate) fn onward<T>(work: impl Future<Output = T>) -> impl Future<Output = T> {
    let ask = worked_for();
    async move {
        match ask {
            Some(ask) => polled(ask, work).await,
            None => work.await,
        }
    }
}

async fn polled<T>(ask: Arc<Ask>, work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    poll_fn(|cx| during(ask.clone(), Part::Making, || work.as_mut().poll(cx))).await
}

pub(crate) async fn counted(
    State(spending): State<Arc<Spending>>,
    mut request: Request,
    next: Next,
) -> Response {
    let ask = spending.ask(crate::server::route_of(&request));
    request.extensions_mut().insert(CountedBy(ask.clone()));
    let answer = polled(ask.clone(), next.run(request)).await;
    ask.placed_at_last();
    ask.counts(|row| add(&row.answers, 1));
    let leg = match answer.headers().contains_key(header::CONTENT_ENCODING) {
        true => Leg::SentCoded,
        false => Leg::SentPlain,
    };
    answer.map(|body| Passing::of(body, ask, leg))
}

pub(crate) async fn made(request: Request, next: Next) -> Response {
    let answer = next.run(request).await;
    match worked_for() {
        Some(ask) => answer.map(|body| Passing::of(body, ask, Leg::Made)),
        None => answer,
    }
}

impl Leg {
    fn part(self) -> Option<Part> {
        match self {
            Leg::Made => Some(Part::Making),
            Leg::SentCoded => Some(Part::Coding),
            Leg::SentPlain => None,
        }
    }
}

impl Passing {
    fn of(body: Body, ask: Arc<Ask>, leg: Leg) -> Body {
        if let Some(whole) = body.size_hint().exact() {
            ask.counts(|row| row.passed(leg, whole));
            return body;
        }
        Body::new(Passing { body, ask, leg })
    }
}

impl http_body::Body for Passing {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let Passing { body, ask, leg } = self.get_mut();
        let polling = || Pin::new(body).poll_frame(cx);
        let frame = match leg.part() {
            Some(part) => during(ask.clone(), part, polling),
            None => polling(),
        };
        if let Poll::Ready(Some(Ok(frame))) = &frame {
            let bytes = frame.data_ref().map_or(0, Bytes::len) as u64;
            ask.counts(|row| row.passed(*leg, bytes));
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
