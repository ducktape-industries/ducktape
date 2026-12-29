//! The bytes each message has had since a client first read it, and what an app at each setup level is shown.
use abi::Root;
use abi::chain::Tip;
use abi::open::{Later, Open};

use super::setup::{
    Choice, Input, InputKind, ModelAccount, Named, Part, Progress, Reader, Reply, Step,
};
use super::*;

#[test]
fn a_listed_halo_is_read_back_by_its_key_and_an_older_nodes_answer_names_none() {
    let halo = [0xa7; 32];
    assert_eq!(
        listed_halo(listed_as(&halo).as_bytes()),
        Some(halo.to_vec())
    );
    for unnamed in ["listed", "", "a7a"] {
        assert_eq!(listed_halo(unnamed.as_bytes()), None);
    }
}

#[test]
fn a_tx_and_its_reads_follow_the_nodes_field_order() {
    let mut bytes = vec![9; 32];
    bytes.extend([1, 0, 0, 0, 1]);
    bytes.extend(3u64.to_le_bytes());
    bytes.extend([4; 32]);
    bytes.extend([1, 0, 0, 0, b't', 1, 0, 0, 0, 1, 1, 0, 0, 0, 6, 0]);
    let tx = Tx {
        hash: [9; 32],
        signer: vec![1],
        anchor: Tip {
            height: 3,
            id: [4; 32],
        },
        target: "t".into(),
        size: 1,
        payload: Some(vec![6]),
        receipt: None,
    };
    assert_eq!(abi::decode::<Tx>(&bytes).unwrap(), tx);
    let mut located = 7u64.to_le_bytes().to_vec();
    located.extend(2u32.to_le_bytes());
    located.extend(8u64.to_le_bytes());
    located.extend(&bytes);
    let at = Located {
        height: 7,
        position: 2,
        time: 8,
        tx,
    };
    assert_eq!(abi::decode::<Located>(&located).unwrap(), at);
    let mut ask = vec![0];
    ask.extend(7u64.to_le_bytes());
    ask.extend(2u32.to_le_bytes());
    ask.extend(9u32.to_le_bytes());
    let by_place = TxAsk {
        tx: TxRef::At {
            height: 7,
            position: 2,
        },
        most: 9,
    };
    assert_eq!(abi::encode(&by_place), ask);
    let page = Page {
        blocks: Vec::new(),
        listed_from: Some(3),
    };
    let mut listed = vec![0, 0, 0, 0, 1];
    listed.extend(3u64.to_le_bytes());
    assert_eq!(abi::decode::<Page>(&listed).unwrap(), page);
}

#[test]
fn finding_a_tx_and_the_blocks_read_for_it_follow_the_nodes_field_order() {
    let mut ask = vec![9; 32];
    ask.extend(5u32.to_le_bytes());
    let find = TxFind {
        hash: [9; 32],
        most: 5,
    };
    assert_eq!(abi::encode(&find), ask);
    let mut nowhere = vec![0, 1];
    nowhere.extend(3u64.to_le_bytes());
    nowhere.extend(7u64.to_le_bytes());
    let found = TxFound {
        located: None,
        covers: Some(Covers {
            from: 3,
            through: 7,
        }),
    };
    assert_eq!(abi::decode::<TxFound>(&nowhere).unwrap(), found);
}

#[test]
fn the_end_of_a_tx_is_framed_so_that_a_kind_added_later_is_one_a_reader_passes_over() {
    assert_eq!(abi::encode(&TxEndAsk { hash: [9; 32] }), [9; 32]);
    let read = |bytes: &[u8]| abi::decode::<Option<Open<TxEnd>>>(bytes).unwrap().unwrap();
    assert_eq!(read(&[1, 1, 0, 0, 0, 0]).read(), Some(TxEnd::Waits));
    let mut ended = vec![1, 16, 0, 0, 0, 1];
    ended.extend(7u64.to_le_bytes());
    ended.extend([0, 2, 0, 0, 0, 5, 6]);
    let outcome = abi::Outcome::Applied { output: vec![5, 6] };
    assert_eq!(
        read(&ended).read(),
        Some(TxEnd::Ended { height: 7, outcome })
    );
    assert_eq!(read(&[1, 1, 0, 0, 0, 2]).read(), None);
}

