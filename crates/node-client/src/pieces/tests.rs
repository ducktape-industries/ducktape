use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};

use super::*;

#[derive(Debug, PartialEq)]
struct Cut(&'static str);

impl From<Short> for Cut {
    fn from(_: Short) -> Cut {
        Cut("short")
    }
}

/// An ask as whoever answers it has it: what it asks for, and the first byte not sent yet.
struct Asked {
    part: Range<u64>,
    at: u64,
    answer: Option<UnboundedSender<Result<Bytes, Cut>>>,
}

/// A read whose asks the test answers, each as far and as late as it likes.
struct Read {
    pieces: Pieces<Cut>,
    asked: Arc<Mutex<Vec<Asked>>>,
    told: u64,
}

fn bytes(part: Range<u64>) -> Bytes {
    part.map(|at| (at * 31 % 251) as u8).collect()
}

fn asked(at: &Mutex<Vec<Asked>>, part: Range<u64>) -> Chunks<Cut> {
    let (answer, sent) = unbounded();
    at.lock().unwrap().push(Asked {
        at: part.start,
        part,
        answer: Some(answer),
    });
    Box::pin(sent)
}

impl Read {
    fn of(range: Range<u64>) -> Read {
        let asks = Arc::new(Mutex::new(Vec::new()));
        let first = range.start..range.end.min(range.start + PIECE);
        let opening = asked(&asks, first);
        let at = asks.clone();
        let pieces = Pieces::new(range, opening, move |part| asked(&at, part));
        Read {
            pieces,
            asked: asks,
            told: 0,
        }
    }

    fn asked(&self) -> Vec<Range<u64>> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|asked| asked.part.clone()).collect()
    }

    /// What ask `n`, the newest, is for.
    fn newest(&self, n: usize) -> Range<u64> {
        let asked = self.asked();
        assert_eq!(asked.len(), n + 1, "{asked:?}");
        asked[n].clone()
    }

    /// Sends the next `len` bytes that ask `n` is for, and its end after the last of them.
    fn brings(&self, n: usize, len: u64) {
        let asked = &mut self.asked.lock().unwrap()[n];
        let sent = bytes(asked.at..asked.at + len);
        let answer = asked.answer.as_ref().unwrap();
        answer.unbounded_send(Ok(sent)).unwrap();
        asked.at += len;
        if asked.at == asked.part.end {
            asked.answer = None;
        }
    }

    fn brings_all(&self, n: usize) {
        let Range { start, end } = self.asked()[n];
        self.brings(n, end - start);
    }

    fn ends(&self, n: usize) {
        self.asked.lock().unwrap()[n].answer = None;
    }

    fn cuts(&self, n: usize, why: &'static str) {
        let asked = &mut self.asked.lock().unwrap()[n];
        let answer = asked.answer.take().unwrap();
        answer.unbounded_send(Err(Cut(why))).unwrap();
    }

    fn was_let_go(&self, n: usize) -> bool {
        let asked = &self.asked.lock().unwrap()[n];
        asked.answer.as_ref().unwrap().is_closed()
    }

    /// What the read answers before it waits for more, where it answers.
    fn next(&mut self) -> Option<Result<Option<Bytes>, Cut>> {
        let told = &mut self.told;
        self.pieces.next(|here| *told = here).now_or_never()
    }

    fn waits(&mut self) -> bool {
        self.next().is_none()
    }

    fn hands_on(&mut self, part: Range<u64>) -> bool {
        self.next() == Some(Ok(Some(bytes(part))))
    }
}

#[test]
fn a_read_no_longer_than_a_piece_is_one_ask() {
    let mut read = Read::of(0..PIECE);
    read.brings(0, 10);
    assert!(read.waits());
    assert_eq!(read.told, 10);
    read.ends(0);
    assert!(read.waits());
    assert_eq!(read.asked(), vec![0..PIECE, 10..PIECE]);
    read.brings_all(1);
    assert!(read.hands_on(0..PIECE));
    assert_eq!(read.next(), Some(Ok(None)));
    assert_eq!(read.asked().len(), 2);
    let mut nothing = Read::of(7..7);
    assert_eq!(nothing.next(), Some(Ok(None)));
}

