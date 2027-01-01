//! What becomes of a word on its way as the task it is for ends: its own binary, since it holds
//! whoever sends the word at the allocation between its being counted and its standing in line.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::{Barrier, mpsc as plain};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::sync::oneshot::{self, error::TryRecvError};

/// Where a sender waits to be let on.
struct Gate {
    came: Barrier,
    goes: Barrier,
}

impl Gate {
    fn new() -> &'static Gate {
        Box::leak(Box::new(Gate {
            came: Barrier::new(2),
            goes: Barrier::new(2),
        }))
    }

    fn pass(&self) {
        self.came.wait();
        self.goes.wait();
    }
}

thread_local! {
    static NEXT: Cell<Option<&'static Gate>> = const { Cell::new(None) };
}

struct Gated;

unsafe impl GlobalAlloc for Gated {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if let Ok(Some(gate)) = NEXT.try_with(Cell::take) {
            gate.pass();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Gated = Gated;

type Word = Box<dyn Send>;

/// Says when it is dropped.
struct Dropped(plain::Sender<()>);

impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn sent_past(gate: &'static Gate, send: impl FnOnce() -> bool + Send + 'static) -> JoinHandle<()> {
    thread::spawn(move || {
        NEXT.set(Some(gate));
        let taken = send();
        if let Some(gate) = NEXT.take() {
            gate.pass();
            panic!("sending a word allocates nothing, so none is held on its way");
        }
        assert!(taken, "the word was refused, so none was on its way");
    })
}

fn heard(word: &plain::Receiver<()>, unheard: &str) {
    const ENDS_A_WAIT_FOR_A_WORD_THAT_NEVER_COMES: Duration = Duration::from_secs(10);
    word.recv_timeout(ENDS_A_WAIT_FOR_A_WORD_THAT_NEVER_COMES)
        .expect(unheard);
}

#[test]
fn a_word_on_its_way_as_its_task_ends_is_let_go_of() {
    let (asks, inbox) = inbox::open::<Word>();
    let (drops, dropped) = plain::channel();
    assert!(asks.tell(Box::new(Dropped(drops))).is_ok());
    let (reply, mut answer) = oneshot::channel::<()>();
    let (gate, asker) = (Gate::new(), asks.clone());
    let word: Word = Box::new(reply);
    let asking = sent_past(gate, move || asker.tell(word).is_ok());
    gate.came.wait();
    let ending = thread::spawn(move || drop(inbox));
    heard(&dropped, "an inbox lets go of what nobody read");
    gate.goes.wait();
    asking.join().unwrap();
    ending.join().unwrap();
    assert_eq!(answer.try_recv(), Err(TryRecvError::Closed));
    assert!(asks.is_closed());
}

#[test]
fn tokios_channel_keeps_a_word_on_its_way_as_its_task_ends_for_nobody() {
    const WORDS_IN_ONE_ALLOCATION: usize = 32;
    let (sender, receiver) = mpsc::unbounded_channel::<Word>();
    for _ in 0..WORDS_IN_ONE_ALLOCATION {
        assert!(sender.send(Box::new(())).is_ok());
    }
    let (reply, mut answer) = oneshot::channel::<()>();
    let (gate, asker) = (Gate::new(), sender.clone());
    let word: Word = Box::new(reply);
    let asking = sent_past(gate, move || asker.send(word).is_ok());
    gate.came.wait();
    let (ends, ended) = plain::channel();
    thread::spawn(move || {
        drop(receiver);
        ends.send(())
    });
    heard(
        &ended,
        "tokio waits for the word: its channel can stand in for `inbox`",
    );
    gate.goes.wait();
    asking.join().unwrap();
    assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
    drop(sender);
    assert_eq!(answer.try_recv(), Err(TryRecvError::Closed));
}