#[test]
fn the_range_reads_follow_the_nodes_field_order() {
    let mut ask = vec![1];
    ask.extend(10u64.to_le_bytes());
    ask.extend(2u32.to_le_bytes());
    let facts_ask = FactsAsk {
        before: Some(10),
        limit: 2,
    };
    assert_eq!(abi::encode(&facts_ask), ask);
    let mut listed = vec![1, 0, 0, 0];
    listed.extend(9u64.to_le_bytes());
    listed.extend([1; 32]);
    listed.extend([2; 32]);
    listed.extend(8u64.to_le_bytes());
    listed.extend(0u64.to_le_bytes());
    listed.push(0);
    listed.extend(7u32.to_le_bytes());
    listed.push(0);
    let facts = FactsPage {
        blocks: vec![Facts {
            height: 9,
            id: [1; 32],
            parent: [2; 32],
            time: 8,
            epoch: 0,
            proposer: None,
            txs: 7,
        }],
        listed_from: None,
    };
    assert_eq!(abi::decode::<FactsPage>(&listed).unwrap(), facts);
    let mut range = vec![1];
    range.extend(9u64.to_le_bytes());
    range.extend(3u32.to_le_bytes());
    range.extend(4u64.to_le_bytes());
    range.extend([1, 1, 0, 0, 0, b't']);
    range.extend(5u32.to_le_bytes());
    let asked = TxRange {
        before: Some(TxPlace {
            height: 9,
            position: 3,
        }),
        oldest: 4,
        target: Some("t".into()),
        limit: 5,
    };
    assert_eq!(abi::encode(&asked), range);
    let mut page = vec![1, 0, 0, 0];
    page.extend(9u64.to_le_bytes());
    page.extend(2u32.to_le_bytes());
    page.extend(8u64.to_le_bytes());
    page.extend([4; 32]);
    page.extend([1, 0, 0, 0, 1]);
    page.extend(3u64.to_le_bytes());
    page.extend([5; 32]);
    page.extend([1, 0, 0, 0, b't']);
    page.extend(6u32.to_le_bytes());
    page.extend([1, 1]);
    page.push(1);
    page.extend(9u64.to_le_bytes());
    page.extend(1u32.to_le_bytes());
    let rows = TxPage {
        txs: vec![TxSummary {
            height: 9,
            position: 2,
            time: 8,
            hash: [4; 32],
            signer: vec![1],
            anchor: Tip {
                height: 3,
                id: [5; 32],
            },
            target: "t".into(),
            size: 6,
            applied: Some(true),
        }],
        next: Some(TxPlace {
            height: 9,
            position: 1,
        }),
    };
    assert_eq!(abi::decode::<TxPage>(&page).unwrap(), rows);
}

#[test]
fn a_status_from_another_contract_reads_while_its_layout_is_this_one() {
    let newer = Status {
        network: "n".into(),
        time: 1,
        block_time_ms: 2,
        epoch_length: 3,
        height: 4,
        tip: [5; 32],
        root: Root([6; 32]),
        epoch: 7,
        identity: vec![8],
        contract: NODE_CONTRACT + 1,
        genesis: [9; 32],
        roles: abi::Roles::from_iter([(abi::role::IDENTITY, "i")]),
    };
    let older = Status {
        contract: NODE_CONTRACT - 1,
        ..newer.clone()
    };
    for status in [newer, older] {
        assert_eq!(
            abi::decode::<Status>(&abi::encode(&status)).unwrap(),
            status
        );
    }
}

#[test]
fn a_status_laid_out_another_way_names_its_node_and_the_contract_it_speaks() {
    let text = |text: &str| [&(text.len() as u32).to_le_bytes()[..], text.as_bytes()].concat();
    let mut bytes = text("n");
    for number in [1u64, 2, 3, 4] {
        bytes.extend(number.to_le_bytes());
    }
    bytes.extend([5; 32]);
    bytes.extend([6; 32]);
    bytes.extend(7u64.to_le_bytes());
    bytes.extend([1, 0, 0, 0, 8]);
    bytes.extend(4u32.to_le_bytes());
    bytes.extend([9; 32]);
    for role in ["r", "v", "i"] {
        bytes.extend(text(role));
    }
    let refusal = abi::decode::<Status>(&bytes).unwrap_err();
    assert!(
        refusal
            .sentence
            .contains("this node speaks contract 4, whose status this reader does not read"),
        "{}",
        refusal.sentence
    );
    let head = StatusHead::of(&bytes).unwrap();
    assert_eq!((head.identity, head.contract), (vec![8], 4));
    assert_eq!(StatusHead::of(b"<html>"), None);
}

