use abi::founding::{
    Answer, Blob, Choice, Consent, Found, Founded, Genesis, Input, InputKind, Key, ModelAccount,
    Next, Part, Progress, Reply, Request, Start, Step,
};
use abi::{BlobId, Outcome, Refusal, Scheme};

fn framed(bytes: &[u8]) -> Vec<u8> {
    let len = u32::try_from(bytes.len()).unwrap();
    [len.to_le_bytes().as_slice(), bytes].concat()
}

fn number(value: u64) -> [u8; 8] {
    value.to_le_bytes()
}

fn count(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}

fn tagged(tag: u8, fields: &[&[u8]]) -> Vec<u8> {
    [&[tag][..], &fields.concat()].concat()
}

fn text(value: &str) -> Vec<u8> {
    framed(value.as_bytes())
}

fn some(fields: &[&[u8]]) -> Vec<u8> {
    tagged(1, fields)
}

#[test]
fn every_answer_keeps_its_tag_and_bytes() {
    let refusal = Refusal::new("r", "s");
    let refusal_bytes = [text("r"), text("s")].concat();
    let genesis = Genesis {
        node: vec![1],
        halo: vec![2],
        read: vec!["r".into()],
    };
    let genesis_bytes = [framed(&[1]), framed(&[2]), count(1).to_vec(), text("r")].concat();
    let (found, found_bytes) = found();
    let founded = Founded {
        found,
        genesis: genesis.clone(),
    };
    let start = Start {
        halo: vec!["h".into()],
        founded: Some(founded),
    };
    let start_bytes = [
        [count(1).to_vec(), text("h")].concat(),
        some(&[&found_bytes, &genesis_bytes]),
    ]
    .concat();
    let account = ModelAccount {
        provider: "p".into(),
        name: "a".into(),
        base: "b".into(),
        kind: "k".into(),
        sealed: vec![9],
    };
    let account_bytes = [text("p"), text("a"), text("b"), text("k"), framed(&[9])].concat();
    let blob = BlobId::Sha256([3; 32]);
    let blob_bytes = [&[0u8][..], &[3; 32]].concat();
    let cases: Vec<(Answer, Vec<u8>)> = vec![
        (Answer::Start(start), tagged(0, &[&start_bytes])),
        (
            Answer::Queried(Ok(vec![4])),
            tagged(1, &[&[1], &framed(&[4])]),
        ),
        (
            Answer::Queried(Err(refusal.clone())),
            tagged(1, &[&[0], &refusal_bytes]),
        ),
        (
            Answer::Sent(Outcome::Applied { output: vec![4] }),
            tagged(2, &[&[0], &framed(&[4])]),
        ),
        (
            Answer::Sent(Outcome::Rejected(refusal)),
            tagged(2, &[&[1], &refusal_bytes]),
        ),
        (
            Answer::Answered(Reply::Text("t".into())),
            tagged(3, &[&[0], &text("t")]),
        ),
        (
            Answer::Answered(Reply::Chosen(vec!["c".into()])),
            tagged(3, &[&[1], &count(1), &text("c")]),
        ),
        (
            Answer::Answered(Reply::ModelAccount(account)),
            tagged(3, &[&[2], &account_bytes]),
        ),
        (
            Answer::Keyed(Key {
                founded: 5,
                scheme: Scheme::MlDsa65,
                founder: vec![7],
            }),
            tagged(4, &[&number(5), &[5], &framed(&[7])]),
        ),
        (
            Answer::Genesis(Ok(genesis)),
            tagged(5, &[&[1], &genesis_bytes]),
        ),
        (
            Answer::Genesis(Err("e".into())),
            tagged(5, &[&[0], &text("e")]),
        ),
        (
            Answer::Put(Ok(vec![blob])),
            tagged(6, &[&[1], &count(1), &blob_bytes]),
        ),
        (
            Answer::Consented(Ok(Consent {
                key: vec![1],
                proof: vec![2],
            })),
            tagged(7, &[&[1], &framed(&[1]), &framed(&[2])]),
        ),
        (
            Answer::Read(Ok(Some(vec![4]))),
            tagged(8, &[&[1], &[1], &framed(&[4])]),
        ),
        (Answer::Read(Ok(None)), tagged(8, &[&[1], &[0]])),
        (
            Answer::Read(Err("e".into())),
            tagged(8, &[&[0], &text("e")]),
        ),
        (Answer::Written(5), tagged(9, &[&number(5)])),
    ];
    for (answer, bytes) in cases {
        assert_eq!(abi::encode(&answer), bytes, "{answer:?}");
        assert_eq!(abi::decode::<Answer>(&bytes).unwrap(), answer);
    }
}

