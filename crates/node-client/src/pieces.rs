//! A long read, brought in pieces over several connections. One way through the internet can lose so many packets
//! that whatever connection was put on it crawls for as long as it lasts, while one opened beside it goes another way
//! and does not. So no piece waits for the connection it was asked on: one that comes free when every piece is asked
//! for asks for the rest of the piece the fewest ask for, the first of those, and the piece is whole with whoever
//! brings its last byte, which ends the asks of the others. Nothing is timed, and nothing judges a connection slow.
//! Whoever asks gives each ask a connection of its own: over HTTP/2 those to one server share one, and so one way.
use std::collections::VecDeque;
use std::future::poll_fn;
use std::ops::Range;
use std::pin::Pin;
use std::task::Poll;

use bytes::Bytes;
use futures::{Stream, StreamExt as _};

/// So long that the pause between two asks of a connection is little beside a piece, over a long way too, and so short
/// that a piece asked for twice costs a slow line little.
pub const PIECE: u64 = 2 << 20;
/// A read crawls only where all of them are on a way that does; a slow line carries the last pieces as often as this.
const CONNECTIONS: usize = 3;
/// How many pieces, from the first one missing on, are asked for and held until those before them are here.
const AHEAD: usize = 16;

/// The bytes of one ask as they come. An ask that ends before its last byte is gone on from the bytes it brought, and
/// one that brought none is not asked again.
pub type Chunks<E> = Pin<Box<dyn Stream<Item = Result<Bytes, E>> + Send>>;

/// An answer that ended before its last byte and named no error.
#[derive(Debug)]
pub struct Short;

/// The bytes of `range`, in order.
pub struct Pieces<E> {
    ask: Box<dyn FnMut(Range<u64>) -> Chunks<E> + Send>,
    range: Range<u64>,
    /// The pieces not handed on yet, from number `first` on.
    window: VecDeque<Piece>,
    first: u64,
    asks: Vec<Ask<E>>,
    connections: usize,
    cut: Option<E>,
}

struct Piece {
    range: Range<u64>,
    here: Vec<u8>,
}

struct Ask<E> {
    piece: u64,
    from: u64,
    at: u64,
    to: u64,
    sent: Chunks<E>,
}

impl Piece {
    fn at(&self) -> u64 {
        self.range.start + self.here.len() as u64
    }

    fn is_whole(&self) -> bool {
        self.at() == self.range.end
    }

    /// Takes of `bytes`, which begin at `at` or before the first byte missing, what was not here.
    fn add(&mut self, at: u64, bytes: &[u8]) {
        let known = (self.at() - at).min(bytes.len() as u64) as usize;
        let missing = (self.range.end - self.at()) as usize;
        let new = &bytes[known..];
        self.here.extend_from_slice(&new[..new.len().min(missing)]);
    }
}

impl<E: From<Short>> Pieces<E> {
    /// `opening` brings the first piece, and may go on past it; `ask` opens what brings any other part of `range`.
    pub fn new(
        range: Range<u64>,
        opening: Chunks<E>,
        ask: impl FnMut(Range<u64>) -> Chunks<E> + Send + 'static,
    ) -> Pieces<E> {
        let mut pieces = Pieces {
            ask: Box::new(ask),
            range,
            window: VecDeque::new(),
            first: 0,
            asks: Vec::new(),
            connections: CONNECTIONS,
            cut: None,
        };
        pieces.look_ahead();
        if let Some(piece) = pieces.window.front() {
            let Range { start, end } = piece.range;
            pieces.asks.push(Ask {
                piece: 0,
                from: start,
                at: start,
                to: end,
                sent: opening,
            });
            pieces.ask_on(false);
        }
        pieces
    }

