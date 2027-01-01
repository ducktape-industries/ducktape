// Each hearer is told a feed from its first byte, however early or late it comes, and the end of it
// with the run that says it; what a hearer does not read or a run says too much of touches no other,
// and nothing of a feed is left once nobody says or hears it.
use tokio::io::{AsyncReadExt as _, DuplexStream};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::*;

const ANSWER: &[u8] = b"answer 7";
const OTHER: &[u8] = b"answer 8";

struct Listener {
    stream: DuplexStream,
    stays: DropGuard,
}

impl Listener {
    async fn heard(mut self) -> Vec<u8> {
        let mut heard = Vec::new();
        self.stream.read_to_end(&mut heard).await.unwrap();
        heard
    }
}

fn listens(feeds: &Feeds, name: &[u8]) -> Listener {
    let (stream, writer) = tokio::io::duplex(1);
    let gone = CancellationToken::new();
    let writer = Arc::new(tokio::sync::Mutex::new(writer));
    feeds.tell(name.to_vec(), writer, Life::door(gone.clone()));
    let stays = gone.drop_guard();
    Listener { stream, stays }
}

fn say(saying: &Saying, name: &[u8], bytes: &[u8]) {
    saying.say(name.to_vec(), bytes).unwrap();
}

#[tokio::test]
async fn a_feed_is_told_from_its_first_byte_to_who_came_before_it_began_and_to_who_came_midway() {
    let feeds = Feeds::default();
    let early = listens(&feeds, ANSWER);
    let saying = feeds.saying();
    say(&saying, ANSWER, b"one ");
    let midway = listens(&feeds, ANSWER);
    say(&saying, ANSWER, b"two");
    drop(saying);
    assert_eq!(early.heard().await, b"one two");
    assert_eq!(midway.heard().await, b"one two");
    assert!(feeds.feeds().is_empty());
}

#[tokio::test]
async fn a_feed_is_heard_as_it_is_said() {
    let feeds = Feeds::default();
    let saying = feeds.saying();
    let mut listener = listens(&feeds, ANSWER);
    for word in [b"one", b"two"] {
        say(&saying, ANSWER, word);
        let mut heard = [0; 3];
        listener.stream.read_exact(&mut heard).await.unwrap();
        assert_eq!(&heard, word);
    }
}

#[tokio::test]
async fn a_hearer_that_does_not_read_holds_back_no_other() {
    let feeds = Feeds::default();
    let _unread = listens(&feeds, ANSWER);
    let reads = listens(&feeds, ANSWER);
    let saying = feeds.saying();
    let long = vec![7; 2 * READ_CHUNK + 1];
    say(&saying, ANSWER, &long);
    drop(saying);
    assert_eq!(reads.heard().await, long);
}

#[tokio::test]
async fn a_feed_nobody_says_goes_with_the_last_who_waits_for_it() {
    let feeds = Feeds::default();
    let stays = listens(&feeds, ANSWER);
    let leaves = listens(&feeds, ANSWER);
    let mut telling = std::mem::take(&mut *feeds.telling());
    drop(leaves.stays);
    telling.join_next().await.unwrap().unwrap();
    assert!(feeds.feeds().contains_key(ANSWER));
    drop(stays.stays);
    telling.join_next().await.unwrap().unwrap();
    assert!(feeds.feeds().is_empty());
}

#[tokio::test]
async fn a_hearer_that_leaves_a_feed_being_said_leaves_it_to_the_others() {
    let feeds = Feeds::default();
    let saying = feeds.saying();
    say(&saying, ANSWER, b"one ");
    let leaves = listens(&feeds, ANSWER);
    let mut telling = std::mem::take(&mut *feeds.telling());
    drop(leaves.stays);
    telling.join_next().await.unwrap().unwrap();
    say(&saying, ANSWER, b"two");
    let comes = listens(&feeds, ANSWER);
    drop(saying);
    assert_eq!(comes.heard().await, b"one two");
}

#[tokio::test]
async fn a_feed_past_its_most_is_refused_what_makes_it_so_and_another_goes_on() {
    let feeds = Feeds::default();
    let saying = feeds.saying();
    let most = vec![7; BLOCK_BYTES];
    say(&saying, ANSWER, &most);
    let refused = saying.say(ANSWER.to_vec(), b"8").unwrap_err();
    assert_eq!(refused.reason, reason::CAPACITY);
    say(&saying, OTHER, b"other");
    let listener = listens(&feeds, OTHER);
    drop(saying);
    assert_eq!(listener.heard().await, b"other");
}

#[tokio::test]
async fn a_feed_is_one_runs_until_that_run_ends() {
    let feeds = Feeds::default();
    let saying = feeds.saying();
    say(&saying, ANSWER, b"one");
    let another = feeds.saying();
    let refused = another.say(ANSWER.to_vec(), b"two").unwrap_err();
    assert_eq!(refused.reason, reason::WRONG_STATE);
    drop(saying);
    say(&another, ANSWER, b"two");
    let listener = listens(&feeds, ANSWER);
    drop(another);
    assert_eq!(listener.heard().await, b"two");
}