fn found() -> (Found, Vec<u8>) {
    let found = Found {
        network: "n".into(),
        founded: 5,
        founder: vec![7],
        halo: "h".into(),
        picked: vec!["p".into()],
        params: vec![("identity".into(), vec![8])],
    };
    let bytes = [
        text("n"),
        number(5).to_vec(),
        framed(&[7]),
        text("h"),
        [count(1).to_vec(), text("p")].concat(),
        [count(1).to_vec(), text("identity"), framed(&[8])].concat(),
    ]
    .concat();
    (found, bytes)
}

#[test]
fn every_request_keeps_its_tag_and_bytes() {
    let input = Input {
        title: "t".into(),
        caption: "c".into(),
        kind: InputKind::Choose {
            choices: vec![Choice {
                id: "i".into(),
                title: "t".into(),
                caption: "c".into(),
                chosen: true,
            }],
            many: false,
        },
    };
    let choice_bytes = [text("i"), text("t"), text("c"), vec![1]].concat();
    let input_bytes = [
        text("t"),
        text("c"),
        tagged(1, &[&count(1), &choice_bytes, &[0]]),
    ]
    .concat();
    let (found, found_bytes) = found();
    let cases: Vec<(Request, Vec<u8>)> = vec![
        (
            Request::Query {
                program: "p".into(),
                query: vec![1],
            },
            tagged(0, &[&text("p"), &framed(&[1])]),
        ),
        (
            Request::Send {
                program: "p".into(),
                op: vec![1],
            },
            tagged(1, &[&text("p"), &framed(&[1])]),
        ),
        (Request::Ask(input), tagged(2, &[&input_bytes])),
        (
            Request::FounderKey {
                network: "n".into(),
            },
            tagged(3, &[&text("n")]),
        ),
        (Request::Found(found), tagged(4, &[&found_bytes])),
        (
            Request::Put {
                kind: "chunk".into(),
                blobs: vec![Blob::Pack("a".into()), Blob::Bytes(vec![2])],
            },
            tagged(
                5,
                &[
                    &text("chunk"),
                    &count(2),
                    &tagged(0, &[&text("a")]),
                    &tagged(1, &[&framed(&[2])]),
                ],
            ),
        ),
        (
            Request::NodeConsent {
                account: 1,
                generation: 2,
                expires_at: 3,
            },
            tagged(6, &[&number(1), &number(2), &number(3)]),
        ),
        (Request::Done, vec![7]),
        (Request::Failed("w".into()), tagged(8, &[&text("w")])),
        (
            Request::Read {
                path: "seed/seed.toml".into(),
                offset: 1,
                len: 2,
            },
            tagged(9, &[&text("seed/seed.toml"), &number(1), &number(2)]),
        ),
        (
            Request::Written {
                program: "model".into(),
                after: 4,
            },
            tagged(10, &[&text("model"), &number(4)]),
        ),
    ];
    for (request, bytes) in cases {
        assert_eq!(abi::encode(&request), bytes, "{request:?}");
        assert_eq!(abi::decode::<Request>(&bytes).unwrap(), request);
    }
}

#[test]
fn the_input_kinds_and_progress_keep_their_tags() {
    assert_eq!(
        abi::encode(&InputKind::Text {
            default: "d".into()
        }),
        tagged(0, &[&text("d")])
    );
    assert_eq!(
        abi::encode(&InputKind::ModelAccount { node: vec![1] }),
        tagged(2, &[&framed(&[1])])
    );
    let progress = [
        Progress::Waiting,
        Progress::Running,
        Progress::Done,
        Progress::Failed,
    ];
    for (tag, progress) in progress.into_iter().enumerate() {
        assert_eq!(abi::encode(&progress), [u8::try_from(tag).unwrap()]);
    }
}

#[test]
fn a_next_is_its_progress_then_its_request() {
    let next = Next {
        progress: vec![Step {
            title: "t".into(),
            caption: "c".into(),
            progress: Progress::Running,
            about: "a".into(),
            parts: vec![Part {
                title: "p".into(),
                progress: Progress::Done,
                kind: "room".into(),
            }],
        }],
        request: Request::Done,
    };
    let bytes = [
        count(1).to_vec(),
        text("t"),
        text("c"),
        vec![1],
        text("a"),
        count(1).to_vec(),
        text("p"),
        vec![2],
        text("room"),
        vec![7],
    ]
    .concat();
    assert_eq!(abi::encode(&next), bytes);
    assert_eq!(abi::decode::<Next>(&bytes).unwrap(), next);
}

#[test]
fn the_contract_names_its_level_and_exports() {
    assert_eq!(abi::founding::LEVEL, 11);
    assert_eq!(abi::founding::NAMED_LEVEL, 6);
    assert_eq!(abi::founding::GENESIS_LEVEL, 7);
    assert_eq!(abi::founding::SCHEME_LEVEL, 8);
    assert_eq!(abi::founding::LANGUAGES_LEVEL, 9);
    assert_eq!(abi::founding::CLOSED_LEVEL, 10);
    assert_eq!(abi::founding::KINDS_LEVEL, 11);
    assert_eq!(abi::founding::FILE, "founding.wasm");
    assert_eq!(abi::founding::LEVEL_EXPORT, "founding_level");
    assert_eq!(abi::founding::ALLOC, "founding_alloc");
    assert_eq!(abi::founding::NEXT, "founding_next");
    assert_eq!(abi::founding::MEMORY, "memory");
}

