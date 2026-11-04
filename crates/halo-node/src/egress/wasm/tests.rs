use std::collections::VecDeque;

use abi::role::egress::{Answer, Capability, Delivery, HTTP, StreamEnd};
use abi::{HostOp, HostReply, reason};
use futures::channel::mpsc;
use noded::Client;
use runtime::Host as _;

use super::Hosted;
use crate::egress::desk::Called;

fn hosted<'a>(
    needs: &'a [Capability],
    client: &'a Client,
    streams: bool,
    answers: &'a mpsc::UnboundedSender<(u64, Called)>,
) -> Hosted<'a> {
    Hosted {
        needs,
        client,
        id: 7,
        streams,
        answers,
        output: None,
        awaited: VecDeque::new(),
        tickets: 0,
    }
}

fn refusal(reply: HostReply) -> String {
    match reply {
        HostReply::Refused(refusal) => refusal.reason,
        other => panic!("served {other:?}"),
    }
}

fn awaited(payload: &[u8]) -> HostOp {
    HostOp::Await {
        target: HTTP.to_owned(),
        payload: payload.to_vec(),
        acting: None,
    }
}

#[tokio::test]
async fn http_is_awaited_only_when_needed() {
    let client = Client::new("http://127.0.0.1:9");
    let (answers, _) = mpsc::unbounded();
    let mut fuel = None;
    let mut bare = hosted(&[], &client, false, &answers);
    let reply = bare.call(awaited(b"a"), &mut fuel).await;
    assert_eq!(refusal(reply), reason::UNAUTHORIZED);
    assert!(bare.awaited.is_empty());
    let mut fetching = hosted(&[Capability::Http], &client, false, &answers);
    let first = fetching.call(awaited(b"a"), &mut fuel).await;
    let second = fetching.call(awaited(b"b"), &mut fuel).await;
    assert_eq!(
        (first, second),
        (HostReply::Ticket(0), HostReply::Ticket(1))
    );
    let queued: Vec<_> = fetching.awaited.into_iter().collect();
    assert_eq!(queued, vec![(0, b"a".to_vec()), (1, b"b".to_vec())]);
}

#[tokio::test]
async fn chain_and_files_need_their_capability() {
    let client = Client::new("http://127.0.0.1:9");
    let (answers, _) = mpsc::unbounded();
    let mut fuel = None;
    let mut bare = hosted(&[Capability::Http], &client, false, &answers);
    let query = HostOp::Query {
        program: "egress".to_owned(),
        request: Vec::new(),
    };
    assert_eq!(
        refusal(bare.call(query, &mut fuel).await),
        reason::UNAUTHORIZED
    );
    let blob = HostOp::BlobGet(abi::BlobId::Sha256([0; 32]));
    assert_eq!(
        refusal(bare.call(blob, &mut fuel).await),
        reason::UNAUTHORIZED
    );
}

#[tokio::test]
async fn state_is_never_served() {
    let client = Client::new("http://127.0.0.1:9");
    let (answers, _) = mpsc::unbounded();
    let mut fuel = None;
    let all = Capability::ALL;
    let mut hosted = hosted(&all, &client, true, &answers);
    let set = HostOp::Set {
        key: b"k".to_vec(),
        value: b"v".to_vec(),
    };
    assert_eq!(
        refusal(hosted.call(set, &mut fuel).await),
        reason::UNSUPPORTED
    );
    let get = HostOp::Get(b"k".to_vec());
    assert_eq!(
        refusal(hosted.call(get, &mut fuel).await),
        reason::UNSUPPORTED
    );
}

#[tokio::test]
async fn events_stream_only_on_a_streamed_request() {
    let client = Client::new("http://127.0.0.1:9");
    let (answers, mut heard) = mpsc::unbounded();
    let mut fuel = None;
    let mut whole = hosted(&[Capability::Stream], &client, false, &answers);
    let event = HostOp::Event(b"e".to_vec());
    assert_eq!(
        refusal(whole.call(event.clone(), &mut fuel).await),
        reason::UNSUPPORTED
    );
    let mut unneeded = hosted(&[], &client, true, &answers);
    assert_eq!(
        refusal(unneeded.call(event.clone(), &mut fuel).await),
        reason::UNAUTHORIZED
    );
    let mut streamed = hosted(&[Capability::Stream], &client, true, &answers);
    assert_eq!(streamed.call(event, &mut fuel).await, HostReply::Done);
    assert_eq!(
        heard.try_recv().ok(),
        Some((7, Called::Event(b"e".to_vec())))
    );
    let deliver = Delivery::Events {
        deliver: Vec::new(),
    };
    let ended = Called::End(StreamEnd::Complete {
        status: 200,
        headers: Vec::new(),
    });
    assert_eq!(streamed.finished(&deliver), ended);
}

#[tokio::test]
async fn a_whole_answer_is_its_last_output() {
    let client = Client::new("http://127.0.0.1:9");
    let (answers, _) = mpsc::unbounded();
    let mut fuel = None;
    let mut hosted = hosted(&[], &client, false, &answers);
    let first = hosted
        .call(HostOp::Output(b"one".to_vec()), &mut fuel)
        .await;
    let last = hosted
        .call(HostOp::Output(b"two".to_vec()), &mut fuel)
        .await;
    assert_eq!((first, last), (HostReply::Done, HostReply::Done));
    let answered = Called::Whole(Answer::Output(b"two".to_vec()));
    assert_eq!(hosted.finished(&Delivery::Whole), answered);
}
