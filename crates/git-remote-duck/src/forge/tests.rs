use serde_json::{Value, json};

use super::*;
use crate::tests::carried;

fn walk() -> Walk {
    Walk {
        haves: vec!["aa".into()],
        commits: vec![QueuedCommit {
            oid: "bb".into(),
            time: -3,
            uninteresting: true,
        }],
        objects: Vec::new(),
        trees: vec![PendingTree {
            tree: "cc".into(),
            against: vec!["dd".into()],
            from: 4,
        }],
    }
}

fn deep() -> DeepWalk {
    DeepWalk {
        walk: walk(),
        deepen: Some(1),
        client_shallows: vec!["ee".into()],
        depths: vec![("ff".into(), 2)],
        frontier: Vec::new(),
    }
}

fn bounds() -> Value {
    json!({
        "max_objects": 1, "max_delta_depth": 2, "max_object_size": 3, "push_walk": 4,
        "fetch_walk": 5, "merge_cost": 6, "page_size": 7, "log_walk": 8, "tree_walk": 9,
        "diff_bytes": 10, "blob_bytes": 11, "record_bytes": 12,
    })
}

#[test]
fn each_query_and_op_is_one_forge_takes_and_reads_back_the_same() {
    let forge = carried(include_str!("forge.schema"));
    let repo = || "app".to_owned();
    let queries = [
        Query::Repo { repo: repo() },
        Query::Advertise {
            repo: repo(),
            service: Service::UploadPack,
        },
        Query::Upload {
            repo: repo(),
            request: vec![1, 0xff],
        },
        Query::History {
            repo: repo(),
            walk: walk(),
        },
        Query::Shallow {
            repo: repo(),
            walk: deep(),
        },
        Query::Bounds,
        Query::Entries {
            repo: repo(),
            oids: vec!["aa".into()],
            first_entry_from: 6,
        },
        Query::Boundaries {
            repo: repo(),
            oids: vec!["aa".into()],
        },
    ];
    for query in queries {
        let said = serde_json::to_value(&query).unwrap();
        let bytes = forge.encode_query(&said).unwrap();
        let heard = borsh_json::decode(&forge.schema, &forge.query, "query", &bytes).unwrap();
        assert_eq!(serde_json::from_value::<Query>(heard).unwrap(), query);
    }
    let pack = Blob::from(BlobId::Sha256([7; 32]));
    let ops = [
        Op::Create {
            repo: repo(),
            hash: HashKind::Sha1.into(),
        },
        Op::Stage {
            repo: repo(),
            pack: pack.clone(),
        },
        Op::Push {
            repo: repo(),
            request: vec![2],
            pack: Some(pack),
        },
        Op::Push {
            repo: repo(),
            request: Vec::new(),
            pack: None,
        },
        Op::Receive {
            repo: repo(),
            pack: Some(PackFrom {
                pack: Blob::from(BlobId::Sha256([7; 32])),
                from: 12,
            }),
            shallow: vec!["aa".into()],
            refs: vec![RefMove {
                name: vec![b'r', 0xff],
                old: None,
                new: Some("bb".into()),
            }],
        },
    ];
    for op in ops {
        let said = serde_json::to_value(&op).unwrap();
        let heard = forge.decode_op(&forge.encode_op(&said).unwrap()).unwrap();
        assert_eq!(serde_json::from_value::<Op>(heard).unwrap(), op);
    }
}

#[test]
fn what_a_receive_returns_reads() {
    let forge = carried(include_str!("forge.schema"));
    let said = json!({
        "refs": [
            { "name": "72ff", "refused": null },
            { "name": "73", "refused": "it is protected" },
        ],
        "next": 700,
    });
    let returns = forge.returns.as_ref().unwrap();
    let (_, of) = returns.iter().find(|(op, _)| op == "Receive").unwrap();
    let output = borsh_json::encode(&forge.schema, of, "returned", &said).unwrap();
    let op = Op::Receive {
        repo: "app".into(),
        pack: None,
        shallow: Vec::new(),
        refs: Vec::new(),
    };
    let payload = forge
        .encode_op(&serde_json::to_value(&op).unwrap())
        .unwrap();
    let mut told = forge.returned("forge", &payload, &output);
    let received: Received = serde_json::from_value(told["returned"].take()).unwrap();
    assert_eq!(received.next, Some(700));
    assert_eq!(received.refs[0].name, [b'r', 0xff]);
    assert_eq!(received.refs[1].refused.as_deref(), Some("it is protected"));
}

#[test]
fn each_reply_forge_answers_reads() {
    let forge = carried(include_str!("forge.schema"));
    let heard = |reply: Value| -> Reply {
        let bytes = borsh_json::encode(&forge.schema, &forge.reply, "reply", &reply).unwrap();
        serde_json::from_value(forge.decode_reply(&bytes).unwrap()).unwrap()
    };
    let walked = serde_json::to_value(walk()).unwrap();
    let listed = json!([{ "oid": "aa", "kind": "commit" }]);
    let repo = json!({ "repo": {
        "height": 1,
        "bounds": bounds(),
        "repo": { "name": "app", "repo": {
            "hash": "sha256",
            "owner": { "account": 3 },
            "settings": { "head": "", "allow_force": true, "allow_delete": false },
            "refs_count": 1,
            "last_activity": 2,
        }},
    }});
    let Reply::Repo { repo, bounds: read } = heard(repo) else {
        panic!("a repository");
    };
    assert_eq!(HashKind::from(repo.repo.hash), HashKind::Sha256);
    assert!(repo.repo.settings.allow_force);
    assert_eq!((read.push_walk, read.page_size, read.tree_walk), (4, 7, 9));
    let closure = json!({ "closure": { "height": 1, "listed": listed, "next": walked } });
    let Reply::Closure { next, .. } = heard(closure) else {
        panic!("a closure");
    };
    assert_eq!(next, walk());
    let shallow = json!({ "shallow": {
        "height": 1,
        "listed": listed,
        "next": serde_json::to_value(deep()).unwrap(),
        "shallow": ["aa"],
        "unshallow": [],
    }});
    let Reply::Shallow { next, shallow, .. } = heard(shallow) else {
        panic!("a shallow page");
    };
    assert_eq!((next, shallow), (deep(), vec!["aa".to_owned()]));
    assert!(matches!(
        heard(json!({ "bounds": { "height": 1, "bounds": bounds() } })),
        Reply::Bounds { .. }
    ));
    let packed = json!({
        "kind": "tree", "len": 1, "base": null, "entry_len": 2, "from": 0, "bytes": "ff00",
    });
    let entries = json!({ "entries": { "height": 1, "entries": [
        { "oid": "aa", "stored": "loose" },
        { "oid": "bb", "stored": { "packed": packed } },
    ]}});
    let Reply::Entries { entries } = heard(entries) else {
        panic!("entries");
    };
    assert_eq!(entries[0].stored, StoredEntry::Loose);
    assert!(matches!(
        &entries[1].stored,
        StoredEntry::Packed { bytes, .. } if bytes == &[0xff, 0]
    ));
    let boundaries = json!({ "boundaries": { "height": 1, "boundaries": ["aa"] } });
    assert_eq!(
        heard(boundaries),
        Reply::Boundaries {
            boundaries: vec!["aa".into()]
        }
    );
}