#[test]
fn a_status_decodes_the_nodes_field_order_ending_in_the_roles() {
    let text = |text: &str| [&(text.len() as u32).to_le_bytes()[..], text.as_bytes()].concat();
    let mut bytes = text("n");
    for number in [1u64, 2, 3, 4] {
        bytes.extend(number.to_le_bytes());
    }
    bytes.extend([5; 32]);
    bytes.extend([6; 32]);
    bytes.extend(7u64.to_le_bytes());
    bytes.extend([1, 0, 0, 0, 8]);
    bytes.extend(NODE_CONTRACT.to_le_bytes());
    bytes.extend([9; 32]);
    let rows = [
        (abi::role::AWAITS, "a"),
        (abi::role::BLOBS, "b"),
        (abi::role::EGRESS, "e"),
        (abi::role::IDENTITY, "i"),
        (abi::role::PROGRAMS, "r"),
        (abi::role::VALIDATORS, "v"),
    ];
    bytes.extend((rows.len() as u32).to_le_bytes());
    for (role, program) in rows {
        bytes.extend(text(role));
        bytes.extend(text(program));
    }
    let status = Status {
        network: "n".into(),
        time: 1,
        block_time_ms: 2,
        epoch_length: 3,
        height: 4,
        tip: [5; 32],
        root: Root([6; 32]),
        epoch: 7,
        identity: vec![8],
        contract: NODE_CONTRACT,
        genesis: [9; 32],
        roles: abi::Roles::from_iter([
            (abi::role::PROGRAMS, "r"),
            (abi::role::VALIDATORS, "v"),
            (abi::role::IDENTITY, "i"),
            (abi::role::BLOBS, "b"),
            (abi::role::AWAITS, "a"),
            (abi::role::EGRESS, "e"),
        ]),
    };
    assert_eq!(abi::decode::<Status>(&bytes).unwrap(), status);
}

