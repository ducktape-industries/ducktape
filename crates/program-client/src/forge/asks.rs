//! Everything git's helper asks of the forge program a link names, said by its own types with something in every part.
use serde_json::Value;

use super::*;
use crate::asks::{Ask, Side, Without};

pub(crate) fn all() -> Vec<Ask> {
    let queries = queries().into_iter().map(|(query, reply)| Ask {
        of: abi::role::FORGE,
        side: Side::Query,
        said: said(&query),
        reads: reply.map_or_else(Vec::new, |reply| parts(&said(&reply))),
        without: Without::Fails,
    });
    let ops = ops().into_iter().map(|(op, returned, without)| Ask {
        of: abi::role::FORGE,
        side: Side::Op,
        said: said(&op),
        reads: returned.map_or_else(Vec::new, |returned| parts(&said(&returned))),
        without,
    });
    queries.chain(ops).collect()
}

fn said(value: &impl Serialize) -> Value {
    serde_json::json!(value)
}

/// The path of each part of an answer.
fn parts(answer: &Value) -> Vec<String> {
    let steps: Vec<(String, &Value)> = match answer {
        Value::Object(fields) => {
            let fields = fields.iter();
            fields.map(|(name, field)| (name.clone(), field)).collect()
        }
        Value::Array(items) => {
            let items = items.iter().enumerate();
            items.map(|(at, item)| (at.to_string(), item)).collect()
        }
        _ => return vec![String::new()],
    };
    let below = steps.into_iter().flat_map(|(step, part)| {
        let below = parts(part).into_iter();
        below.map(move |path| match path.is_empty() {
            true => step.clone(),
            false => format!("{step}.{path}"),
        })
    });
    below.collect()
}

pub(super) fn walk() -> Walk {
    Walk {
        haves: vec!["aa".into()],
        commits: vec![QueuedCommit {
            oid: "bb".into(),
            time: -3,
            uninteresting: true,
        }],
        objects: vec!["ab".into()],
        trees: vec![PendingTree {
            tree: "cc".into(),
            against: vec!["dd".into()],
            from: 4,
        }],
    }
}

pub(super) fn deep() -> DeepWalk {
    DeepWalk {
        walk: walk(),
        deepen: Some(1),
        client_shallows: vec!["ee".into()],
        depths: vec![("ff".into(), 2)],
        frontier: vec![("ac".into(), 1)],
    }
}

/// Each with the reply that is read of it, none where it is bytes for git.
pub(super) fn queries() -> Vec<(Query, Option<Reply>)> {
    let repo = || "app".to_owned();
    let bounds = Bounds {
        max_object_size: 3,
        push_walk: 4,
        page_size: 7,
        tree_walk: 9,
    };
    let listed = || {
        vec![Listed {
            oid: "aa".into(),
            kind: ObjectKind::Commit,
        }]
    };
    let packed = StoredEntry::Packed {
        kind: ObjectKind::Tree,
        base: Some("aa".into()),
        entry_len: 2,
        from: 0,
        bytes: vec![0xff, 0],
    };
    vec![
        (
            Query::Repo { repo: repo() },
            Some(Reply::Repo {
                repo: RepoInfo {
                    repo: Repo {
                        hash: RepoHash::Sha256,
                        settings: Settings { allow_force: true },
                    },
                },
                bounds,
            }),
        ),
        (
            Query::Advertise {
                repo: repo(),
                service: Service::UploadPack,
            },
            None,
        ),
        (
            Query::Upload {
                repo: repo(),
                request: vec![1, 0xff],
            },
            None,
        ),
        (
            Query::History {
                repo: repo(),
                walk: walk(),
            },
            Some(Reply::Closure {
                listed: listed(),
                next: walk(),
            }),
        ),
        (
            Query::Shallow {
                repo: repo(),
                walk: deep(),
            },
            Some(Reply::Shallow {
                listed: listed(),
                next: deep(),
                shallow: vec!["aa".into()],
                unshallow: vec!["bb".into()],
            }),
        ),
        (Query::Bounds, Some(Reply::Bounds { bounds })),
        (
            Query::Entries {
                repo: repo(),
                oids: vec!["aa".into()],
                first_entry_from: 6,
            },
            Some(Reply::Entries {
                entries: vec![ObjectEntry {
                    oid: "aa".into(),
                    stored: packed,
                }],
            }),
        ),
        (
            Query::Boundaries {
                repo: repo(),
                oids: vec!["aa".into()],
            },
            Some(Reply::Boundaries {
                boundaries: vec!["aa".into()],
            }),
        ),
    ]
}

/// Each with what is read of its answer. `Stage` and `Push` are for a program from before `Receive`.
pub(super) fn ops() -> Vec<(Op, Option<Received>, Without)> {
    let repo = || "app".to_owned();
    let pack = || Blob::from(BlobId::Sha256([7; 32]));
    let received = Received {
        refs: vec![RefDecided {
            name: b"refs/heads/main".to_vec(),
            refused: Some("it is protected".into()),
        }],
        next: Some(700),
    };
    vec![
        (
            Op::Create {
                repo: repo(),
                hash: RepoHash::Sha1,
            },
            None,
            Without::Fails,
        ),
        (
            Op::Receive {
                repo: repo(),
                pack: Some(PackFrom {
                    pack: pack(),
                    from: 12,
                }),
                shallow: vec!["aa".into()],
                refs: vec![RefMove {
                    name: vec![b'r', 0xff],
                    old: Some("ab".into()),
                    new: Some("bb".into()),
                }],
            },
            Some(received),
            Without::Fails,
        ),
        (
            Op::Stage {
                repo: repo(),
                pack: pack(),
            },
            None,
            Without::GoesOn,
        ),
        (
            Op::Push {
                repo: repo(),
                request: vec![2],
                pack: Some(pack()),
            },
            None,
            Without::GoesOn,
        ),
    ]
}
