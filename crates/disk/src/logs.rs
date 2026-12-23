//! What the commonware stores' errors say of the disk: the state's commitments and the marshal's
//! archives, whose own error does not name its journal's as its source. An error that only reads
//! past what a store holds says nothing of it: a mistake in the code reads so on every node at once.
use std::error::Error as Failed;

use commonware_runtime::Error as Runtime;
use commonware_storage::{archive, freezer, journal, metadata, ordinal};

use crate::{Damage, refused};

pub fn log_damage(error: &(dyn Failed + 'static)) -> Damage {
    let found = causes(error).any(failed_its_checks);
    let suspected = causes(error).any(gave_nothing_back);
    match (found, suspected) {
        (true, _) => Damage::Found,
        (false, true) => Damage::Suspected,
        (false, false) => Damage::None,
    }
}

fn causes<'a>(
    error: &'a (dyn Failed + 'static),
) -> impl Iterator<Item = &'a (dyn Failed + 'static)> {
    std::iter::successors(Some(error), |error| under(*error))
}

fn under<'a>(error: &'a (dyn Failed + 'static)) -> Option<&'a (dyn Failed + 'static)> {
    match error.downcast_ref() {
        Some(archive::Error::Journal(error)) => Some(error),
        _ => error.source(),
    }
}

fn gave_nothing_back(error: &(dyn Failed + 'static)) -> bool {
    matches!(error.downcast_ref(), Some(Runtime::ReadFailed))
}

fn failed_its_checks(error: &(dyn Failed + 'static)) -> bool {
    let journal = matches!(
        error.downcast_ref(),
        Some(
            journal::Error::Corruption(_)
                | journal::Error::ChecksumMismatch(..)
                | journal::Error::OffsetDataMismatch { .. }
        )
    );
    let metadata = matches!(error.downcast_ref(), Some(metadata::Error::Corruption(_)));
    let freezer = matches!(
        error.downcast_ref(),
        Some(freezer::Error::CheckpointMismatch)
    );
    let ordinal = matches!(
        error.downcast_ref(),
        Some(ordinal::Error::InvalidRecord(_) | ordinal::Error::MissingRecord(_))
    );
    let page = match error.downcast_ref() {
        Some(Runtime::InvalidChecksum) => true,
        Some(Runtime::BlobCorrupt(_, _, header)) => !of_another_release(header),
        Some(Runtime::Io(error) | Runtime::BlobOpenFailed(_, _, error)) => refused(error),
        _ => false,
    };
    [journal, metadata, freezer, ordinal, page].contains(&true)
}

fn of_another_release(header: &str) -> bool {
    let layouts = [
        "invalid magic: found [67, 87, 73,",
        "unsupported layout version",
    ];
    layouts.iter().any(|layout| header.starts_with(layout))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::{fs, io};

    use commonware_runtime::{Blob as _, Runner as _, Storage as _, WriteOptions, tokio};

    use super::*;
    use crate::REFUSED;

    #[test]
    fn a_page_an_entry_or_a_record_that_fails_its_checks_is_damage() {
        let journaled = |error: journal::Error| log_damage(&archive::Error::from(error));
        let header = Runtime::BlobCorrupt("log".into(), "00".into(), "invalid magic".into());
        let both = metadata::Error::Corruption("both copies".into());
        let found = [
            journaled(journal::Error::Runtime(Runtime::InvalidChecksum)),
            journaled(journal::Error::Runtime(header)),
            journaled(journal::Error::ChecksumMismatch(1, 2)),
            journaled(journal::Error::Corruption("torn".into())),
            journaled(journal::Error::Metadata(both)),
            log_damage(&archive::Error::from(freezer::Error::CheckpointMismatch)),
            log_damage(&archive::Error::from(ordinal::Error::MissingRecord(7))),
        ];
        assert_eq!(found, [Damage::Found; 7]);
    }

    fn reheaded(header: &[u8]) -> Damage {
        let dir = tempfile::tempdir().unwrap();
        let config = tokio::Config::new().with_storage_directory(dir.path());
        tokio::Runner::new(config).start(|context| async move {
            let (blob, _) = context.open("rows", b"kept").await.unwrap();
            blob.write_at(0, vec![7; 64], WriteOptions::SYNC)
                .await
                .unwrap();
            drop(blob);
            let file = dir.path().join("rows").join(abi::hex(b"kept"));
            let mut kept = fs::read(&file).unwrap();
            kept[..header.len()].copy_from_slice(header);
            fs::write(&file, kept).unwrap();
            let opened = context.open("rows", b"kept").await;
            opened.map_or_else(|error| log_damage(&error), |_| Damage::None)
        })
    }

    #[test]
    fn a_header_the_disk_lost_is_damage_and_one_another_release_writes_is_not() {
        assert_eq!(
            reheaded(b"CWIK\x00\x01\xff\xff\xff\xff\xff\xff"),
            Damage::Found
        );
        assert_eq!(reheaded(&[0; 4]), Damage::Found);
        assert_eq!(reheaded(b"CWIZ"), Damage::None);
    }

    #[test]
    fn an_entry_that_reads_whole_and_does_not_decode_says_nothing_of_the_disk() {
        let undecodable = metadata::Error::Undecodable(commonware_codec::Error::EndOfBuffer);
        assert_eq!(log_damage(&undecodable), Damage::None);
    }

    #[test]
    fn a_read_past_what_a_store_holds_says_nothing_of_the_disk() {
        let past = [
            journal::Error::ItemPruned(7),
            journal::Error::Runtime(Runtime::Closed),
            journal::Error::Runtime(Runtime::BlobInsufficientLength),
        ];
        for error in past {
            assert_eq!(log_damage(&error), Damage::None);
        }
    }

    #[test]
    fn a_read_the_disk_refuses_is_damage_and_a_write_a_full_disk_refuses_is_not() {
        let logged = |errno| {
            let error = io::Error::from_raw_os_error(errno);
            log_damage(&journal::Error::Runtime(Runtime::Io(Arc::new(error))))
        };
        let full = 28;
        assert_eq!(logged(REFUSED), Damage::Found);
        assert_eq!(logged(full), Damage::None);
    }

    #[test]
    fn a_read_that_gave_nothing_back_is_only_suspected() {
        let unread = || journal::Error::Runtime(Runtime::ReadFailed);
        assert_eq!(log_damage(&unread()), Damage::Suspected);
        let archived = archive::Error::from(unread());
        assert_eq!(log_damage(&archived), Damage::Suspected);
    }
}
