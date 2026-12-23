//! A run's end as its folder keeps it, in types of its own: a halo started since reads it and
//! tells it again, whatever the halo role's answer has grown by then.
use abi::BlobId;
use abi::role::halo::{KeptFile, KeptFiles, Output, RunOutcome};
use borsh::{BorshDeserialize, BorshSerialize};
use stored::Stored;

use super::ask::each;

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct KeptEnd {
    outcome: KeptOutcome,
    exit_code: Option<i32>,
    line: String,
    tail: String,
    files: Vec<PutFile>,
    outputs: Vec<PutBlob>,
    unpacked: Vec<String>,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum KeptOutcome {
    Passed,
    Failed,
    Errored,
    Cancelled,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct PutFile {
    path: String,
    size: u64,
    chunks: Vec<BlobId>,
    exec: bool,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct PutBlob {
    path: String,
    blob: BlobId,
    size: u64,
}

impl Stored for KeptEnd {
    const RECORD: &'static str = "the run's end kept in its folder";
}

impl From<KeptFiles> for KeptEnd {
    fn from(end: KeptFiles) -> KeptEnd {
        let KeptFiles {
            outcome,
            exit_code,
            line,
            tail,
            files,
            outputs,
            unpacked,
        } = end;
        KeptEnd {
            outcome: outcome.into(),
            exit_code,
            line,
            tail,
            files: each(files),
            outputs: each(outputs),
            unpacked,
        }
    }
}

impl From<KeptEnd> for KeptFiles {
    fn from(kept: KeptEnd) -> KeptFiles {
        KeptFiles {
            outcome: kept.outcome.into(),
            exit_code: kept.exit_code,
            line: kept.line,
            tail: kept.tail,
            files: each(kept.files),
            outputs: each(kept.outputs),
            unpacked: kept.unpacked,
        }
    }
}

impl From<RunOutcome> for KeptOutcome {
    fn from(outcome: RunOutcome) -> KeptOutcome {
        match outcome {
            RunOutcome::Passed => KeptOutcome::Passed,
            RunOutcome::Failed => KeptOutcome::Failed,
            RunOutcome::Errored => KeptOutcome::Errored,
            RunOutcome::Cancelled => KeptOutcome::Cancelled,
        }
    }
}

impl From<KeptOutcome> for RunOutcome {
    fn from(kept: KeptOutcome) -> RunOutcome {
        match kept {
            KeptOutcome::Passed => RunOutcome::Passed,
            KeptOutcome::Failed => RunOutcome::Failed,
            KeptOutcome::Errored => RunOutcome::Errored,
            KeptOutcome::Cancelled => RunOutcome::Cancelled,
        }
    }
}

impl From<KeptFile> for PutFile {
    fn from(file: KeptFile) -> PutFile {
        let KeptFile {
            path,
            size,
            chunks,
            exec,
        } = file;
        PutFile {
            path,
            size,
            chunks,
            exec,
        }
    }
}

impl From<PutFile> for KeptFile {
    fn from(kept: PutFile) -> KeptFile {
        KeptFile {
            path: kept.path,
            size: kept.size,
            chunks: kept.chunks,
            exec: kept.exec,
        }
    }
}

impl From<Output> for PutBlob {
    fn from(Output { path, blob, size }: Output) -> PutBlob {
        PutBlob { path, blob, size }
    }
}

impl From<PutBlob> for Output {
    fn from(PutBlob { path, blob, size }: PutBlob) -> Output {
        Output { path, blob, size }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placed::compute::run::{Found, end_recorded, found};

    fn end(outcome: RunOutcome) -> KeptFiles {
        KeptFiles {
            outcome,
            exit_code: Some(101),
            line: "exit code 101".into(),
            tail: "error".into(),
            files: vec![KeptFile {
                path: "log".into(),
                size: 3,
                chunks: vec![BlobId::Sha256([7; 32])],
                exec: true,
            }],
            outputs: vec![Output {
                path: "app.wasm".into(),
                blob: BlobId::Sha1([8; 20]),
                size: 5,
            }],
            unpacked: vec!["out".into()],
        }
    }

    fn end_in(folder: &std::path::Path) -> KeptFiles {
        let Ok(Found::Ended(end)) = found(folder) else {
            panic!("a halo started since finds the end");
        };
        end
    }

    #[test]
    fn each_end_an_earlier_release_kept_is_told_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut kept = hex::decode(include_str!("layout_1/ended.hex").trim()).unwrap();
        let outcomes = [
            RunOutcome::Passed,
            RunOutcome::Failed,
            RunOutcome::Errored,
            RunOutcome::Cancelled,
        ];
        for (first, outcome) in (0u8..).zip(outcomes) {
            kept[0] = first;
            std::fs::write(dir.path().join("ended"), &kept).unwrap();
            assert_eq!(end_in(dir.path()), end(outcome));
        }
    }

    #[test]
    fn a_recorded_end_is_found_whole() {
        let dir = tempfile::tempdir().unwrap();
        end_recorded(dir.path(), &end(RunOutcome::Failed)).unwrap();
        assert_eq!(end_in(dir.path()), end(RunOutcome::Failed));
    }
}
