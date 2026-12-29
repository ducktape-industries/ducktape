use std::sync::Arc;

use ::halo::sim::{SimLink, SimNet};
use ::halo::{Class, Halo, Lane, Seat};
use abi::reason;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::{called, listened};
use crate::wire::LaneCall;

const ASKED: &str = "files/ask";
const HELD: &str = "ducktape/blobs";

fn table() -> Vec<Lane> {
    vec![
        Lane {
            name: HELD.into(),
            id: 0,
            cap: Class::Critical,
            enabled: true,
            pinned: true,
            since: 0,
        },
        Lane {
            name: ASKED.into(),
            id: 1,
            cap: Class::Client,
            enabled: true,
            pinned: false,
            since: 0,
        },
    ]
}

fn started(net: &Arc<SimNet>, seed: u64) -> (Halo<SimLink>, Seat) {
    let key = PrivateKey::from_seed(seed).public_key();
    let halo = net.halo(key.clone(), table());
    let seat = Seat {
        key,
        halo: None,
        https: None,
        validator: true,
    };
    (halo, seat)
}

fn call(to: &[u8], lane: &str, body: &[u8]) -> LaneCall {
    LaneCall {
        node: to.to_vec(),
        lane: lane.to_owned(),
        meta: b"meta".to_vec(),
        body: body.to_vec(),
    }
}

fn reversing(halo: &Halo<SimLink>) {
    let lane = halo
        .plane()
        .streams_taking_relayed(ASKED, 8)
        .unwrap_or_else(|_| unreachable!());
    tokio::spawn(async move {
        while let Some(inbound) = lane.accept().await {
            let mut stream = inbound.stream;
            tokio::spawn(async move {
                let mut body = Vec::new();
                let _ = stream.read_to_end(&mut body).await;
                body.reverse();
                let _ = stream.write_all(&inbound.meta).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
}

#[tokio::test]
async fn a_call_reaches_a_node_no_one_seats_over_the_link_it_dialed_and_comes_back_whole() {
    let net = SimNet::new();
    let (member, at) = started(&net, 1);
    let (company, unseated) = started(&net, 2);
    member.seat([at.clone()]);
    company.seat([at]);
    reversing(&company);
    member.linked(&unseated.key).await;
    let to = unseated.key.as_ref();
    let answer = called(&member, call(to, ASKED, b"abc")).await.unwrap();
    assert_eq!(answer, b"metacba");
    let critical = called(&member, call(to, HELD, b"")).await.unwrap_err();
    assert_eq!(critical.reason, reason::INVALID_INPUT);
    let unlisted = called(&member, call(to, "files/none", b""))
        .await
        .unwrap_err();
    assert_eq!(unlisted.reason, reason::NOT_FOUND);
}

#[tokio::test]
async fn a_lane_listened_to_is_read_as_its_far_end_writes_until_it_finishes() {
    let net = SimNet::new();
    let (member, at) = started(&net, 1);
    let (speaker, spoken) = started(&net, 2);
    member.seat([at.clone(), spoken.clone()]);
    speaker.seat([at, spoken.clone()]);
    let lane = speaker.plane().streams_taking_relayed(ASKED, 8).unwrap();
    let to = spoken.key.as_ref();
    let listening = listened(&member, call(to, ASKED, b"abc"));
    let (heard, inbound) = tokio::join!(listening, lane.accept());
    let mut heard = heard.unwrap();
    let mut speaking = inbound.unwrap().stream;
    let mut asked = Vec::new();
    speaking.read_to_end(&mut asked).await.unwrap();
    assert_eq!(asked, b"abc");
    for word in [b"one", b"two"] {
        speaking.write_all(word).await.unwrap();
        let mut told = [0; 3];
        heard.read_exact(&mut told).await.unwrap();
        assert_eq!(&told, word);
    }
    speaking.shutdown().await.unwrap();
    assert_eq!(heard.read_to_end(&mut Vec::new()).await.unwrap(), 0);
}

#[tokio::test]
async fn a_call_to_a_key_this_node_neither_seats_nor_links_is_refused() {
    let net = SimNet::new();
    let (member, at) = started(&net, 1);
    member.seat([at]);
    let stranger = PrivateKey::from_seed(9).public_key();
    let refused = called(&member, call(stranger.as_ref(), ASKED, b"abc"))
        .await
        .unwrap_err();
    assert_eq!(refused.reason, reason::WRONG_STATE);
    let unkeyed = called(&member, call(b"short", ASKED, b""))
        .await
        .unwrap_err();
    assert_eq!(unkeyed.reason, reason::INVALID_INPUT);
    let unheard = listened(&member, call(stranger.as_ref(), ASKED, b"abc")).await;
    assert_eq!(unheard.err().unwrap().reason, reason::WRONG_STATE);
}