#[test]
fn receipt_decodes_the_hosts_nested_runs() {
    let bytes = [
        1, 0, 0, 0, b'a', 0, 1, 0, 0, 0, 7, 0, 0, 0, 0, 1, 0, 0, 0, //
        1, 0, 0, 0, b'b', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let receipt: Receipt = abi::decode(&bytes).unwrap();
    assert_eq!(receipt.program, "a");
    assert_eq!(receipt.outcome, abi::Outcome::Applied { output: vec![7] });
    assert_eq!(receipt.nested.len(), 1);
    assert_eq!(receipt.nested[0].program, "b");
}

#[test]
fn network_decodes_the_nodes_bytes() {
    let mut bytes = Vec::new();
    bytes.extend(2u64.to_le_bytes());
    bytes.extend(2u32.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend([9, 1]);
    bytes.extend(1u64.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend([7, 0]);
    let network = Network {
        height: 2,
        members: vec![
            PeerStatus {
                key: vec![9],
                signed: Some(1),
            },
            PeerStatus {
                key: vec![7],
                signed: None,
            },
        ],
    };
    assert_eq!(abi::decode::<Network>(&bytes).unwrap(), network);
    assert_eq!(abi::encode(&network), bytes);
}

#[test]
fn a_submit_is_its_frame_then_one_preconfirm_byte() {
    let submit = |preconfirm| {
        abi::encode(&Submit {
            frame: vec![7],
            preconfirm,
        })
    };
    assert_eq!(submit(Preconfirm::Off), [1, 0, 0, 0, 7, 0]);
    assert_eq!(submit(Preconfirm::On), [1, 0, 0, 0, 7, 1]);
}

#[test]
fn a_head_is_its_height_its_id_and_its_time_in_48_bytes() {
    let head = Head {
        height: 1,
        id: [2; 32],
        time: 3,
    };
    let bytes = abi::encode(&head);
    let mut expected = 1u64.to_le_bytes().to_vec();
    expected.extend([2; 32]);
    expected.extend(3u64.to_le_bytes());
    assert_eq!(bytes, expected);
    assert_eq!(bytes.len(), 48);
}

#[test]
fn the_watch_wire_keeps_the_nodes_tags() {
    let ask = Watch::Ask {
        id: 1,
        frame: vec![9],
    };
    assert_eq!(abi::encode(&ask), [0, 1, 0, 0, 0, 1, 0, 0, 0, 9]);
    assert_eq!(abi::encode(&Watch::Drop { id: 2 }), [1, 2, 0, 0, 0]);
    assert_eq!(abi::encode(&Outcome::Answered(vec![7])), [0, 1, 0, 0, 0, 7]);
    let refused = Outcome::Refused(abi::Refusal::new("r", "s"));
    assert_eq!(abi::encode(&refused)[0], 1);
    assert_eq!(abi::encode(&Outcome::Moved), [2]);
    let answer = Pushed::Answer {
        id: 3,
        height: 4,
        outcome: Outcome::Moved,
    };
    assert_eq!(
        abi::encode(&answer),
        [0, 3, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 2]
    );
    let block = Pushed::Block {
        height: 5,
        root: Root([0; 32]),
        writes: vec![(vec![8], None)],
        answers: vec![(6, Outcome::Moved)],
    };
    let mut bytes = vec![1];
    bytes.extend(5u64.to_le_bytes());
    bytes.extend([0; 32]);
    bytes.extend([1, 0, 0, 0, 1, 0, 0, 0, 8, 0]);
    bytes.extend([1, 0, 0, 0, 6, 0, 0, 0, 2]);
    assert_eq!(abi::encode(&block), bytes);
    assert_eq!(abi::decode::<Pushed>(&bytes).unwrap(), block);
}

#[test]
fn a_session_carries_the_catalog_read_under_a_tag_after_the_ones_it_had() {
    let carried = SessionRoute::carrying(route::CATALOG);
    assert_eq!(carried, Some(SessionRoute::Catalog));
    assert_eq!(SessionRoute::carrying(route::CATALOG_PUT), None);
    assert_eq!(abi::encode(&SessionRoute::Status), [8]);
    assert_eq!(abi::encode(&SessionRoute::Catalog), [9]);
}

fn state(waiting: Waiting) -> Setup {
    Setup {
        founding: 4,
        seen: 2,
        progress: Vec::new(),
        waiting,
    }
}

#[test]
fn a_founding_is_shown_to_an_app_that_reads_what_it_waits_on() {
    let asked = |kind| {
        Waiting::Input(Input {
            title: "Name your network".to_owned(),
            caption: String::new(),
            kind,
        })
    };
    let read = [
        Waiting::Working,
        asked(InputKind::Secret),
        asked(InputKind::Open {
            url: "https://example.org".to_owned(),
            back: String::new(),
        }),
        Waiting::Done,
    ];
    for waiting in read {
        assert_eq!(state(waiting.clone()).at(setup::FIRST_LEVEL - 1), None);
        let earlier = state(waiting.clone()).at(setup::FIRST_LEVEL);
        let as_before = state(waiting.clone()).with_parts();
        assert_eq!(earlier, Some(SetupAnswer::State(as_before)));
        for level in [setup::LEVEL, setup::LEVEL + 1] {
            let shown = state(waiting.clone()).at(level);
            assert_eq!(shown, Some(SetupAnswer::Shown(state(waiting.clone()))));
        }
    }
}

#[test]
fn the_details_name_the_level_the_app_and_the_node_both_speak() {
    let details = |level| Waiting::Details {
        level,
        node: vec![7],
    };
    let shown = |app| state(details(setup::LEVEL)).at(app);
    let earlier = state(details(setup::FIRST_LEVEL)).with_parts();
    assert_eq!(shown(setup::FIRST_LEVEL), Some(SetupAnswer::State(earlier)));
    let newer = SetupAnswer::Shown(state(details(setup::LEVEL)));
    assert_eq!(shown(setup::LEVEL + 1), Some(newer));
}

#[test]
fn a_part_says_what_it_is_to_an_app_that_reads_it_and_an_earlier_one_reads_it_as_before() {
    let part = Part {
        title: "#founders".into(),
        progress: Progress::Done,
        kind: "room".into(),
    };
    let step = Step {
        title: "Opening".into(),
        caption: String::new(),
        progress: Progress::Running,
        about: String::new(),
        parts: vec![part.clone()],
    };
    let founding = Setup {
        progress: vec![step],
        ..state(Waiting::Working)
    };
    let as_before = [&9u32.to_le_bytes()[..], b"#founders", &[2]].concat();
    let ends = |answer: &SetupAnswer, part: &[u8]| {
        let bytes = abi::encode(answer);
        assert!(bytes.ends_with(&[part, &[0]].concat()), "{bytes:?}");
        bytes[0]
    };
    let earlier = founding.clone().at(setup::KINDS_LEVEL - 1).unwrap();
    assert_eq!(ends(&earlier, &as_before), 7);
    let shown = founding.clone().at(setup::KINDS_LEVEL).unwrap();
    let kind = [&4u32.to_le_bytes()[..], b"room"].concat();
    assert_eq!(ends(&shown, &[as_before, kind].concat()), 8);
    let SetupAnswer::State(earlier) = earlier else {
        panic!("an earlier app is answered as it was");
    };
    let read: Setup = earlier.with_parts();
    let unsaid = Part {
        kind: String::new(),
        ..part
    };
    assert_eq!(read.progress[0].parts, [unsaid]);
}

#[test]
fn an_answer_is_written_for_the_level_the_ask_names_or_the_first() {
    let at = Watching {
        founding: 7,
        seen: 2,
    };
    let level = setup::LEVEL;
    let say = |bytes: Vec<u8>| SetupAsk::SayFor {
        at,
        said: Said::Restart,
        reader: Open::carried(bytes),
    };
    let reader = Reader {
        languages: Vec::new(),
        level: Later(level),
    };
    let from_an_app_before_the_level = abi::encode(&reader.languages);
    let asks = [
        (
            SetupAsk::Watch {
                level,
                watching: at,
            },
            level,
        ),
        (say(abi::encode(&reader)), level),
        (say(from_an_app_before_the_level), setup::FIRST_LEVEL),
        (
            SetupAsk::Say {
                at,
                said: Said::Restart,
            },
            setup::FIRST_LEVEL,
        ),
    ];
    for (ask, level) in asks {
        assert_eq!(ask.level(), level, "{ask:?}");
    }
}

#[test]
fn a_setup_ask_and_its_answer_keep_the_bytes_an_installed_app_speaks() {
    let at = Watching {
        founding: 7,
        seen: 2,
    };
    let standing = [7u64.to_le_bytes(), 2u64.to_le_bytes()].concat();
    let say = |said| abi::encode(&SetupAsk::Say { at, said });
    let bytes = |tag: u8, said: &[u8]| [&[tag][..], &standing, said].concat();
    let watch = SetupAsk::Watch {
        level: 7,
        watching: at,
    };
    assert_eq!(
        abi::encode(&watch),
        [&[14, 7, 0, 0, 0][..], &standing].concat()
    );
    let reply = Reply::Text("a".to_owned());
    let mut replied = vec![0];
    replied.extend(abi::encode(&reply));
    assert_eq!(say(Said::Reply(reply)), bytes(16, &replied));
    let keyed = Said::Keyed {
        scheme: abi::Scheme::MlDsa65,
        key: vec![1],
    };
    assert_eq!(say(keyed), bytes(16, &[1, 5, 1, 0, 0, 0, 1]));
    assert_eq!(say(Said::Signed(vec![2])), bytes(16, &[2, 1, 0, 0, 0, 2]));
    assert_eq!(say(Said::Restart), bytes(16, &[3]));
    assert_eq!(say(Said::OpenDesk), bytes(16, &[4]));
    let name = Said::Name(Named {
        level: 7,
        network: "pond".to_owned(),
        name: "Ada".to_owned(),
    });
    let named = [
        &[5, 7, 0, 0, 0, 4, 0, 0, 0][..],
        b"pond",
        &[3, 0, 0, 0],
        b"Ada",
    ]
    .concat();
    assert_eq!(say(name), bytes(16, &named));
    assert_eq!(abi::encode(&SetupAsk::Catalog), [3]);
    let reader = Reader {
        languages: vec!["ko".to_owned()],
        level: Later(8),
    };
    let spoken = [&[1, 0, 0, 0, 2, 0, 0, 0][..], b"ko", &[8, 0, 0, 0]].concat();
    let framed = [&[14, 0, 0, 0][..], &spoken].concat();
    let watch = SetupAsk::WatchFor {
        level: 7,
        watching: at,
        reader: Open::of(&reader),
    };
    assert_eq!(
        abi::encode(&watch),
        [&[17, 7, 0, 0, 0][..], &standing, &framed].concat()
    );
    let restart = SetupAsk::SayFor {
        at,
        said: Said::Restart,
        reader: Open::of(&reader),
    };
    assert_eq!(
        abi::encode(&restart),
        bytes(18, &[&[3][..], &framed].concat())
    );
    assert_eq!(watch.languages(), ["ko"]);
    assert_eq!(restart.languages(), ["ko"]);
    let grown = [&[15, 0, 0, 0][..], &spoken, &[1]].concat();
    let newer = bytes(18, &[&[3][..], &grown].concat());
    let newer = abi::decode::<SetupAsk>(&newer).unwrap();
    assert_eq!(
        newer.languages(),
        ["ko"],
        "a field this node does not know is passed over"
    );
    assert!(
        SetupAsk::Say {
            at,
            said: Said::Restart
        }
        .languages()
        .is_empty()
    );
    assert_eq!(abi::encode(&SetupAnswer::Refused("a".into()))[0], 2);
    let details = state(Waiting::Details {
        level: 7,
        node: vec![9],
    });
    let answers = [
        SetupAnswer::State(details.clone().with_parts()),
        SetupAnswer::Shown(details),
    ];
    for (answer, tag) in answers.into_iter().zip([7, 8]) {
        let mut told = vec![tag];
        told.extend(4u64.to_le_bytes());
        told.extend(2u64.to_le_bytes());
        told.extend([0, 0, 0, 0, 6, 7, 0, 0, 0, 1, 0, 0, 0, 9]);
        assert_eq!(abi::decode::<SetupAnswer>(&told).unwrap(), answer);
        assert_eq!(abi::encode(&answer), told);
    }
}

#[test]
fn a_sessions_asks_for_the_heads_and_a_follow_come_after_the_two_it_always_had() {
    let ask = |asked: SessionAsked| {
        let ask = SessionAsk {
            id: 1,
            pass: None,
            asked,
        };
        abi::encode(&ask).split_off(9)
    };
    assert_eq!(ask(SessionAsked::Release(2)), [1, 2, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(ask(SessionAsked::Heads), [2]);
    let follow = Follow {
        program: "p".into(),
        keys: true,
        flushed: false,
        writes: Writes::Under(vec![vec![7]]),
        seed: true,
    };
    let bytes = [3, 1, 0, 0, 0, b'p', 1, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 7, 1];
    assert_eq!(ask(SessionAsked::Follow(follow)), bytes);
    let watch = Watch::Drop { id: 5 };
    let watched = [4, 9, 0, 0, 0, 0, 0, 0, 0, 1, 5, 0, 0, 0];
    assert_eq!(ask(SessionAsked::Watch { follow: 9, watch }), watched);
    let call = LaneCall {
        node: vec![8],
        lane: "a".to_owned(),
        meta: vec![7],
        body: Vec::new(),
    };
    let called = [
        5, 1, 0, 0, 0, 8, 1, 0, 0, 0, b'a', 1, 0, 0, 0, 7, 0, 0, 0, 0,
    ];
    assert_eq!(ask(SessionAsked::Lane(call)), called);
}

#[test]
fn a_session_takes_the_longest_submit_and_refuses_an_ask_past_its_message() {
    let submit = Submit {
        frame: vec![0; abi::BLOCK_BYTES],
        preconfirm: Preconfirm::Off,
    };
    assert_eq!(abi::encode(&submit).len(), SUBMIT_BODY_BYTES);
    let ask = |body: usize| SessionAsk {
        id: 1,
        pass: None,
        asked: SessionAsked::Route {
            route: SessionRoute::Submit,
            body: vec![0; body],
        },
    };
    let room = SESSION_MESSAGE_BYTES - abi::encode(&ask(0)).len();
    assert!(room > SUBMIT_BODY_BYTES);
    let longest = ask(room).message().map(|message| message.len());
    assert_eq!(longest, Ok(SESSION_MESSAGE_BYTES));
    let refused = ask(room + 1).message().unwrap_err();
    assert_eq!(refused.reason, reason::CAPACITY);
}

#[test]
fn a_step_and_each_question_and_answer_keep_the_bytes_an_installed_app_speaks() {
    let text = |text: &str| [&(text.len() as u32).to_le_bytes()[..], text.as_bytes()].concat();
    let shown = Setup {
        progress: vec![Step {
            title: "Genesis".into(),
            caption: "Writing".into(),
            progress: Progress::Running,
            about: "The first block".into(),
            parts: vec![Part {
                title: "Keys".into(),
                progress: Progress::Done,
                kind: "key".into(),
            }],
        }],
        ..state(Waiting::Input(Input {
            title: "Key".into(),
            caption: "Paste it".into(),
            kind: InputKind::Secret,
        }))
    };
    let step = [
        text("Genesis"),
        text("Writing"),
        vec![1],
        text("The first block"),
        vec![1, 0, 0, 0],
        text("Keys"),
        vec![2],
        text("key"),
    ];
    let told = [
        4u64.to_le_bytes().to_vec(),
        2u64.to_le_bytes().to_vec(),
        vec![1, 0, 0, 0],
        step.concat(),
        vec![1],
        text("Key"),
        text("Paste it"),
        vec![4],
    ];
    assert_eq!(abi::encode(&shown), told.concat());
    let standing = [
        Progress::Waiting,
        Progress::Running,
        Progress::Done,
        Progress::Failed,
    ];
    assert_eq!(
        standing.map(|progress| abi::encode(&progress)[0]),
        [0, 1, 2, 3]
    );
    let choice = Choice {
        id: "1".into(),
        title: "One".into(),
        caption: String::new(),
        chosen: true,
    };
    let chosen = [
        vec![1, 1, 0, 0, 0],
        text("1"),
        text("One"),
        text(""),
        vec![1, 0],
    ];
    let kinds = [
        (
            InputKind::Text {
                default: "pond".into(),
            },
            [vec![0], text("pond")].concat(),
        ),
        (
            InputKind::Choose {
                choices: vec![choice],
                many: false,
            },
            chosen.concat(),
        ),
        (
            InputKind::ModelAccount { node: vec![7] },
            vec![2, 1, 0, 0, 0, 7],
        ),
        (
            InputKind::Open {
                url: "u".into(),
                back: "b".into(),
            },
            [vec![3], text("u"), text("b")].concat(),
        ),
        (InputKind::Secret, vec![4]),
    ];
    for (kind, bytes) in kinds {
        assert_eq!(abi::encode(&kind), bytes);
    }
    let account = ModelAccount {
        provider: "p".into(),
        name: "a".into(),
        base: "b".into(),
        kind: "key".into(),
        sealed: vec![8],
    };
    let sealed = [
        text("p"),
        text("a"),
        text("b"),
        text("key"),
        vec![1, 0, 0, 0, 8],
    ]
    .concat();
    let replies = [
        (Reply::Text("t".into()), [vec![0], text("t")].concat()),
        (
            Reply::Chosen(vec!["1".into()]),
            [vec![1, 1, 0, 0, 0], text("1")].concat(),
        ),
        (Reply::ModelAccount(account), [vec![2], sealed].concat()),
    ];
    for (reply, bytes) in replies {
        let said = Said::Reply(reply);
        assert_eq!(abi::encode(&said), [vec![0], bytes].concat());
    }
}

#[test]
fn a_node_from_before_a_health_field_is_still_read() {
    let first = r#"{"network":"pond","contract":4,"build":{"commit":null,"started_ms":1000,
        "started_at":3},"now_ms":2000,"block_time_ms":100,"epoch_length":600,"tip":{"height":12,
        "time_ms":1990,"age_ms":10,"epoch":0},"rate":{"since":4,"blocks":8,"seconds":0.8,
        "blocks_per_s":10.0,"floor":7.0,"below_floor":false},"slow":[{"height":9,"total_ms":150,
        "behind_ms":10,"commands":2,"commands_ms":20,"executing_ms":30,"committing_ms":40,
        "verifying_ms":5,"publishing_ms":6,"recording_ms":7,"proposer_ms":3,"history_ms":4,
        "receipting_ms":8,"seating_ms":9,"snapshot_ms":11,"slowest":{"ms":25,"program":"chat",
        "position":2,"tx":"ab"}}],"remembered":{"blocks":1,"from":9,"by_program":[
        {"program":"chat","blocks":1,"slowest_ms":25}]},"members":[{"key":"07","signed":12}],
        "roles":{"files":"files"}}"#;
    let health: health::Health = serde_json::from_str(first).unwrap();
    assert_eq!(health.node, "");
    assert_eq!(health.tip.height, 12);
    assert_eq!(health.slow[0].snapshot_ms, 11);
    assert_eq!(health.slow[0].commit_step, None);
    assert_eq!(health.slow[0].inside, health::Inside::default());
    assert_eq!(health.blob_store, health::BlobStore::default());
    assert_eq!(health.applied, health::Applied::default());
    assert!(health.frames.is_empty());
    let applied = r#"{"blocks":2,"total_us":9,"executing_us":5,"committing_us":3,"programs":[{
        "program":"chat","runs":4,"own_us":1,"state_us":2,"blobs_us":0,"queries_us":0,
        "loading_us":0,"parking_us":0}]}"#;
    let applied: health::Applied = serde_json::from_str(applied).unwrap();
    assert_eq!((applied.steps.len(), applied.counted), (0, None));
    assert_eq!(applied.programs[0].instances_us, 0);
    assert!(health.queried.is_empty());
    assert_eq!(health.queries, None);
    assert!(health.requests.is_empty());
    assert_eq!(health.activity, None);
    let store = r#"{"segments":2,"segment_bytes":32,"live_bytes":10,"dead_bytes":20,"records":3,
        "framed_files":1,"framed_bytes":7}"#;
    let store: health::BlobStore = serde_json::from_str(store).unwrap();
    assert_eq!(store.framed_bytes, 7);
    assert_eq!((store.released_bytes, store.held_from), (0, None));
}

