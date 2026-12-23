//! A run's ask as its folder keeps it, in types of its own: a halo started while the run goes on
//! reads it and takes the run up, whatever the halo role's steps have grown by then.
use abi::BlobId;
use abi::role::halo::{Content, Keep, KeptAs, Line, LineUse, Place, Step, Steps};
use borsh::{BorshDeserialize, BorshSerialize};
use stored::Stored;

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct KeptAsk {
    name: String,
    read: Vec<String>,
    toolchains: Vec<(String, String)>,
    connect: Option<Vec<u16>>,
    lines: Vec<KeptLine>,
    places: Vec<KeptPlace>,
    steps: Vec<KeptStep>,
    keep: Vec<KeptFolder>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptLine {
    name: String,
    at: String,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptPlace {
    path: String,
    content: KeptContent,
    exec: bool,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum KeptContent {
    Blob(BlobId),
    Chunks(Vec<BlobId>),
    Bytes(Vec<u8>),
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptStep {
    argv: Vec<String>,
    env: Vec<(String, String)>,
    workdir: Option<String>,
    toolchain: Option<String>,
    lines: Vec<KeptUse>,
    lend: Vec<String>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptUse {
    line: u32,
    writes: bool,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptFolder {
    folder: String,
    kept: KeptHow,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum KeptHow {
    Files,
    Blobs { kind: String },
}

impl Stored for KeptAsk {
    const RECORD: &'static str = "the run's ask kept in its folder";
}

pub(super) fn each<A, B: From<A>>(items: Vec<A>) -> Vec<B> {
    items.into_iter().map(B::from).collect()
}

impl From<Steps> for KeptAsk {
    fn from(asked: Steps) -> KeptAsk {
        let Steps {
            name,
            read,
            toolchains,
            connect,
            lines,
            places,
            steps,
            keep,
        } = asked;
        KeptAsk {
            name,
            read,
            toolchains,
            connect,
            lines: each(lines),
            places: each(places),
            steps: each(steps),
            keep: each(keep),
        }
    }
}

impl From<KeptAsk> for Steps {
    fn from(kept: KeptAsk) -> Steps {
        Steps {
            name: kept.name,
            read: kept.read,
            toolchains: kept.toolchains,
            connect: kept.connect,
            lines: each(kept.lines),
            places: each(kept.places),
            steps: each(kept.steps),
            keep: each(kept.keep),
        }
    }
}

impl From<Line> for KeptLine {
    fn from(Line { name, at }: Line) -> KeptLine {
        KeptLine { name, at }
    }
}

impl From<KeptLine> for Line {
    fn from(KeptLine { name, at }: KeptLine) -> Line {
        Line { name, at }
    }
}

impl From<Place> for KeptPlace {
    fn from(place: Place) -> KeptPlace {
        let Place {
            path,
            content,
            exec,
        } = place;
        let content = match content {
            Content::Blob(id) => KeptContent::Blob(id),
            Content::Chunks(ids) => KeptContent::Chunks(ids),
            Content::Bytes(bytes) => KeptContent::Bytes(bytes),
        };
        KeptPlace {
            path,
            content,
            exec,
        }
    }
}

impl From<KeptPlace> for Place {
    fn from(kept: KeptPlace) -> Place {
        let content = match kept.content {
            KeptContent::Blob(id) => Content::Blob(id),
            KeptContent::Chunks(ids) => Content::Chunks(ids),
            KeptContent::Bytes(bytes) => Content::Bytes(bytes),
        };
        Place {
            path: kept.path,
            content,
            exec: kept.exec,
        }
    }
}

impl From<Step> for KeptStep {
    fn from(step: Step) -> KeptStep {
        let Step {
            argv,
            env,
            workdir,
            toolchain,
            lines,
            lend,
        } = step;
        KeptStep {
            argv,
            env,
            workdir,
            toolchain,
            lines: each(lines),
            lend,
        }
    }
}

impl From<KeptStep> for Step {
    fn from(kept: KeptStep) -> Step {
        Step {
            argv: kept.argv,
            env: kept.env,
            workdir: kept.workdir,
            toolchain: kept.toolchain,
            lines: each(kept.lines),
            lend: kept.lend,
        }
    }
}

impl From<LineUse> for KeptUse {
    fn from(LineUse { line, writes }: LineUse) -> KeptUse {
        KeptUse { line, writes }
    }
}

impl From<KeptUse> for LineUse {
    fn from(KeptUse { line, writes }: KeptUse) -> LineUse {
        LineUse { line, writes }
    }
}

impl From<Keep> for KeptFolder {
    fn from(Keep { folder, kept }: Keep) -> KeptFolder {
        let kept = match kept {
            KeptAs::Files => KeptHow::Files,
            KeptAs::Blobs { kind } => KeptHow::Blobs { kind },
        };
        KeptFolder { folder, kept }
    }
}

impl From<KeptFolder> for Keep {
    fn from(KeptFolder { folder, kept }: KeptFolder) -> Keep {
        let kept = match kept {
            KeptHow::Files => KeptAs::Files,
            KeptHow::Blobs { kind } => KeptAs::Blobs { kind },
        };
        Keep { folder, kept }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placed::compute::run::{Found, found, recorded};

    fn steps() -> Steps {
        Steps {
            name: "run-7".into(),
            read: vec!["/usr".into()],
            toolchains: vec![("rust".into(), "/tools/rust".into())],
            connect: Some(vec![4873]),
            lines: vec![Line {
                name: "core".into(),
                at: "target".into(),
            }],
            places: vec![
                Place {
                    path: "one".into(),
                    content: Content::Blob(BlobId::Sha256([7; 32])),
                    exec: false,
                },
                Place {
                    path: "two".into(),
                    content: Content::Chunks(vec![BlobId::Sha1([8; 20])]),
                    exec: true,
                },
                Place {
                    path: "three".into(),
                    content: Content::Bytes(b"hi".to_vec()),
                    exec: false,
                },
            ],
            steps: vec![Step {
                argv: vec!["cargo".into(), "test".into()],
                env: vec![("KEY".into(), "value".into())],
                workdir: Some("core".into()),
                toolchain: None,
                lines: vec![LineUse {
                    line: 0,
                    writes: true,
                }],
                lend: vec!["git".into()],
            }],
            keep: vec![
                Keep {
                    folder: "out".into(),
                    kept: KeptAs::Files,
                },
                Keep {
                    folder: "bin".into(),
                    kept: KeptAs::Blobs {
                        kind: "program".into(),
                    },
                },
            ],
        }
    }

    fn asked_in(folder: &std::path::Path) -> Steps {
        let Ok(Found::Running { steps, .. }) = found(folder) else {
            panic!("a halo started since finds the run going on");
        };
        steps
    }

    #[test]
    fn a_run_an_earlier_release_started_is_found_with_its_whole_ask() {
        let dir = tempfile::tempdir().unwrap();
        let kept = hex::decode(include_str!("layout_1/asked.hex").trim()).unwrap();
        std::fs::write(dir.path().join("asked"), kept).unwrap();
        assert_eq!(asked_in(dir.path()), steps());
    }

    #[test]
    fn a_recorded_ask_is_found_whole() {
        let dir = tempfile::tempdir().unwrap();
        recorded(dir.path(), &steps(), &[]).unwrap();
        assert_eq!(asked_in(dir.path()), steps());
    }
}
