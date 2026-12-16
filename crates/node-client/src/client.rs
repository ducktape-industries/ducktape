use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use abi::Receipt;
use abi::chain::{ANCHOR_WINDOW, Layer, Preconfirm, RECENT, SubmissionId, Tip};
use abi::{BlobId, Entry, ProgramId, Refusal, Scan, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use chain_frame::frame::Frame;
use futures::{Stream, StreamExt as _, TryStreamExt as _};
use reqwest::StatusCode;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::error::UrlError;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::wire::{
    Ask, BlockAsk, BlockRef, Blocks, Change, FactsAsk, FactsPage, Finalized, HaloSelf, Head,
    Located, Network, Page, PartPut, Pinned, PinnedScan, Play, Pushed, Query, READ_HEADER,
    READ_PARAM, SessionRoute, Status, Submit, Submitted, TxAsk, TxPage, TxRange, activity, route,
};
use crate::{Error, Result};

const AWAY_FIRST: Duration = Duration::from_secs(1);
const AWAY_LAST: Duration = Duration::from_secs(30);

pub struct Pooled<S> {
    pub prediction: Option<Receipt>,
    pub blocks: S,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    unix: Option<Arc<std::path::PathBuf>>,
    patient: bool,
    asker: Option<commonware_cryptography::ed25519::PrivateKey>,
    pass: Arc<Mutex<Option<String>>>,
    anchor: Arc<Mutex<Option<Anchor>>>,
    keepalive: Option<Keepalive>,
    session: Option<Arc<Session>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keepalive {
    pub idle: Duration,
    pub interval: Duration,
}

impl Keepalive {
    fn tcp(self) -> socket2::TcpKeepalive {
        socket2::TcpKeepalive::new()
            .with_time(self.idle)
            .with_interval(self.interval)
    }
}

#[derive(Clone)]
struct Anchor {
    network: String,
    tip: Tip,
}

impl Client {
    pub fn new(base: impl Into<String>) -> Client {
        Client {
            http: reqwest::Client::new(),
            base: base.into(),
            unix: None,
            patient: false,
            asker: None,
            pass: Arc::default(),
            anchor: Arc::default(),
            keepalive: None,
            session: None,
        }
    }

    pub fn using(
        http: reqwest::ClientBuilder,
        base: impl Into<String>,
        keepalive: Keepalive,
    ) -> Result<Client> {
        let http = http
            .tcp_keepalive(keepalive.idle)
            .tcp_keepalive_interval(keepalive.interval)
            .build()?;
        Ok(Client {
            http,
            base: base.into(),
            unix: None,
            patient: false,
            asker: None,
            pass: Arc::default(),
            anchor: Arc::default(),
            keepalive: Some(keepalive),
            session: None,
        })
    }

    #[cfg(unix)]
    pub fn over_unix(path: std::path::PathBuf) -> Result<Client> {
        let http = reqwest::Client::builder()
            .unix_socket(path.clone())
            .build()?;
        Ok(Client {
            http,
            base: LOCAL.to_owned(),
            unix: Some(Arc::new(path)),
            patient: false,
            asker: None,
            pass: Arc::default(),
            anchor: Arc::default(),
            keepalive: None,
            session: None,
        })
    }

    pub fn sessioned(&self) -> Client {
        Client {
            session: Some(Arc::new(Session::new())),
            ..self.clone()
        }
    }

    pub fn connection(&self) -> Option<u64> {
        self.session.as_deref().map(Session::connection)
    }

    fn session_for(&self, route: &str) -> Option<(&Session, SessionRoute)> {
        let session = self.session.as_deref()?;
        Some((session, SessionRoute::carrying(route)?))
    }

    pub fn patient(self) -> Client {
        Client {
            patient: true,
            ..self
        }
    }

    pub fn asking_as(self, key: commonware_cryptography::ed25519::PrivateKey) -> Client {
        Client {
            asker: Some(key),
            ..self
        }
    }

    async fn answering<T, Asked>(&self, mut ask: impl FnMut(Used) -> Asked) -> Result<T>
    where
        Asked: Future<Output = Result<T>>,
    {
        let used = Used::default();
        let mut asking = || ask(used.clone());
        match self.patiently(&mut asking).await {
            Err(error) if self.stale(&error, used.sent()) => self.patiently(&mut asking).await,
            answered => answered,
        }
    }

    fn stale(&self, error: &Error, used: Sent) -> bool {
        let anchor_refused =
            matches!(error, Error::Refused(refusal) if refusal.reason == reason::ANCHOR);
        let anchored = used.pass.is_some() || used.anchor.is_some();
        if !(anchor_refused && anchored) {
            return false;
        }
        if let Some(pass) = used.pass {
            let mut held = self.held_pass();
            if held.as_ref() == Some(&pass) {
                *held = None;
            }
        }
        if let Some(tip) = used.anchor {
            let mut held = self.held_anchor();
            let signed_at_held = held.as_ref().is_some_and(|anchor| anchor.tip == tip);
            if signed_at_held {
                *held = None;
            }
        }
        true
    }

    fn held_anchor(&self) -> std::sync::MutexGuard<'_, Option<Anchor>> {
        held(&self.anchor)
    }

    fn heard_status(&self, status: &Status) {
        let tip = status.anchor();
        let mut held = self.held_anchor();
        let newer = held
            .as_ref()
            .is_none_or(|anchor| anchor.tip.height < tip.height);
        if newer {
            *held = Some(Anchor {
                network: status.network.clone(),
                tip,
            });
        }
    }

    async fn anchored(&self, used: &Used) -> Result<Anchor> {
        let holding = self.held_anchor().clone();
        let anchor = match holding {
            Some(anchor) => anchor,
            None => {
                let status = self.status().await?;
                let tip = status.anchor();
                Anchor {
                    network: status.network,
                    tip,
                }
            }
        };
        used.held().anchor = Some(anchor.tip);
        Ok(anchor)
    }

    fn held_pass(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.pass
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn pass(&self, used: &Used) -> Result<Option<String>> {
        let Some(key) = &self.asker else {
            return Ok(None);
        };
        if let Some(pass) = self.held_pass().clone() {
            return Ok(Some(pass));
        }
        let anchor = self.anchored(used).await?;
        let frame = Frame::sign_read(key, anchor.network.as_bytes(), anchor.tip);
        let pass = hex::encode(frame.encode());
        *self.held_pass() = Some(pass.clone());
        Ok(Some(pass))
    }

    async fn passed(&self, used: &Used) -> Result<Option<String>> {
        let pass = self.pass(used).await?;
        used.held().pass = pass.clone();
        Ok(pass)
    }

    async fn read(
        &self,
        request: reqwest::RequestBuilder,
        used: &Used,
    ) -> Result<reqwest::RequestBuilder> {
        Ok(match self.passed(used).await? {
            Some(pass) => request.header(READ_HEADER, pass),
            None => request,
        })
    }

    async fn patiently<T, Asked>(&self, ask: &mut impl FnMut() -> Asked) -> Result<T>
    where
        Asked: Future<Output = Result<T>>,
    {
        let mut pause = AWAY_FIRST;
        loop {
            let error = match ask().await {
                Err(error) if self.patient && away(&error) => error,
                answered => return answered,
            };
            self.paused(&error, &mut pause).await;
        }
    }

    async fn paused(&self, error: &Error, pause: &mut Duration) {
        tracing::warn!(
            target: "ducktape::client",
            event = "node_away",
            node = %self.base,
            pause_ms = pause.as_millis() as u64,
            %error,
            "the node did not answer; the client asks it again"
        );
        tokio::time::sleep(*pause).await;
        *pause = (*pause * 2).min(AWAY_LAST);
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub async fn status(&self) -> Result<Status> {
        let status: Status = self
            .answering(move |_| async move {
                if let Some((session, carried)) = self.session_for(route::STATUS) {
                    let heard = session.asked(self, carried, None, Vec::new()).await?;
                    return heard.answered().await;
                }
                let response = self.http.get(self.url(route::STATUS)).send().await?;
                answered(response).await
            })
            .await?;
        self.heard_status(&status);
        Ok(status)
    }

    pub async fn build(&self) -> Result<Option<String>> {
        let body = self
            .answering(move |used| async move {
                let asked = self
                    .read(self.http.get(self.url(route::HEALTH)), &used)
                    .await?;
                let response = asked.send().await?;
                Ok(response.error_for_status()?.bytes().await?)
            })
            .await?;
        Ok(built(&body))
    }

    /// The current epoch's members and, for each validator, the newest
    /// block this node applied that it heard the validator's finalize vote
    /// for (`wire::PeerStatus`).
    pub async fn network(&self) -> Result<Network> {
        self.fetch(route::NETWORK).await
    }

    pub async fn halo_self(&self) -> Result<HaloSelf> {
        self.fetch(route::HALO_SELF).await
    }

    pub async fn listed(&self) -> Result<()> {
        let response = self.http.get(self.url(route::LISTED)).send().await?;
        let status = response.status();
        let body = response.bytes().await?;
        match status {
            StatusCode::OK => Ok(()),
            status => Err(unanswered(status, &body)),
        }
    }

    pub async fn call_lane(&self, call: &crate::wire::LaneCall) -> Result<Vec<u8>> {
        self.post(route::LANE_CALL, call).await
    }

    /// The UDP port the node's relay takes live tracks at, `None` when it bound none.
    pub async fn live_port(&self) -> Result<Option<u16>> {
        self.fetch(live_wire::PORT_ROUTE).await
    }

    pub async fn submit(&self, frame: Vec<u8>, preconfirm: Preconfirm) -> Result<Submitted> {
        self.post(route::SUBMIT, &Submit { frame, preconfirm })
            .await
    }

    pub async fn land(&self, frame: &Frame) -> Result<(u64, Receipt)> {
        let pooled = self.pool(frame, Preconfirm::Off).await?;
        self.landed(frame, pooled.blocks).await
    }

    pub async fn pool(
        &self,
        frame: &Frame,
        preconfirm: Preconfirm,
    ) -> Result<Pooled<impl Stream<Item = Result<Change>> + Unpin>> {
        let blocks = self.changes(RECENT).await?;
        let prediction = match self.submit(frame.encode(), preconfirm).await {
            Ok(Submitted::Preconfirmed(receipt)) => Some(receipt),
            sent => known(sent).map(|()| None)?,
        };
        Ok(Pooled { prediction, blocks })
    }

    pub async fn land_blobs(&self, frame: &Frame, uploads: Vec<Upload>) -> Result<(u64, Receipt)> {
        let blocks = self.changes(RECENT).await?;
        known(self.put_blobs(frame, uploads).await)?;
        self.landed(frame, blocks).await
    }

    pub async fn land_framed(&self, frame: &Frame, framed: Vec<Vec<u8>>) -> Result<(u64, Receipt)> {
        let blocks = self.changes(RECENT).await?;
        known(self.put_framed(frame, framed).await)?;
        self.landed(frame, blocks).await
    }

    pub async fn play(
        &self,
        body: chain_frame::frame::Body,
        preconfirm: Preconfirm,
    ) -> Result<Submitted> {
        self.post(route::FORK_AS, &Play { body, preconfirm }).await
    }

    pub async fn land_played(&self, body: &chain_frame::frame::Body) -> Result<(u64, Receipt)> {
        let blocks = self.changes(RECENT).await?;
        known(self.play(body.clone(), Preconfirm::Off).await)?;
        let frame = Frame {
            body: body.clone(),
            proof: Vec::new(),
        };
        self.landed(&frame, blocks).await
    }

    pub async fn advance(&self, height: u64) -> Result<u64> {
        self.post(route::FORK_ADVANCE, &height).await
    }

    pub async fn landed(
        &self,
        frame: &Frame,
        mut blocks: impl Stream<Item = Result<Change>> + Unpin,
    ) -> Result<(u64, Receipt)> {
        let submission = frame.body.submission();
        let id = submission.id();
        let last = submission.anchor.height + ANCHOR_WINDOW;
        while let Some(change) = blocks.next().await {
            let height = change?.height;
            let carried = self.carried(height, &id).await?;
            match landing(height, last, carried) {
                Landing::Carried(receipt) => return Ok((height, receipt)),
                Landing::AgedOut => return Err(Error::Unlanded),
                Landing::Waiting => {}
            }
        }
        Err(Error::Closed)
    }

    async fn carried(&self, height: u64, id: &SubmissionId) -> Result<Option<Receipt>> {
        let ask = BlockAsk {
            by: BlockRef::Height(height),
            most: 0,
        };
        let Some(block) = self.block(ask).await? else {
            return Ok(None);
        };
        let tx = block.txs.into_iter().find(|tx| &tx.hash == id);
        Ok(tx.and_then(|tx| tx.receipt))
    }

    pub async fn query(&self, layer: Layer, frame: Vec<u8>) -> Result<Vec<u8>> {
        let ask = Ask::Signed(frame);
        self.post(route::QUERY, &Query { layer, ask }).await
    }

    pub async fn query_unsigned(
        &self,
        layer: Layer,
        target: &str,
        payload: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let ask = Ask::Unsigned {
            target: target.to_owned(),
            payload,
        };
        self.post(route::QUERY, &Query { layer, ask }).await
    }

    pub async fn ask(&self, layer: Layer, target: &str, payload: Vec<u8>) -> Result<Vec<u8>> {
        let query = |ask| abi::encode(&Query { layer, ask });
        self.signed(route::QUERY, target, payload, query).await
    }

    pub async fn scan(&self, layer: Layer, target: &str, scan: &Scan) -> Result<Vec<Entry>> {
        let query = |ask| abi::encode(&Query { layer, ask });
        self.signed(route::SCAN, target, abi::encode(scan), query)
            .await
    }

    pub async fn pin(&self) -> Result<PinnedHead> {
        self.pinned_by(SessionRoute::Pin).await
    }

    pub async fn pin_close(&self) -> Result<PinnedHead> {
        self.pinned_by(SessionRoute::PinClose).await
    }

    async fn pinned_by(&self, pinning: SessionRoute) -> Result<PinnedHead> {
        let own = || Arc::new(Session::new());
        let session = &self.session.clone().unwrap_or_else(own);
        let pinned = move |used: Used| async move {
            let pass = self.passed(&used).await?;
            session.pinned(self, pinning, pass).await
        };
        self.answering(pinned).await
    }

    pub async fn scan_pinned(&self, pin: u64, target: &str, scan: &Scan) -> Result<Vec<Entry>> {
        let pinned = |ask| {
            let query = Query {
                layer: Layer::Confirmed,
                ask,
            };
            abi::encode(&PinnedScan { pin, query })
        };
        self.signed(route::SCAN_PINNED, target, abi::encode(scan), pinned)
            .await
    }

    async fn signed<T: BorshDeserialize>(
        &self,
        route: &str,
        target: &str,
        payload: Vec<u8>,
        body: impl Fn(Ask) -> Vec<u8>,
    ) -> Result<T> {
        let body = &body;
        self.answering(move |used| {
            let payload = payload.clone();
            async move {
                let ask = self.asking(target, payload, &used).await?;
                if let Some((session, carried)) = self.session_for(route) {
                    let pass = self.passed(&used).await?;
                    let heard = session.asked(self, carried, pass, body(ask)).await?;
                    return heard.answered().await;
                }
                let asked = self.read(self.http.post(self.url(route)), &used).await?;
                let response = asked.body(body(ask)).send().await?;
                answered(response).await
            }
        })
        .await
    }

    async fn asking(&self, target: &str, payload: Vec<u8>, used: &Used) -> Result<Ask> {
        let Some(key) = &self.asker else {
            return Ok(Ask::Unsigned {
                target: target.to_owned(),
                payload,
            });
        };
        let anchor = self.anchored(used).await?;
        let frame = Frame::sign_query(key, anchor.network.as_bytes(), anchor.tip, target, payload);
        Ok(Ask::Signed(frame.encode()))
    }

    pub async fn blob(&self, id: BlobId) -> Result<Option<Vec<u8>>> {
        self.post(route::BLOB_GET, &id).await
    }

    pub async fn put_blobs(&self, frame: &Frame, uploads: Vec<Upload>) -> Result<Submitted> {
        let mut pieces = Vec::new();
        let mut entry_ends = Vec::new();
        let mut at = 0;
        for upload in uploads {
            let len = tokio::fs::metadata(&upload.path).await?.len();
            let header = blob::header(&upload.kind, len);
            at += header.len() as u64 + len;
            entry_ends.push(at);
            pieces.push(Piece::Bytes(header.into()));
            pieces.push(Piece::File {
                path: upload.path,
                len,
            });
        }
        self.put_pieces(frame, &pieces, &entry_ends).await
    }

    pub async fn put_framed(&self, frame: &Frame, framed: Vec<Vec<u8>>) -> Result<Submitted> {
        let entry_ends: Vec<u64> = framed
            .iter()
            .scan(0, |at, bytes| {
                *at += bytes.len() as u64;
                Some(*at)
            })
            .collect();
        let pieces: Vec<Piece> = framed
            .into_iter()
            .map(|bytes| Piece::Bytes(bytes.into()))
            .collect();
        self.put_pieces(frame, &pieces, &entry_ends).await
    }

    async fn put_pieces(
        &self,
        frame: &Frame,
        pieces: &[Piece],
        entry_ends: &[u64],
    ) -> Result<Submitted> {
        let encoded = frame.encode();
        let mut opening = (encoded.len() as u32).to_le_bytes().to_vec();
        opening.extend_from_slice(&encoded);
        let total: u64 = pieces.iter().map(Piece::size).sum();
        let fits_one_request = total <= PUT_SLICE_BYTES;
        if fits_one_request {
            return self
                .answering(move |used| {
                    let body =
                        std::iter::once(once(opening.clone())).chain(spans(pieces, 0, total));
                    let parts = body.collect();
                    async move { self.put_body(route::BLOB_PUT, parts, &used).await }
                })
                .await;
        }
        self.put_sliced(&opening, pieces, entry_ends, total).await
    }

    async fn put_sliced(
        &self,
        opening: &[u8],
        pieces: &[Piece],
        entry_ends: &[u64],
        total: u64,
    ) -> Result<Submitted> {
        let mut held: u64 = 0;
        let mut pause = AWAY_FIRST;
        loop {
            let end = part_end(entry_ends, held, total);
            let sent =
                (self.put_part(opening, held, spans(pieces, held, end), &Used::default())).await;
            let answer = match sent {
                Ok(answer) => answer,
                Err(cut) if self.patient && away(&cut) => {
                    self.paused(&cut, &mut pause).await;
                    let asked = self.answering(move |used| async move {
                        self.put_part(opening, held, Vec::new(), &used).await
                    });
                    match asked.await? {
                        PartPut::Held(now) => {
                            held = now;
                            continue;
                        }
                        submitted => submitted,
                    }
                }
                Err(cut) => match self.resumed(opening, held, cut).await? {
                    PartPut::Held(now) => {
                        held = now;
                        continue;
                    }
                    submitted => submitted,
                },
            };
            pause = AWAY_FIRST;
            let now = match answer {
                PartPut::Submitted(submitted) => return Ok(submitted),
                PartPut::Held(now) => now,
            };
            let progressed = now > held;
            if !progressed {
                return Err(Error::Unheld { held });
            }
            held = now;
        }
    }

    async fn resumed(&self, opening: &[u8], held: u64, cut: Error) -> Result<PartPut> {
        let refused = matches!(cut, Error::Refused(_));
        if refused {
            return Err(cut);
        }
        let answer = match (self.put_part(opening, held, Vec::new(), &Used::default())).await {
            Ok(answer) => answer,
            Err(Error::Refused(refusal)) => return Err(Error::Refused(refusal)),
            Err(_) => return Err(cut),
        };
        let PartPut::Held(now) = answer else {
            return Ok(answer);
        };
        let stalled = now == held;
        if stalled {
            return Err(cut);
        }
        Ok(answer)
    }

    async fn put_part(
        &self,
        opening: &[u8],
        from: u64,
        spans: Vec<Part>,
        used: &Used,
    ) -> Result<PartPut> {
        let head = [opening, &from.to_le_bytes()].concat();
        let body = std::iter::once(once(head)).chain(spans);
        self.put_body(route::BLOB_PUT_PART, body.collect(), used)
            .await
    }

    async fn put_body<T: BorshDeserialize>(
        &self,
        route: &str,
        parts: Vec<Part>,
        used: &Used,
    ) -> Result<T> {
        let body = reqwest::Body::wrap_stream(futures::stream::iter(parts).flatten());
        let asked = self
            .read(self.http.post(self.url(route)).body(body), used)
            .await?;
        let response = asked.send().await?;
        answered(response).await
    }

    pub async fn held(
        &self,
        role: &str,
        bundle: u64,
        key: &commonware_cryptography::ed25519::PrivateKey,
    ) -> Result<u64> {
        let mut changes = self.changes(role).await?;
        loop {
            let status = self.status().await?;
            let frame = Frame::sign_query(
                key,
                status.network.as_bytes(),
                status.anchor(),
                role,
                abi::encode(&blob::contract::Query::Bundle { n: bundle }),
            );
            let answer = self.query(Layer::Confirmed, frame.encode()).await?;
            let reply = abi::decode(&answer).map_err(Error::Decode)?;
            let blob::contract::Reply::Bundle(recorded) = reply else {
                return Err(Error::Decode(Refusal::new(
                    reason::INVALID_INPUT,
                    "the blobs Bundle query answered a different reply",
                )));
            };
            if let Some(since) = recorded.and_then(|recorded| recorded.held_since()) {
                return Ok(since);
            }
            let Some(change) = changes.next().await else {
                return Err(Error::Closed);
            };
            change?;
        }
    }

    pub async fn hold_blobs(&self, hold: &Frame) -> Result<Heights> {
        let response = self
            .answering(move |_| async move {
                let asked = self.http.post(self.url(route::BLOBS_HOLD));
                let response = asked.body(hold.encode()).send().await?;
                let status = response.status();
                if status != StatusCode::OK {
                    let body = response.bytes().await?;
                    return Err(unanswered(status, &body));
                }
                Ok(response)
            })
            .await?;
        let body: Body = Box::pin(response.bytes_stream());
        let heights =
            futures::stream::unfold((body, Vec::new()), |(mut body, mut read)| async move {
                loop {
                    if let Some(height) = framed_height(&mut read) {
                        return Some((height, (body, read)));
                    }
                    match body.next().await {
                        Some(Ok(bytes)) => read.extend_from_slice(&bytes),
                        Some(Err(error)) => return Some((Err(error.into()), (body, read))),
                        None => return None,
                    }
                }
            });
        Ok(Box::pin(heights))
    }

    pub async fn blobs(&self, ids: &[BlobId]) -> Result<Vec<crate::wire::Served>> {
        self.blob_stream(ids.to_vec()).await?.try_collect().await
    }

    pub async fn blob_stream(
        &self,
        ids: Vec<BlobId>,
    ) -> Result<impl Stream<Item = Result<crate::wire::Served>> + Send + use<>> {
        answers(
            self.clone(),
            route::BLOBS,
            abi::encode(&ids),
            Answer::default(),
        )
        .await
    }

    pub async fn blob_ranges(
        &self,
        ranges: &[(BlobId, u64, u64)],
    ) -> Result<impl Stream<Item = Result<crate::wire::Served>> + Send> {
        let answer = Answer {
            layout: Layout::Ranges(ranges.iter().map(|(_, _, len)| *len).collect()),
            ..Answer::default()
        };
        answers(
            self.clone(),
            route::BLOBS_RANGES,
            abi::encode(&ranges),
            answer,
        )
        .await
    }

    pub async fn blobs_held(&self, ids: &[BlobId]) -> Result<Vec<bool>> {
        self.post(route::BLOBS_HELD, &ids).await
    }

    pub async fn missing_blobs(&self) -> Result<Vec<BlobId>> {
        self.fetch(route::BLOB_MISSING).await
    }

    pub async fn blob_holdings(
        &self,
        ask: &crate::wire::storage::HoldingsAsk,
    ) -> Result<crate::wire::storage::HoldingsPage> {
        self.post(route::STORAGE_HOLDINGS, ask).await
    }

    pub async fn programs(&self) -> Result<BTreeMap<ProgramId, BlobId>> {
        self.fetch(route::PROGRAMS).await
    }

    pub async fn blocks(&self, page: Blocks) -> Result<Page> {
        self.post(route::BLOCKS, &page).await
    }

    pub async fn block(&self, ask: BlockAsk) -> Result<Option<Finalized>> {
        self.post(route::BLOCK, &ask).await
    }

    pub async fn tx(&self, ask: TxAsk) -> Result<Option<Located>> {
        self.post(route::TX, &ask).await
    }

    pub async fn block_facts(&self, ask: FactsAsk) -> Result<FactsPage> {
        self.post(route::BLOCK_FACTS, &ask).await
    }

    pub async fn txs(&self, range: TxRange) -> Result<TxPage> {
        self.post(route::TXS, &range).await
    }

    pub async fn prove(&self, asked: &light::Prove) -> Result<light::Proved> {
        self.post(route::PROVE, asked).await
    }

    pub async fn prove_protocol(
        &self,
        at: &crate::wire::ProtocolAt,
    ) -> Result<crate::wire::ProtocolProof> {
        self.post(route::PROVE_PROTOCOL, at).await
    }

    pub async fn prove_pinned(&self, pin: u64, asked: &light::Prove) -> Result<light::Proved> {
        let pinned = crate::wire::PinnedProve {
            pin,
            prove: asked.clone(),
        };
        self.post(route::PROVE_PINNED, &pinned).await
    }

    pub async fn activity(&self, query: &activity::Query) -> Result<activity::Reply> {
        self.post(route::ACTIVITY, query).await
    }

    pub async fn opened(&self, route: &str, body: Vec<u8>) -> Result<reqwest::Response> {
        let asked = self
            .read(self.http.post(self.url(route)).body(body), &Used::default())
            .await?;
        let response = asked.send().await?;
        let status = response.status();
        let answered = status == StatusCode::OK;
        if !answered {
            let body = response.bytes().await?;
            return Err(unanswered(status, &body));
        }
        Ok(response)
    }

    pub async fn logs(&self) -> Result<Vec<String>> {
        self.fetch(route::LOGS).await
    }

    pub async fn admin(&self, frame: Vec<u8>) -> Result<()> {
        self.post_raw(route::ADMIN, frame).await
    }

    pub async fn relayed(&self, route: &str, body: Vec<u8>) -> Result<(u16, Vec<u8>)> {
        let asked = self
            .read(self.http.post(self.url(route)).body(body), &Used::default())
            .await?;
        let response = asked.send().await?;
        let status = response.status().as_u16();
        Ok((status, response.bytes().await?.to_vec()))
    }

    pub async fn set_up(
        &self,
        code: &node_seal::SetupCode,
        ask: &crate::wire::SetupAsk,
    ) -> Result<crate::wire::SetupAnswer> {
        let unsealed = |unsealed: node_seal::Unsealed| crate::Error::Setup(unsealed.to_string());
        let closed = code.close(&abi::encode(ask)).map_err(unsealed)?;
        let asked = self.http.post(self.url(route::SETUP)).body(closed);
        let response = asked.send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if !status.is_success() {
            return Err(crate::Error::Failed {
                status: status.as_u16(),
                sentence: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let opened = code.open(&bytes).map_err(unsealed)?;
        abi::decode(&opened).map_err(crate::Error::Decode)
    }

    pub async fn metrics(&self) -> Result<String> {
        let asked = self
            .read(self.http.get(self.url(route::METRICS)), &Used::default())
            .await?;
        let response = asked.send().await?;
        Ok(response.error_for_status()?.text().await?)
    }

    pub async fn changes(
        &self,
        program: &str,
    ) -> Result<impl Stream<Item = Result<Change>> + Unpin + use<>> {
        self.socket(format!("{}/{program}", route::CHANGES)).await
    }

    pub async fn follow(
        &self,
        program: &str,
        prefixes: &[Vec<u8>],
    ) -> Result<impl Stream<Item = Result<Pushed>> + Unpin + use<>> {
        let words: Vec<String> = prefixes
            .iter()
            .map(|prefix| format!("prefix={}", hex::encode(prefix)))
            .collect();
        let path = format!("{}/{program}?{}&seed", route::WATCH, words.join("&"));
        self.socket::<Pushed>(path).await
    }

    pub async fn capabilities(&self) -> Result<Vec<String>> {
        self.fetch(route::CAPABILITIES).await
    }

    pub async fn heads(&self) -> Result<impl Stream<Item = Result<Head>> + Unpin> {
        let anchor = self.anchor.clone();
        let heads = self.socket::<Head>(route::HEADS.to_owned()).await?;
        Ok(heads.inspect(move |head| {
            if let Ok(head) = head {
                heard_head(&anchor, head);
            }
        }))
    }

    async fn socket<T: BorshDeserialize + Send + 'static>(
        &self,
        path: String,
    ) -> Result<impl Stream<Item = Result<T>> + Unpin + use<T>> {
        let base = format!("{}{path}", self.base.replacen("http", "ws", 1));
        let asks_already = path.contains('?');
        let joint = match asks_already {
            true => '&',
            false => '?',
        };
        let socket = self
            .answering(|used| {
                let base = base.clone();
                async move {
                    let url = match self.passed(&used).await? {
                        Some(pass) => format!("{base}{joint}{READ_PARAM}={pass}"),
                        None => base,
                    };
                    let unbounded = WebSocketConfig {
                        max_message_size: None,
                        max_frame_size: None,
                        ..WebSocketConfig::default()
                    };
                    self.websocket(url, Some(unbounded))
                        .await
                        .map_err(handshake_refused)
                }
            })
            .await?;
        let (heard, received) = tokio::sync::mpsc::unbounded_channel();
        let reading = tokio::spawn(read_changes(socket, heard));
        Ok(Changes {
            received,
            reading: reading.abort_handle(),
        })
    }

    pub async fn websocket(
        &self,
        url: String,
        config: Option<WebSocketConfig>,
    ) -> std::result::Result<Socket, tokio_tungstenite::tungstenite::Error> {
        #[cfg(unix)]
        if let Some(path) = &self.unix {
            let local = tokio::net::UnixStream::connect(path.as_path()).await?;
            let (socket, _) =
                tokio_tungstenite::client_async_with_config(url, local, config).await?;
            return Ok(Box::new(socket));
        }
        let request = url.into_client_request()?;
        let stream = self.tcp(&request).await?;
        let (socket, _) =
            tokio_tungstenite::client_async_tls_with_config(request, stream, config, None).await?;
        Ok(Box::new(socket))
    }

    async fn tcp(
        &self,
        request: &Request,
    ) -> std::result::Result<tokio::net::TcpStream, tokio_tungstenite::tungstenite::Error> {
        use tokio_tungstenite::tungstenite::Error as Ws;
        let uri = request.uri();
        let host = uri.host().ok_or(Ws::Url(UrlError::NoHostName))?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let port = match (uri.port_u16(), uri.scheme_str()) {
            (Some(port), _) => port,
            (None, Some("wss")) => 443,
            (None, Some("ws")) => 80,
            (None, _) => return Err(Ws::Url(UrlError::UnsupportedUrlScheme)),
        };
        let stream = tokio::net::TcpStream::connect((host, port)).await?;
        if let Some(keepalive) = self.keepalive {
            socket2::SockRef::from(&stream).set_tcp_keepalive(&keepalive.tcp())?;
        }
        Ok(stream)
    }

    fn url(&self, route: &str) -> String {
        format!("{}{route}", self.base)
    }

    async fn fetch<T: BorshDeserialize>(&self, route: &str) -> Result<T> {
        self.answering(move |used| async move {
            let asked = self.read(self.http.get(self.url(route)), &used).await?;
            let response = asked.send().await?;
            answered(response).await
        })
        .await
    }

    pub async fn post<B: BorshSerialize, T: BorshDeserialize>(
        &self,
        route: &str,
        body: &B,
    ) -> Result<T> {
        self.post_raw(route, abi::encode(body)).await
    }

    async fn post_raw<T: BorshDeserialize>(&self, route: &str, body: Vec<u8>) -> Result<T> {
        let body = bytes::Bytes::from(body);
        self.answering(move |used| {
            let body = body.clone();
            async move {
                if let Some((session, carried)) = self.session_for(route) {
                    let pass = self.passed(&used).await?;
                    let heard = session.asked(self, carried, pass, body.to_vec()).await?;
                    return heard.answered().await;
                }
                let asked = self.read(self.http.post(self.url(route)), &used).await?;
                let response = asked.body(body).send().await?;
                answered(response).await
            }
        })
        .await
    }
}

#[derive(Clone, Default)]
struct Used(Arc<Mutex<Sent>>);

#[derive(Clone, Default)]
struct Sent {
    pass: Option<String>,
    anchor: Option<Tip>,
}

impl Used {
    fn held(&self) -> std::sync::MutexGuard<'_, Sent> {
        held(&self.0)
    }

    fn sent(&self) -> Sent {
        self.held().clone()
    }
}

fn held<T>(at: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    at.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn heard_head(at: &Mutex<Option<Anchor>>, head: &Head) {
    let mut holding = held(at);
    let Some(anchor) = holding.as_mut() else {
        return;
    };
    let newer = anchor.tip.height < head.height;
    if newer {
        anchor.tip = Tip {
            height: head.height,
            id: head.id,
        };
    }
}

pub struct Upload {
    pub kind: String,
    pub path: std::path::PathBuf,
}

struct Changes<T> {
    received: tokio::sync::mpsc::UnboundedReceiver<Result<T>>,
    reading: tokio::task::AbortHandle,
}

impl<T> Stream for Changes<T> {
    type Item = Result<T>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<T>>> {
        self.received.poll_recv(cx)
    }
}

impl<T> Drop for Changes<T> {
    fn drop(&mut self) {
        self.reading.abort();
    }
}

const LOCAL: &str = "http://localhost";

pub trait Wire:
    Stream<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
    + futures::Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
    + Send
    + Unpin
{
}

impl<T> Wire for T where
    T: Stream<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + futures::Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
        + Send
        + Unpin
{
}

pub type Socket = Box<dyn Wire>;

async fn read_changes<T: BorshDeserialize>(
    mut socket: Socket,
    heard: tokio::sync::mpsc::UnboundedSender<Result<T>>,
) {
    while let Some(message) = socket.next().await {
        let change = match message {
            Ok(Message::Binary(bytes)) => abi::decode(&bytes).map_err(Error::Decode),
            Ok(_) => continue,
            Err(error) => Err(Error::Ws(Box::new(error))),
        };
        if heard.send(change).is_err() {
            return;
        }
    }
}

type Part = std::pin::Pin<Box<dyn Stream<Item = std::io::Result<bytes::Bytes>> + Send>>;

const PUT_SLICE_BYTES: u64 = 64 << 20;

fn part_end(entry_ends: &[u64], held: u64, total: u64) -> u64 {
    let slice_end = held.saturating_add(PUT_SLICE_BYTES).min(total);
    let last_whole_entry = entry_ends
        .iter()
        .copied()
        .take_while(|end| *end <= slice_end)
        .last()
        .filter(|end| *end > held);
    last_whole_entry.unwrap_or(slice_end)
}

enum Piece {
    Bytes(bytes::Bytes),
    File { path: std::path::PathBuf, len: u64 },
}

impl Piece {
    fn size(&self) -> u64 {
        match self {
            Piece::Bytes(bytes) => bytes.len() as u64,
            Piece::File { len, .. } => *len,
        }
    }

    fn span(&self, lo: u64, hi: u64) -> Part {
        match self {
            Piece::Bytes(bytes) => Box::pin(futures::stream::once(futures::future::ready(Ok(
                bytes.slice(lo as usize..hi as usize),
            )))),
            Piece::File { path, .. } => {
                let opened = file_span(path.clone(), lo, hi);
                Box::pin(futures::stream::once(opened).try_flatten())
            }
        }
    }
}

async fn file_span(
    path: std::path::PathBuf,
    lo: u64,
    hi: u64,
) -> std::io::Result<tokio_util::io::ReaderStream<tokio::io::Take<tokio::fs::File>>> {
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
    let mut file = tokio::fs::File::open(&path).await?;
    file.seek(std::io::SeekFrom::Start(lo)).await?;
    Ok(tokio_util::io::ReaderStream::new(file.take(hi - lo)))
}

fn spans(pieces: &[Piece], start: u64, end: u64) -> Vec<Part> {
    let mut spans = Vec::new();
    let mut at = 0;
    for piece in pieces {
        let size = piece.size();
        let lo = start.saturating_sub(at).min(size);
        let hi = end.saturating_sub(at).min(size);
        at += size;
        let outside = lo == hi;
        if outside {
            continue;
        }
        spans.push(piece.span(lo, hi));
    }
    spans
}

fn once(bytes: Vec<u8>) -> Part {
    Box::pin(futures::stream::once(futures::future::ready(Ok(
        bytes::Bytes::from(bytes),
    ))))
}

async fn answered<T: BorshDeserialize>(response: reqwest::Response) -> Result<T> {
    let status = response.status();
    let body = response.bytes().await?;
    read_as(status, &body)
}

fn read_as<T: BorshDeserialize>(status: StatusCode, body: &[u8]) -> Result<T> {
    match status {
        StatusCode::OK => abi::decode(body).map_err(Error::Decode),
        status => Err(unanswered(status, body)),
    }
}

fn handshake_refused(error: tokio_tungstenite::tungstenite::Error) -> Error {
    use tokio_tungstenite::tungstenite::Error as Ws;
    let Ws::Http(response) = &error else {
        return Error::from(error);
    };
    let refused = response.status() == StatusCode::BAD_REQUEST;
    let Some(body) = response.body().as_deref().filter(|_| refused) else {
        return Error::from(error);
    };
    unanswered(StatusCode::BAD_REQUEST, body)
}

fn unanswered(status: StatusCode, body: &[u8]) -> Error {
    match status {
        StatusCode::BAD_REQUEST => match abi::decode::<Refusal>(body) {
            Ok(refusal) => Error::Refused(refusal),
            Err(refusal) => Error::Decode(refusal),
        },
        status => Error::Failed {
            status: status.as_u16(),
            sentence: String::from_utf8_lossy(body).into_owned(),
        },
    }
}

pub type Heights = std::pin::Pin<Box<dyn Stream<Item = Result<u64>> + Send>>;

/// A head the node pinned for this client, held until this value is dropped.
pub struct PinnedHead {
    pub pinned: Pinned,
    _held: Box<dyn Send>,
}

fn framed_pinned(read: &mut Vec<u8>) -> Option<Result<Pinned>> {
    let len = u32::from_le_bytes(*read.first_chunk::<4>()?) as usize;
    let pinned = read.get(4..4 + len)?;
    let parsed = abi::decode(pinned).map_err(Error::Decode);
    read.drain(..4 + len);
    Some(parsed)
}

fn framed_height(read: &mut Vec<u8>) -> Option<Result<u64>> {
    let len = u32::from_le_bytes(*read.first_chunk::<4>()?) as usize;
    let height = read.get(4..4 + len)?;
    let parsed = <[u8; 8]>::try_from(height)
        .map(u64::from_le_bytes)
        .map_err(|_| {
            Error::Decode(Refusal::new(
                reason::PROTOCOL,
                "a held height is not eight bytes",
            ))
        });
    read.drain(..4 + len);
    Some(parsed)
}

type Body = std::pin::Pin<Box<dyn Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>;

type Chunks = std::pin::Pin<Box<dyn Stream<Item = Result<bytes::Bytes>> + Send>>;

async fn answers(
    client: Client,
    route: &'static str,
    body: Vec<u8>,
    answer: Answer,
) -> Result<impl Stream<Item = Result<crate::wire::Served>> + Send> {
    let body = bytes::Bytes::from(body);
    let asking = &client;
    let response = asking
        .answering(move |used| {
            let body = body.clone();
            async move {
                if let Some((session, carried)) = asking.session_for(route) {
                    let pass = asking.passed(&used).await?;
                    let heard = session.asked(asking, carried, pass, body.to_vec()).await?;
                    if heard.status != StatusCode::OK {
                        let status = heard.status;
                        let body = heard.whole().await?;
                        return Err(unanswered(status, &body));
                    }
                    return Ok(heard.chunks());
                }
                let asked = (asking.read(asking.http.post(asking.url(route)), &used)).await?;
                let asked = asked.header(crate::wire::OUTCOMES_HEADER, "1");
                let response = asked.body(body).send().await?;
                let status = response.status();
                if status != StatusCode::OK {
                    let body = response.bytes().await?;
                    return Err(unanswered(status, &body));
                }
                let chunks: Chunks = Box::pin(response.bytes_stream().map_err(Error::from));
                Ok(chunks)
            }
        })
        .await?;
    let reading = Reading {
        body: response,
        answer,
    };
    Ok(futures::stream::unfold(Some(reading), next_blob))
}

struct Reading {
    body: Chunks,
    answer: Answer,
}

async fn next_blob(
    reading: Option<Reading>,
) -> Option<(Result<crate::wire::Served>, Option<Reading>)> {
    let mut reading = reading?;
    loop {
        match reading.answer.take() {
            Ok(Taken::Blob(framed)) => return Some((Ok(framed), Some(reading))),
            Ok(Taken::Ended) => return None,
            Ok(Taken::Wanting) => {}
            Err(error) => return Some((Err(error), None)),
        }
        match reading.body.next().await {
            Some(Ok(bytes)) => reading.answer.held.extend_from_slice(&bytes),
            Some(Err(error)) => return Some((Err(error), None)),
            None => return Some((Err(Error::Short), None)),
        }
    }
}

#[derive(Default)]
struct Answer {
    held: Vec<u8>,
    left: Option<u32>,
    layout: Layout,
}

#[derive(Default)]
enum Layout {
    #[default]
    Framed,
    Ranges(std::collections::VecDeque<u64>),
}

enum Taken {
    Blob(crate::wire::Served),
    Wanting,
    Ended,
}

impl Answer {
    fn take(&mut self) -> Result<Taken> {
        let Some(left) = self.left else {
            return self.counted();
        };
        if left == 0 {
            return Ok(Taken::Ended);
        }
        let Some((framed, used)) = self.layout.item(&self.held)? else {
            return Ok(Taken::Wanting);
        };
        self.held.drain(..used);
        self.left = Some(left - 1);
        Ok(Taken::Blob(framed))
    }

    fn counted(&mut self) -> Result<Taken> {
        let Some(count) = self.held.first_chunk::<4>() else {
            return Ok(Taken::Wanting);
        };
        let count = u32::from_le_bytes(*count);
        let wrong_count =
            matches!(&self.layout, Layout::Ranges(lengths) if count as usize != lengths.len());
        if wrong_count {
            return Err(Error::Decode(Refusal::new(
                reason::PROTOCOL,
                "range answer count differs from the request",
            )));
        }
        self.left = Some(count);
        self.held.drain(..4);
        self.take()
    }
}

impl Layout {
    fn item(&mut self, held: &[u8]) -> Result<Option<Item>> {
        match self {
            Layout::Framed => item(held),
            Layout::Ranges(lengths) => {
                let Some(len) = lengths.front() else {
                    return Err(Error::Decode(Refusal::new(
                        reason::PROTOCOL,
                        "range answer has an extra item",
                    )));
                };
                let read = range_item(held, *len)?;
                if read.is_some() {
                    lengths.pop_front();
                }
                Ok(read)
            }
        }
    }
}

fn range_item(held: &[u8], len: u64) -> Result<Option<Item>> {
    let len = usize::try_from(len).map_err(|_| {
        Error::Decode(Refusal::new(
            reason::PROTOCOL,
            "range length does not fit this platform",
        ))
    })?;
    crate::wire::Served::ranged(held, len).map_err(Error::Decode)
}

type Item = (crate::wire::Served, usize);

fn item(held: &[u8]) -> Result<Option<Item>> {
    crate::wire::Served::framed(held).map_err(Error::Decode)
}

impl Error {
    pub fn without_url(self) -> Error {
        match self {
            Error::Http(error) => Error::Http(error.without_url()),
            error => error,
        }
    }

    pub fn transient(&self) -> Option<&'static str> {
        match self {
            Error::Http(error) => http_transient(error),
            Error::Failed { status, .. } => status_transient(*status),
            Error::Short => Some("source_dropped"),
            Error::Io(_)
            | Error::Ws(_)
            | Error::Decode(_)
            | Error::Refused(_)
            | Error::Closed
            | Error::Unlanded
            | Error::Unheld { .. }
            | Error::Cut
            | Error::Missing(_)
            | Error::Misnamed(_)
            | Error::Setup(_) => None,
        }
    }
}

pub fn known<T>(sent: Result<T>) -> Result<()> {
    match sent {
        Ok(_) => Ok(()),
        Err(Error::Refused(refusal)) if refusal.reason == reason::DUPLICATE => Ok(()),
        Err(error) => Err(error),
    }
}

fn away(error: &Error) -> bool {
    let busy = |status: u16| matches!(status, 429 | 502 | 503 | 504);
    match error {
        Error::Failed { status, .. } => busy(*status),
        Error::Http(error) => {
            let untrusted = causes(error).any(|cause| cause.is::<rustls::Error>());
            let answered_busy = error.status().is_some_and(|status| busy(status.as_u16()));
            let unanswered = error.is_connect()
                || error.is_request()
                || error.is_body()
                || error.is_decode()
                || error.is_timeout();
            !untrusted && (answered_busy || unanswered)
        }
        Error::Ws(error) => {
            use tokio_tungstenite::tungstenite::Error as Ws;
            match error.as_ref() {
                Ws::Io(_) | Ws::ConnectionClosed | Ws::AlreadyClosed => true,
                Ws::Http(response) => busy(response.status().as_u16()),
                _ => false,
            }
        }
        Error::Short => true,
        _ => false,
    }
}

fn http_transient(error: &reqwest::Error) -> Option<&'static str> {
    let untrusted = causes(error).any(|cause| cause.is::<rustls::Error>());
    if untrusted {
        return None;
    }
    if error.is_connect() {
        return Some("source_unreachable");
    }
    let dropped = error.is_request() || error.is_body() || error.is_decode();
    dropped.then_some("source_dropped")
}

fn causes<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |&error| {
        let wrapped = error
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref);
        match wrapped {
            Some(inner) => Some(inner as &(dyn std::error::Error + 'static)),
            None => error.source(),
        }
    })
}

fn status_transient(status: u16) -> Option<&'static str> {
    let status = StatusCode::from_u16(status).ok()?;
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Some("source_busy");
    }
    status.is_server_error().then_some("source_failed")
}

#[derive(serde::Deserialize)]
struct Built {
    build: BuiltBy,
}

#[derive(serde::Deserialize)]
struct BuiltBy {
    commit: Option<String>,
}

fn built(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Built>(body).ok()?.build.commit
}

mod read;
pub use read::Leaf;

mod session;
use session::Session;

enum Landing {
    Carried(Receipt),
    AgedOut,
    Waiting,
}

fn landing(height: u64, last: u64, carried: Option<Receipt>) -> Landing {
    if let Some(receipt) = carried {
        return Landing::Carried(receipt);
    }
    let aged_out = height >= last;
    if aged_out {
        return Landing::AgedOut;
    }
    Landing::Waiting
}

#[cfg(test)]
mod tests;