#[test]
fn health_answers_the_names_installed_apps_read() {
    let step = || health::Step {
        step: "merkleize".into(),
        program: Some("chat".into()),
        ms: 35,
    };
    let health = health::Health {
        slow: vec![health::Slow {
            slowest: Some(health::Slowest::default()),
            commit_step: Some(step()),
            execute_step: Some(step()),
            ..health::Slow::default()
        }],
        ..health::Health::default()
    };
    let answered = serde_json::to_value(&health).unwrap();
    let read = |at: &str, names: &[&str]| {
        let object = answered.pointer(at).unwrap().as_object().unwrap();
        for name in names {
            assert!(object.contains_key(*name), "{at} lost {name}");
        }
    };
    let top = [
        "node",
        "now_ms",
        "block_time_ms",
        "build",
        "tip",
        "slow",
        "remembered",
    ];
    read("", &top);
    read("/build", &["commit", "started_ms", "started_at"]);
    read("/tip", &["height"]);
    read("/remembered", &["from"]);
    let slow = [
        "height",
        "total_ms",
        "behind_ms",
        "commands",
        "commands_ms",
        "executing_ms",
        "committing_ms",
        "verifying_ms",
        "publishing_ms",
        "recording_ms",
        "proposer_ms",
        "history_ms",
        "receipting_ms",
        "seating_ms",
        "snapshot_ms",
        "slowest",
        "commit_step",
    ];
    read("/slow/0", &slow);
    read("/slow/0/slowest", &["ms", "program", "position", "tx"]);
    read("/slow/0/commit_step", &["step", "program", "ms"]);
}