    /// The next bytes of the range, or none past its end. `told` hears how far the bytes here would reach if none
    /// before them were missing. A read no connection goes on with hands on the bytes it has without a gap and ends
    /// with the error of the last one.
    pub async fn next(&mut self, mut told: impl FnMut(u64)) -> Result<Option<Bytes>, E> {
        loop {
            let Some(front) = self.window.front_mut() else {
                return Ok(None);
            };
            if front.is_whole() {
                let here = std::mem::take(&mut front.here);
                self.window.pop_front();
                self.first += 1;
                self.look_ahead();
                self.ask_on(false);
                return Ok(Some(here.into()));
            }
            if self.asks.is_empty() {
                if front.here.is_empty() {
                    return Err(self.cut.take().unwrap_or_else(|| Short.into()));
                }
                front.range.start = front.at();
                return Ok(Some(std::mem::take(&mut front.here).into()));
            }
            match self.heard().await {
                (n, Some(Ok(bytes))) => {
                    self.land(n, &bytes);
                    told(self.reached());
                }
                (n, Some(Err(cut))) => self.ended(n, cut),
                (n, None) => self.ended(n, Short.into()),
            }
        }
    }

    fn look_ahead(&mut self) {
        while self.window.len() < AHEAD {
            let number = self.first + self.window.len() as u64;
            let start = self.range.start.saturating_add(number * PIECE);
            if start >= self.range.end {
                return;
            }
            let end = start.saturating_add(PIECE).min(self.range.end);
            self.window.push_back(Piece {
                range: start..end,
                here: Vec::new(),
            });
        }
    }

    fn reached(&self) -> u64 {
        let begins = self.window.front().map_or(0, |front| front.range.start);
        let here = self.window.iter().map(|piece| piece.here.len() as u64);
        begins + here.sum::<u64>()
    }

    async fn heard(&mut self) -> (usize, Option<Result<Bytes, E>>) {
        poll_fn(|cx| {
            for (n, ask) in self.asks.iter_mut().enumerate() {
                if let Poll::Ready(said) = ask.sent.poll_next_unpin(cx) {
                    return Poll::Ready((n, said));
                }
            }
            Poll::Pending
        })
        .await
    }

    fn land(&mut self, n: usize, bytes: &[u8]) {
        let ask = &mut self.asks[n];
        let (number, at) = (ask.piece, ask.at);
        ask.at += bytes.len() as u64;
        let goes_past = ask.at > ask.to;
        let index = number.checked_sub(self.first);
        let piece = index.and_then(|index| self.window.get_mut(index as usize));
        let is_whole = piece.is_none_or(|piece| {
            piece.add(at, bytes);
            piece.is_whole()
        });
        if is_whole {
            let keeps_its_connection = |ask: &Ask<E>| ask.at == ask.to;
            self.asks
                .retain(|ask| ask.piece != number || keeps_its_connection(ask));
            self.ask_on(goes_past);
        }
    }

    fn ended(&mut self, n: usize, cut: E) {
        let ask = self.asks.remove(n);
        let brought_bytes = ask.at > ask.from;
        if brought_bytes {
            self.ask_on(true);
            return;
        }
        self.cut = Some(cut);
        self.connections = match self.asks.is_empty() {
            true => 0,
            false => self.connections - 1,
        };
    }

    /// Asks for each piece nobody asks for while a connection is there to bring it, and where there is none left, for
    /// one that somebody does, if a connection `came_free`.
    fn ask_on(&mut self, mut came_free: bool) {
        while self.asks.len() < self.connections {
            let missing = self.window.iter().zip(self.first..);
            let missing = missing.filter(|(piece, _)| !piece.is_whole());
            let asked_for = |number| self.asks.iter().filter(|ask| ask.piece == number).count();
            let next = missing.map(|(piece, number)| (asked_for(number), number, piece));
            let Some((asked, number, piece)) =
                next.min_by_key(|(asked, number, _)| (*asked, *number))
            else {
                return;
            };
            let waits_for_another = asked > 0 && !came_free;
            if waits_for_another {
                return;
            }
            let (from, to) = (piece.at(), piece.range.end);
            let sent = (self.ask)(from..to);
            self.asks.push(Ask {
                piece: number,
                from,
                at: from,
                to,
                sent,
            });
            came_free = false;
        }
    }
}

#[cfg(test)]
mod tests;
