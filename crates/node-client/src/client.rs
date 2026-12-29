use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use abi::Receipt;
use abi::chain::{ANCHOR_WINDOW, Layer, Preconfirm, Tip};
use abi::open::Open;
use abi::{BlobId, Entry, ProgramId, Refusal, Scan, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use chain_frame::frame::{Frame, Signing as _};
use futures::{Stream, StreamExt as _, TryStreamExt as _};
use keyscheme::Signer;
use reqwest::StatusCode;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::error::{ProtocolError, UrlError};
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::wire::{
    self, Ask, BlockAsk, Blocks, Change, CoreAsk, CoreOffer, CoreSource, FactsAsk, FactsPage,
    Finalized, Follow, HaloDoor, HaloSelf, HaloStands, Head, Located, MissingAsk, MissingPage,
    Network, Page, PartPut, PinClose, Pinned, PinnedScan, Play, Pushed, Query, READ_HEADER,
    SessionRoute, Status, Submit, Submitted, TxAsk, TxEnd, TxEndAsk, TxFind, TxFound, TxPage,
    TxRange, TxRef, Whereabouts, activity, route,
};
use crate::{Error, Result};

pub struct Pooled<S> {
    pub prediction: Option<Receipt>,
    pub heads: S,
}

#[derive(Clone)]
pub struct Client {
    keeping: Keeping,
    base: String,
    unix: Option<Arc<std::path::PathBuf>>,
    asker: Option<Arc<dyn Signer>>,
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
    pub const CHROMIUM: Keepalive = Keepalive {
        idle: Duration::from_secs(45),
        interval: Duration::from_secs(45),
    };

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
            keeping: Keeping::Always(Kept::over(reqwest::Client::new())),
            base: base.into(),
            unix: None,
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
            keeping: Keeping::Always(Kept::over(http)),
            base: base.into(),
            unix: None,
            asker: None,
            pass: Arc::default(),
            anchor: Arc::default(),
            keepalive: Some(keepalive),
            session: None,
        })
    }

    #[cfg(unix)]
    pub fn over_unix(path: std::path::PathBuf) -> Result<Client> {
        let keeping = Keeping::Always(Kept::over(kept::over_unix(&path)?));
        Ok(Client::at_socket(path, keeping))
    }

    /// Over a Unix socket whose far end goes over ways that end and begin, `moves` telling each time
    /// one did. No ask goes on a connection kept from before the last move, so whoever marks `moves`
    /// seen, asks and has the ask cut is told by a later move.
    #[cfg(unix)]
    pub fn over_ways(
        path: std::path::PathBuf,
        moves: tokio::sync::watch::Receiver<u64>,
    ) -> Result<Client> {
        let until_moved = kept::UntilMoved::over(path.clone(), moves)?;
        let keeping = Keeping::UntilMoved(Arc::new(Mutex::new(until_moved)));
        Ok(Client::at_socket(path, keeping))
    }

    #[cfg(unix)]
    fn at_socket(path: std::path::PathBuf, keeping: Keeping) -> Client {
        Client {
            keeping,
            base: LOCAL.to_owned(),
            unix: Some(Arc::new(path)),
            asker: None,
            pass: Arc::default(),
            anchor: Arc::default(),
            keepalive: None,
            session: None,
        }
    }

    pub fn sessioned(&self) -> Client {
        Client {
            session: Some(Arc::new(Session::new())),
            ..self.clone()
        }
    }

    fn session_for(&self, route: &str) -> Option<(&Session, SessionRoute)> {
        let session = self.session.as_deref()?;
        Some((session, SessionRoute::carrying(route)?))
    }

    pub fn asking_as(self, key: impl Signer + 'static) -> Client {
        Client {
            asker: Some(Arc::new(key)),
            ..self
        }
    }

    async fn answering<T, Asked>(&self, mut ask: impl FnMut(Used) -> Asked) -> Result<T>
    where
        Asked: Future<Output = Result<T>>,
    {
        let used = Used::default();
        let mut asking = || ask(used.clone());
        match asking().await {
            Err(error) if self.stale(&error, used.sent()) => asking().await,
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
            let not_renewed_since = held.as_ref() == Some(&pass);
            if not_renewed_since {
                *self.held_anchor() = None;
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
        let Some(key) = self.asker.as_deref() else {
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

    pub fn http(&self) -> Result<reqwest::Client> {
        Ok(self.keeping.kept()?.http)
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub async fn status(&self) -> Result<Status> {
        let status: Status = self
            .answering(move |_| async move {
                if let Some((session, carried)) = self.session_for(route::STATUS) {
                    return session.asked(self, carried, None, Vec::new()).await;
                }
                let response = self.http()?.get(self.url(route::STATUS)).send().await?;
                answered(response).await
            })
            .await?;
        self.heard_status(&status);
        Ok(status)
    }

    /// The height the node is at, and the first one from which it holds every block through it, where
    /// it tells: a node from before that was told holds what it holds and says nothing.
    pub async fn blocks_held(&self) -> Result<(u64, Option<u64>)> {
        self.answering(move |_| async move {
            let response = self.http()?.get(self.url(route::STATUS)).send().await?;
            let from = (response.headers().get(crate::wire::BLOCKS_FROM_HEADER))
                .and_then(|height| height.to_str().ok()?.parse().ok());
            let status: Status = answered(response).await?;
            Ok((status.height, from))
        })
        .await
    }

    pub async fn build(&self) -> Result<Option<String>> {
        match self.health(None, &[]).await? {
            (StatusCode::OK, body) => Ok(built(&body)),
            (status, body) => Err(unanswered(status, &body)),
        }
    }

    pub async fn health(
        &self,
        since: Option<u64>,
        counted: &[String],
    ) -> Result<(StatusCode, Vec<u8>)> {
        let since = since.map(|since| ("since", since.to_string()));
        let counted = (!counted.is_empty()).then(|| ("counted", counted.join(",")));
        let asked: &Vec<(&str, String)> = &since.into_iter().chain(counted).collect();
        self.answering(move |used| async move {
            let request = self.http()?.get(self.url(route::HEALTH)).query(asked);
            let request = self.read(request, &used).await?;
            let response = request.send().await?;
            let status = response.status();
            let body = response.bytes().await?;
            match (status, abi::decode::<Refusal>(&body)) {
                (StatusCode::BAD_REQUEST, Ok(refusal)) => Err(Error::Refused(refusal)),
                _ => Ok((status, body.to_vec())),
            }
        })
        .await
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

    pub async fn halo_door(&self) -> Result<Option<HaloDoor>> {
        let door: Option<Open<HaloDoor>> = self.fetch(route::HALO_DOOR).await?;
        Ok(door.and_then(|door| door.read()))
    }

    pub async fn listed(&self) -> Result<Option<Vec<u8>>> {
        let response = self.http()?.get(self.url(route::LISTED)).send().await?;
        let status = response.status();
        let body = response.bytes().await?;
        match status {
            StatusCode::OK => Ok(crate::wire::listed_halo(&body)),
            status => Err(unanswered(status, &body)),
        }
    }

    pub async fn halo_stands(&self) -> Result<HaloStands> {
        self.fetch(route::HALO_STANDS).await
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
        self.landed(frame, pooled.heads).await
    }

    pub async fn pool(
        &self,
        frame: &Frame,
        preconfirm: Preconfirm,
    ) -> Result<Pooled<impl Stream<Item = Result<Head>> + Unpin>> {
        let heads = self.heads().await?;
        let prediction = match self.submit(frame.encode(), preconfirm).await {
            Ok(Submitted::Preconfirmed(receipt)) => Some(receipt),
            sent => known(sent).map(|()| None)?,
        };
        Ok(Pooled { prediction, heads })
    }

    pub async fn land_blobs(&self, frame: &Frame, uploads: Vec<Upload>) -> Result<(u64, Receipt)> {
        let heads = self.heads().await?;
        known(self.put_blobs(frame, uploads).await)?;
        self.landed(frame, heads).await
    }

    pub async fn land_framed(&self, frame: &Frame, framed: Vec<Vec<u8>>) -> Result<(u64, Receipt)> {
        let heads = self.heads().await?;
        known(self.put_framed(frame, framed).await)?;
        self.landed(frame, heads).await
    }

    pub async fn play(
        &self,
        body: chain_frame::frame::Body,
        preconfirm: Preconfirm,
    ) -> Result<Submitted> {
        self.post(route::FORK_AS, &Play { body, preconfirm }).await
    }

    pub async fn land_played(&self, body: &chain_frame::frame::Body) -> Result<(u64, Receipt)> {
        let heads = self.heads().await?;
        known(self.play(body.clone(), Preconfirm::Off).await)?;
        let frame = Frame {
            body: body.clone(),
            proof: Vec::new(),
        };
        self.landed(&frame, heads).await
    }

    pub async fn advance(&self, height: u64) -> Result<u64> {
        self.post(route::FORK_ADVANCE, &height).await
    }

    pub async fn landed(
        &self,
        frame: &Frame,
        mut heads: impl Stream<Item = Result<Head>> + Unpin,
    ) -> Result<(u64, Receipt)> {
        let submission = frame.body.submission();
        let hash = submission.id();
        let last = submission.anchor.height + ANCHOR_WINDOW;
        while let Some(head) = heads.next().await {
            let height = head?.height;
            let found = self.tx_find(TxFind { hash, most: 0 }).await?;
            match landing(height, last, found) {
                Landing::Carried(height, receipt) => return Ok((height, receipt)),
                Landing::AgedOut => return Err(Error::Unlanded),
                Landing::Waiting => {}
            }
        }
        Err(Error::Closed)
    }

    pub async fn query(&self, layer: Layer, frame: Vec<u8>) -> Result<Vec<u8>> {
        let ask = Ask::Signed(frame);
        self.post(route::QUERY, &Query { layer, ask }).await
    }

    pub async fn ask(&self, layer: Layer, target: &str, payload: Vec<u8>) -> Result<Vec<u8>> {
        let query = |ask| abi::encode(&Query { layer, ask });
        let asker = self.asker.as_deref();
        self.signed(asker, route::QUERY, target, payload, query)
            .await
    }

    pub async fn ask_as(
        &self,
        key: &commonware_cryptography::ed25519::PrivateKey,
        layer: Layer,
        target: &str,
        payload: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let query = |ask| abi::encode(&Query { layer, ask });
        self.signed(Some(key), route::QUERY, target, payload, query)
            .await
    }

    pub async fn scan(&self, layer: Layer, target: &str, scan: &Scan) -> Result<Vec<Entry>> {
        let query = |ask| abi::encode(&Query { layer, ask });
        let asker = self.asker.as_deref();
        self.signed(asker, route::SCAN, target, abi::encode(scan), query)
            .await
    }

    pub async fn scan_as(
        &self,
        key: &commonware_cryptography::ed25519::PrivateKey,
        layer: Layer,
        target: &str,
        scan: &Scan,
    ) -> Result<Vec<Entry>> {
        let query = |ask| abi::encode(&Query { layer, ask });
        self.signed(Some(key), route::SCAN, target, abi::encode(scan), query)
            .await
    }

    pub async fn pin(&self) -> Result<PinnedHead> {
        self.pinned_by(SessionRoute::Pin, Vec::new()).await
    }

    pub async fn pin_close(&self, floor: Option<u64>) -> Result<PinnedHead> {
        let body = floor.map(|floor| abi::encode(&PinClose { floor }));
        self.pinned_by(SessionRoute::PinClose, body.unwrap_or_default())
            .await
    }

    async fn pinned_by(&self, pinning: SessionRoute, body: Vec<u8>) -> Result<PinnedHead> {
        let own = || Arc::new(Session::new());
        let session = &self.session.clone().unwrap_or_else(own);
        let pinned = move |used: Used| {
            let body = body.clone();
            async move {
                let pass = self.passed(&used).await?;
                session.pinned(self, pinning, pass, body).await
            }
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
        let asker = self.asker.as_deref();
        self.signed(asker, route::SCAN_PINNED, target, abi::encode(scan), pinned)
            .await
    }

    async fn signed<T: BorshDeserialize>(
        &self,
        asker: Option<&dyn Signer>,
        route: &str,
        target: &str,
        payload: Vec<u8>,
        body: impl Fn(Ask) -> Vec<u8>,
    ) -> Result<T> {
        let body = &body;
        self.answering(move |used| {
            let payload = payload.clone();
            async move {
                let ask = self.asking(asker, target, payload, &used).await?;
                if let Some((session, carried)) = self.session_for(route) {
                    let pass = self.passed(&used).await?;
                    return session.asked(self, carried, pass, body(ask)).await;
                }
                let asked = self.read(self.http()?.post(self.url(route)), &used).await?;
                let response = asked.body(body(ask)).send().await?;
                answered(response).await
            }
        })
        .await
    }

    async fn asking(
        &self,
        asker: Option<&dyn Signer>,
        target: &str,
        payload: Vec<u8>,
        used: &Used,
    ) -> Result<Ask> {
        let Some(key) = asker else {
            return Ok(Ask::Unsigned {
                target: target.to_owned(),
                payload,
            });
        };
        let anchor = self.anchored(used).await?;
        let frame = Frame::sign_query(key, anchor.network.as_bytes(), anchor.tip, target, payload);
        Ok(Ask::Signed(frame.encode()))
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

    pub async fn core_offered(&self, take: Vec<BlobId>) -> Result<CoreOffer> {
        self.post(route::CORE, &CoreAsk { take }).await
    }

    pub async fn core_source(&self) -> Result<CoreSource> {
        self.fetch(route::CORE_SOURCE).await
    }

    /// Lands a put of blobs the node keeps itself, an app of its catalog or a file of the core its release
    /// channel offers, so none of their bytes are sent.
    pub async fn land_kept(&self, frame: &Frame) -> Result<(u64, Receipt)> {
        let heads = self.heads().await?;
        let frame_bytes = frame.encode();
        let opening = (frame_bytes.len() as u32).to_le_bytes();
        let asked = [&opening[..], &frame_bytes].concat();
        known(self.post_raw::<Submitted>(route::CATALOG_PUT, asked).await)?;
        self.landed(frame, heads).await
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
        loop {
            let end = part_end(entry_ends, held, total);
            let sent =
                (self.put_part(opening, held, spans(pieces, held, end), &Used::default())).await;
            let answer = match sent {
                Ok(answer) => answer,
                Err(cut) => match self.resumed(opening, held, cut).await? {
                    PartPut::Held(now) => {
                        held = now;
                        continue;
                    }
                    submitted => submitted,
                },
            };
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
            .read(self.http()?.post(self.url(route)).body(body), used)
            .await?;
        let response = asked.send().await?;
        answered(response).await
    }

    pub async fn held(&self, role: &str, bundle: u64, key: &dyn keyscheme::Signer) -> Result<u64> {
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

    pub async fn hold_blobs(&self, hold: &Frame) -> Result<BlobsHeld> {
        let response = self
            .answering(move |_| async move {
                let asked = self.http()?.post(self.url(route::BLOBS_HOLD));
                let response = asked.body(hold.encode()).send().await?;
                let status = response.status();
                if status != StatusCode::OK {
                    let body = response.bytes().await?;
                    return Err(unanswered(status, &body));
                }
                Ok(response)
            })
            .await?;
        let reaches = (response.headers().get(crate::wire::HOLD_REACHES_HEADER))
            .and_then(|height| height.to_str().ok()?.parse().ok());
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
        let heights = Box::pin(heights);
        Ok(BlobsHeld { reaches, heights })
    }

    pub async fn blobs_held(&self, ids: &[BlobId]) -> Result<Vec<bool>> {
        self.post(route::BLOBS_HELD, &ids).await
    }

    pub async fn blobs_missing(&self, ask: &MissingAsk) -> Result<MissingPage> {
        self.post(route::BLOBS_MISSING, ask).await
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

    pub async fn tx_find(&self, ask: TxFind) -> Result<TxFound> {
        match self.post(route::TX_FIND, &ask).await {
            Err(error) if from_before_the_route(&error) => {
                let tx = TxRef::Hash(ask.hash);
                let located = self.tx(TxAsk { tx, most: ask.most }).await?;
                Ok(TxFound {
                    located,
                    covers: None,
                })
            }
            answered => answered,
        }
    }

    /// What became of an op that waited past its own run: none for one that was over with it, and from
    /// a node that does not know, one from before the route too.
    pub async fn tx_end(&self, hash: [u8; 32]) -> Result<Option<TxEnd>> {
        let end: Option<Open<TxEnd>> = match self.post(route::TX_END, &TxEndAsk { hash }).await {
            Err(error) if from_before_the_route(&error) => None,
            answered => answered?,
        };
        Ok(end.and_then(|end| end.read()))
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

    pub async fn prove_changes(
        &self,
        asked: &abi::prove::ProveChanges,
    ) -> Result<abi::prove::Changes> {
        self.post(route::PROVE_CHANGES, asked).await
    }

    pub async fn kept_changes(
        &self,
        asked: &crate::wire::KeptAfter,
    ) -> Result<crate::wire::KeptChanges> {
        self.post(route::KEPT_CHANGES, asked).await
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
            .read(
                self.http()?.post(self.url(route)).body(body),
                &Used::default(),
            )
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
            .read(
                self.http()?.post(self.url(route)).body(body),
                &Used::default(),
            )
            .await?;
        let response = asked.send().await?;
        let status = response.status().as_u16();
        Ok((status, response.bytes().await?.to_vec()))
    }

    pub async fn set_up(
        &self,
        asking: &node_seal::channel::Asking,
        ask: &crate::wire::SetupAsk,
    ) -> Result<crate::wire::SetupAnswer> {
        let unasked =
            |unasked: node_seal::channel::Unanswered| crate::Error::Setup(unasked.to_string());
        let plain = abi::encode(ask);
        let first = asking.ask(&plain).map_err(unasked)?;
        let (status, bytes) = self.set_up_asked(&first).await?;
        let closed_for_another_start = status == StatusCode::CONFLICT;
        let (asked, status, bytes) = match closed_for_another_start {
            true => {
                asking.heard_run(&bytes).map_err(unasked)?;
                let again = asking.ask(&plain).map_err(unasked)?;
                let (status, bytes) = self.set_up_asked(&again).await?;
                (again, status, bytes)
            }
            false => (first, status, bytes),
        };
        if !status.is_success() {
            return Err(crate::Error::Failed {
                status: status.as_u16(),
                sentence: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let opened = asked.open(&bytes).map_err(unasked)?;
        abi::decode(&opened).map_err(crate::Error::Decode)
    }

    async fn set_up_asked(
        &self,
        asked: &node_seal::channel::Asked,
    ) -> Result<(StatusCode, bytes::Bytes)> {
        let sent = self.http()?.post(self.url(route::SETUP_ASK));
        let response = sent.body(asked.closed().to_vec()).send().await?;
        Ok((response.status(), response.bytes().await?))
    }

    pub async fn metrics(&self) -> Result<String> {
        self.text(route::METRICS).await
    }

    /// The network's card, signed by the node that answers.
    pub async fn card(&self) -> Result<finding::Signed> {
        self.fetch(route::CARD).await
    }

    /// The network's card and how its computers changed since the set of that digest, by which a device
    /// that knows the set knows the network.
    pub async fn card_since(&self, set: light::SetDigest) -> Result<finding::Found> {
        let asked = format!("{}?since={}", route::CARD, abi::hex(&set));
        self.fetch(&asked).await
    }

    /// Where the computer that answers is, which it tells only its network's own. None from a node of
    /// before nodes told it.
    pub async fn whereabouts(&self) -> Result<Option<Whereabouts>> {
        let told: Result<Open<Whereabouts>> = self.fetch(route::WHEREABOUTS).await;
        match told {
            Err(Error::Failed { status: 404, .. }) => Ok(None),
            told => Ok(told?.read()),
        }
    }

    /// The node's access text, with no invite.
    pub async fn access(&self) -> Result<String> {
        self.text(route::ACCESS).await
    }

    async fn text(&self, route: &str) -> Result<String> {
        let asked = self
            .read(self.http()?.get(self.url(route)), &Used::default())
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

    /// The entries under `prefixes` of `program`, then each block's writes under them.
    pub async fn follow(
        &self,
        program: &str,
        prefixes: &[Vec<u8>],
    ) -> Result<impl Stream<Item = Result<Pushed>> + Unpin + use<>> {
        self.following(Follow::seeded(program, prefixes)).await
    }

    /// The keys `program` writes, block by block, the blocks a slow reader missed in one.
    pub async fn written(
        &self,
        program: &str,
    ) -> Result<impl Stream<Item = Result<Pushed>> + Unpin + use<>> {
        self.following(Follow::keys(program)).await
    }

    pub async fn capabilities(&self) -> Result<Vec<String>> {
        self.fetch(route::CAPABILITIES).await
    }

    /// Every head the node applies, from its newest; a slow reader takes the newest alone.
    pub async fn heads(&self) -> Result<impl Stream<Item = Result<Head>> + Unpin + use<>> {
        let anchor = self.anchor.clone();
        let follows = self.keeping.kept()?.follows;
        let heads = match follows.on(self, wire::follows::Follows::heads).await? {
            Some(heads) => follows::heads(heads).left_stream(),
            None => {
                let heads = self.socket::<Head>(route::HEADS.to_owned()).await?;
                heads.right_stream()
            }
        };
        Ok(heads.inspect(move |head| {
            if let Ok(head) = head {
                heard_head(&anchor, head);
            }
        }))
    }

    async fn following(
        &self,
        follow: Follow,
    ) -> Result<impl Stream<Item = Result<Pushed>> + Unpin + use<>> {
        let asking = &follow;
        let shared = self
            .answering(move |used| async move {
                let pass = self.passed(&used).await?;
                let asked = |on: &wire::follows::Follows| on.follow(pass.clone(), asking.clone());
                let follows = self.keeping.kept()?.follows;
                let Some(following) = follows.on(self, asked).await? else {
                    return Ok(None);
                };
                following.opened().await.map_err(follows::ended)?;
                Ok(Some(following))
            })
            .await?;
        Ok(match shared {
            Some(following) => follows::pushes(following).left_stream(),
            None => self.socket::<Pushed>(follow.socket()).await?.right_stream(),
        })
    }

    async fn socket<T: BorshDeserialize + Send + 'static>(
        &self,
        path: String,
    ) -> Result<impl Stream<Item = Result<T>> + Unpin + use<T>> {
        Ok(pushes(self.socket_at(&path).await?))
    }

    /// The node's socket at `path`, opened under this client's read pass.
    pub async fn socket_at(&self, path: &str) -> Result<Socket> {
        let url = format!("{}{path}", self.base.replacen("http", "ws", 1));
        self.answering(|used| {
            let url = url.clone();
            async move {
                let pass = self.passed(&used).await?;
                let unbounded = WebSocketConfig {
                    max_message_size: None,
                    max_frame_size: None,
                    ..WebSocketConfig::default()
                };
                self.websocket(url, pass.as_deref(), Some(unbounded))
                    .await
                    .map_err(handshake_refused)
            }
        })
        .await
    }

    pub async fn websocket(
        &self,
        url: String,
        pass: Option<&str>,
        config: Option<WebSocketConfig>,
    ) -> std::result::Result<Socket, tokio_tungstenite::tungstenite::Error> {
        let mut request = url.into_client_request()?;
        if let Some(pass) = pass {
            request.headers_mut().insert(READ_HEADER, pass.parse()?);
        }
        #[cfg(unix)]
        if let Some(path) = &self.unix {
            let local = tokio::net::UnixStream::connect(path.as_path()).await?;
            let (socket, _) =
                tokio_tungstenite::client_async_with_config(request, local, config).await?;
            return Ok(Box::new(socket));
        }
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
        stream.set_nodelay(true)?;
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
            let asked = self.read(self.http()?.get(self.url(route)), &used).await?;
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
                    return session.asked(self, carried, pass, body.to_vec()).await;
                }
                let asked = self.read(self.http()?.post(self.url(route)), &used).await?;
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
    received: tokio::sync::mpsc::Receiver<Result<T>>,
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

pub async fn heads_over<S>(node: S) -> Result<impl Stream<Item = Result<Head>> + Unpin>
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let url = format!("{}{}", LOCAL.replacen("http", "ws", 1), route::HEADS);
    let request = url.into_client_request()?;
    let (socket, _) = tokio_tungstenite::client_async(request, node)
        .await
        .map_err(handshake_refused)?;
    Ok(pushes::<Head>(Box::new(socket)))
}

fn pushes<T: BorshDeserialize + Send + 'static>(socket: Socket) -> Changes<T> {
    let (heard, received) = tokio::sync::mpsc::channel(1);
    let reading = tokio::spawn(read_changes(socket, heard));
    Changes {
        received,
        reading: reading.abort_handle(),
    }
}

async fn read_changes<T: BorshDeserialize>(
    mut socket: Socket,
    heard: tokio::sync::mpsc::Sender<Result<T>>,
) {
    while let Some(message) = socket.next().await {
        let change = match message {
            Ok(Message::Binary(bytes)) => abi::decode(&bytes).map_err(Error::Decode),
            Ok(_) => continue,
            Err(error) => Err(Error::Ws(Box::new(error))),
        };
        if heard.send(change).await.is_err() {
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
    let read = file.take(hi - lo);
    Ok(tokio_util::io::ReaderStream::with_capacity(
        read,
        blob::PIECE_BYTES as usize,
    ))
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

/// A hold on the blobs a node releases: the height past which the node says it still has every one,
/// which an older node does not say, and each height it applies until the hold ends.
pub struct BlobsHeld {
    pub reaches: Option<u64>,
    pub heights: Heights,
}

/// A head the node pinned for this client, held until this value is dropped.
pub struct PinnedHead {
    pub pinned: Pinned,
    held: session::Held,
}

impl PinnedHead {
    pub fn stands(&self) -> bool {
        self.held.stands()
    }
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
            Error::Ws(error) => ws_transient(error),
            Error::Short | Error::Closed | Error::Unfollowed(_) => Some("source_dropped"),
            Error::Io(_)
            | Error::Decode(_)
            | Error::Refused(_)
            | Error::Unlanded
            | Error::Unheld { .. }
            | Error::Cut
            | Error::Missing(_)
            | Error::Misnamed(_)
            | Error::Setup(_) => None,
        }
    }

    /// Whether the connection ended before it brought an answer, as one to a process that ends does.
    pub fn is_dropped(&self) -> bool {
        self.transient() == Some("source_dropped")
    }
}

pub fn known<T>(sent: Result<T>) -> Result<()> {
    match sent {
        Ok(_) => Ok(()),
        Err(Error::Refused(refusal)) if refusal.reason == reason::DUPLICATE => Ok(()),
        Err(error) => Err(error),
    }
}

fn ws_transient(error: &tokio_tungstenite::tungstenite::Error) -> Option<&'static str> {
    use tokio_tungstenite::tungstenite::Error as Ws;
    match error {
        Ws::Http(response) => status_transient(response.status().as_u16()),
        Ws::Io(error) => (!untrusted(error)).then_some("source_dropped"),
        Ws::ConnectionClosed
        | Ws::AlreadyClosed
        | Ws::Protocol(
            ProtocolError::HandshakeIncomplete | ProtocolError::ResetWithoutClosingHandshake,
        ) => Some("source_dropped"),
        _ => None,
    }
}

fn untrusted(error: &(dyn std::error::Error + 'static)) -> bool {
    causes(error).any(|cause| cause.is::<rustls::Error>())
}

fn http_transient(error: &reqwest::Error) -> Option<&'static str> {
    if untrusted(error) {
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

fn built(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<crate::wire::health::Health>(body)
        .ok()?
        .build
        .commit
}

mod blobs;
mod handed;
mod read;
pub use blobs::Section;
pub use handed::Handed;
pub use read::Leaf;

mod follows;
mod kept;
mod session;
use kept::{Keeping, Kept};
use session::Session;

enum Landing {
    Carried(u64, Receipt),
    AgedOut,
    Waiting,
}

fn from_before_the_route(error: &Error) -> bool {
    matches!(error, Error::Failed { status: 404, .. })
}

fn landing(head: u64, last: u64, found: TxFound) -> Landing {
    let TxFound { located, covers } = found;
    let carried = located.and_then(|located| Some((located.height, located.tx.receipt?)));
    if let Some((height, receipt)) = carried {
        return Landing::Carried(height, receipt);
    }
    let through = covers.map_or(head, |covers| covers.through);
    let aged_out = through >= last;
    if aged_out {
        return Landing::AgedOut;
    }
    Landing::Waiting
}

#[cfg(test)]
mod tests;