#[test]
fn the_source_of_an_offered_core_is_told_in_a_frame_a_later_build_may_grow() {
    let source = abi::protocol::Source {
        repository: "r".to_owned(),
        commit: abi::BlobId::Sha1([4; 20]),
        inputs: vec![abi::protocol::Input {
            name: "n".to_owned(),
            value: "v".to_owned(),
        }],
        executes: 12,
    };
    let mut row = vec![1, 0, 0, 0, b'r', 1];
    row.extend([4; 20]);
    row.extend([1, 0, 0, 0, 1, 0, 0, 0, b'n', 1, 0, 0, 0, b'v']);
    row.extend(12u64.to_le_bytes());
    let told = |row: &[u8]| {
        let length = u32::try_from(row.len()).unwrap().to_le_bytes();
        [&[1], &length[..], row].concat()
    };
    let read = |bytes: Vec<u8>| abi::decode::<CoreSource>(&bytes).unwrap().source;
    assert_eq!(read(told(&row)).unwrap().read(), Some(source.clone()));
    row.push(9);
    assert_eq!(read(told(&row)).unwrap().read(), Some(source));
    assert_eq!(read(vec![0]), None);
}

#[test]
fn the_core_a_node_offers_follows_the_nodes_field_order() {
    let blob = |n: u8| abi::BlobId::Sha256([n; 32]);
    let mut ask = vec![1, 0, 0, 0, 0];
    ask.extend([7; 32]);
    assert_eq!(
        abi::decode::<CoreAsk>(&ask).unwrap(),
        CoreAsk {
            take: vec![blob(7)]
        }
    );
    let mut offer = vec![1, 0, 0, 0, 6];
    offer.extend(5u64.to_le_bytes());
    offer.extend([1, 0]);
    offer.extend([9; 32]);
    offer.extend([1, 0, 0, 0, 1, 0, 0, 0, b'l', 0]);
    offer.extend([7; 32]);
    offer.extend(3u64.to_le_bytes());
    offer.push(0);
    offer.extend([8; 32]);
    offer.extend(4u64.to_le_bytes());
    let platform = CorePlatform {
        name: "l".into(),
        node: CoreBinary {
            blob: blob(7),
            len: 3,
        },
        halo: CoreBinary {
            blob: blob(8),
            len: 4,
        },
    };
    assert_eq!(
        abi::decode::<CoreOffer>(&offer).unwrap(),
        CoreOffer {
            node: vec![6],
            executes: 5,
            commit: Some(blob(9)),
            platforms: vec![platform]
        }
    );
}