#[test]
fn each_connection_takes_the_next_piece_and_the_bytes_are_handed_on_in_their_order() {
    let end = 100 + 4 * PIECE + 5;
    let mut read = Read::of(100..end);
    let piece = |n: u64| 100 + n * PIECE..(100 + (n + 1) * PIECE).min(end);
    assert_eq!(read.asked(), vec![piece(0), piece(1), piece(2)]);
    read.brings_all(1);
    assert!(read.waits());
    assert_eq!(read.told, 100 + PIECE);
    assert_eq!(read.newest(3), piece(3));
    read.brings_all(0);
    assert!(read.hands_on(piece(0)));
    assert!(read.hands_on(piece(1)));
    assert!(read.waits());
    assert_eq!(read.newest(4), piece(4));
    for n in [4, 3, 2] {
        read.brings_all(n);
    }
    for n in [2, 3, 4] {
        assert!(read.hands_on(piece(n)));
    }
    assert_eq!(read.next(), Some(Ok(None)));
}

#[test]
fn a_piece_whose_connection_crawls_is_brought_by_one_that_came_free() {
    let mut read = Read::of(0..2 * PIECE);
    read.brings(0, 10);
    assert!(read.waits());
    assert_eq!(
        read.asked().len(),
        2,
        "nothing is asked twice while every piece comes"
    );
    read.brings_all(1);
    assert!(read.waits());
    assert_eq!(read.newest(2), 10..PIECE);
    read.brings(0, 10);
    read.brings_all(2);
    assert!(read.hands_on(0..PIECE));
    assert!(read.was_let_go(0));
    assert!(read.hands_on(PIECE..2 * PIECE));
    assert_eq!(read.next(), Some(Ok(None)));
}

#[test]
fn no_piece_is_asked_for_further_ahead_of_the_first_missing_than_is_held() {
    let ahead = AHEAD as u64;
    let mut read = Read::of(0..100 * PIECE);
    for n in 1..AHEAD {
        assert!(read.waits());
        read.brings_all(n);
    }
    assert!(read.waits());
    let furthest = read.asked().iter().map(|part| part.end).max();
    assert_eq!(furthest, Some(ahead * PIECE));
    assert_eq!(read.asked()[AHEAD..], [0..PIECE, 0..PIECE]);
    read.brings_all(AHEAD);
    for n in 0..ahead {
        assert!(read.hands_on(n * PIECE..(n + 1) * PIECE));
    }
    assert!(read.was_let_go(0));
    assert_eq!(
        read.asked()[AHEAD + 2..][..2],
        [
            ahead * PIECE..(ahead + 1) * PIECE,
            (ahead + 1) * PIECE..(ahead + 2) * PIECE
        ]
    );
}

#[test]
fn a_read_goes_on_while_one_connection_brings_bytes_and_ends_with_what_the_last_one_said() {
    let mut read = Read::of(0..4 * PIECE);
    read.cuts(1, "refused");
    assert!(read.waits());
    assert_eq!(
        read.asked().len(),
        3,
        "an ask that brought nothing is not asked again"
    );
    read.brings_all(0);
    assert!(read.hands_on(0..PIECE));
    assert!(read.waits());
    assert_eq!(read.newest(3), PIECE..2 * PIECE);
    read.brings(3, 1000);
    read.cuts(3, "cut");
    assert!(read.waits());
    assert_eq!(read.newest(4), PIECE + 1000..2 * PIECE);
    read.cuts(4, "refused too");
    assert!(read.waits());
    read.brings(2, 7);
    read.cuts(2, "cut");
    assert!(read.waits());
    assert_eq!(read.newest(5), PIECE + 1000..2 * PIECE);
    read.cuts(5, "the last");
    assert!(
        read.hands_on(PIECE..PIECE + 1000),
        "what came without a gap"
    );
    assert_eq!(read.next(), Some(Err(Cut("the last"))));
}