#[test]
fn build_carries_the_sealed_details_and_create_only_the_procedures_choices() {
    use abi::founding::{Build, Details, LEVEL};

    let build = Answer::Build(Build {
        details: Details {
            level: LEVEL,
            network: "pond".into(),
            name: "duck".into(),
            model: "m".into(),
            others: Vec::new(),
            account: ModelAccount {
                provider: "p".into(),
                name: "a".into(),
                base: "b".into(),
                kind: "k".into(),
                sealed: vec![9],
            },
        },
        created: None,
    });
    let bytes = tagged(
        10,
        &[
            &count(LEVEL),
            &text("pond"),
            &text("duck"),
            &text("m"),
            &text("p"),
            &text("a"),
            &text("b"),
            &text("k"),
            &framed(&[9]),
            &count(0),
            &[0],
        ],
    );
    assert_eq!(abi::encode(&build), bytes);
    assert_eq!(abi::decode::<Answer>(&bytes).unwrap(), build);
    let recover = Request::Recover("model".into());
    let bytes = tagged(12, &[&text("model")]);
    assert_eq!(abi::encode(&recover), bytes);
    assert_eq!(abi::decode::<Request>(&bytes).unwrap(), recover);
    let create = Request::Create {
        picked: vec!["id".into()],
        params: vec![("id".into(), vec![1])],
    };
    let bytes = tagged(
        11,
        &[
            &count(1),
            &text("id"),
            &count(1),
            &text("id"),
            &framed(&[1]),
        ],
    );
    assert_eq!(abi::encode(&create), bytes);
    assert_eq!(abi::decode::<Request>(&bytes).unwrap(), create);
}

#[test]
fn an_opened_founding_carries_only_the_names_after_every_earlier_answer() {
    use abi::founding::{LEVEL, Named, Opened};

    let opened = Answer::Opened(Opened {
        named: Named {
            level: LEVEL,
            network: "pond".into(),
            name: "duck".into(),
        },
        created: None,
    });
    let bytes = tagged(11, &[&count(LEVEL), &text("pond"), &text("duck"), &[0]]);
    assert_eq!(abi::encode(&opened), bytes);
    assert_eq!(abi::decode::<Answer>(&bytes).unwrap(), opened);
}

#[test]
fn a_founding_opened_for_its_founder_carries_their_languages_after_what_it_is_opened_with() {
    use abi::founding::{LEVEL, Named, Opened};

    let opened = Answer::OpenedFor {
        opened: Opened {
            named: Named {
                level: LEVEL,
                network: "pond".into(),
                name: "duck".into(),
            },
            created: None,
        },
        languages: vec!["ko".into(), "en".into()],
    };
    let names = [&count(LEVEL)[..], &text("pond"), &text("duck"), &[0]].concat();
    let bytes = tagged(14, &[&names, &count(2), &text("ko"), &text("en")]);
    assert_eq!(abi::encode(&opened), bytes);
    assert_eq!(abi::decode::<Answer>(&bytes).unwrap(), opened);
}

#[test]
fn a_sign_in_draws_and_calls_a_lane_and_asks_to_open_a_page_or_a_secret() {
    let requests = [
        (Request::Random { len: 3 }, tagged(13, &[&count(3)])),
        (
            Request::Lane {
                node: vec![4],
                lane: "model/sign-in".into(),
                body: vec![1],
            },
            tagged(14, &[&framed(&[4]), &text("model/sign-in"), &framed(&[1])]),
        ),
    ];
    for (request, bytes) in requests {
        assert_eq!(abi::encode(&request), bytes);
        assert_eq!(abi::decode::<Request>(&bytes).unwrap(), request);
    }
    let answers = [
        (Answer::Random(vec![7]), tagged(12, &[&framed(&[7])])),
        (
            Answer::Laned(Ok(vec![2])),
            tagged(13, &[&[1], &framed(&[2])]),
        ),
        (
            Answer::Laned(Err("gone".into())),
            tagged(13, &[&[0], &text("gone")]),
        ),
    ];
    for (answer, bytes) in answers {
        assert_eq!(abi::encode(&answer), bytes);
        assert_eq!(abi::decode::<Answer>(&bytes).unwrap(), answer);
    }
    let open = InputKind::Open {
        url: "https://example.com/authorize".into(),
        back: "http://127.0.0.1:1455/auth/callback".into(),
    };
    let bytes = tagged(
        3,
        &[
            &text("https://example.com/authorize"),
            &text("http://127.0.0.1:1455/auth/callback"),
        ],
    );
    assert_eq!(abi::encode(&open), bytes);
    assert_eq!(abi::encode(&InputKind::Secret), [4]);
}
