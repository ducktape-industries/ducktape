//! What a failure of the store says of the disk under it, so that a state the disk lost is made
//! again rather than tried again. It is asked of the store's own error alone: the same failure from
//! anything else a node keeps says nothing of its state.
use commonware_storage::merkle;
use disk::{Damage, log_damage, table_damage};

use crate::Error;

pub fn damage(error: &Error) -> Damage {
    match error {
        Error::Storage(error) => table_damage(error),
        Error::Commitment(merkle::Error::DataCorrupted(_)) | Error::Cut(_) | Error::Behind(_) => {
            Damage::Found
        }
        Error::Commitment(error) => log_damage(error),
        Error::Unopened { source, .. } => log_damage(source),
        Error::Copied { source, .. } => damage(source),
        Error::Sync(_)
        | Error::Lost(_)
        | Error::Unindexed
        | Error::Corrupt(_)
        | Error::Index(_)
        | Error::SyncRange { .. }
        | Error::IncompleteSync { .. }
        | Error::RootMismatch { .. } => Damage::None,
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use commonware_runtime::Error as Runtime;
    use commonware_storage::{journal::Error as Journal, metadata};

    use super::*;

    #[test]
    fn a_database_that_fails_its_checks_or_lost_a_file_is_damaged() {
        let failed = fluent31::Error::Corruption("block crc mismatch".into());
        let gone = fluent31::Error::Io(io::ErrorKind::NotFound.into());
        let cut = fluent31::Error::Io(io::ErrorKind::UnexpectedEof.into());
        for error in [failed, gone, cut] {
            assert_eq!(damage(&Error::Storage(error)), Damage::Found);
        }
        let failed = Error::Storage(fluent31::Error::Background("wal sync failed".into()));
        assert_eq!(damage(&failed), Damage::None);
    }

    #[test]
    fn a_row_the_code_cannot_place_is_not_damage() {
        let unknown = Error::Corrupt("a write reached the unknown program p".into());
        assert_eq!(damage(&unknown), Damage::None);
        let index = Error::Index("a key's row ends inside a place".into());
        assert_eq!(damage(&index), Damage::None);
    }

    #[test]
    fn a_commitment_that_fails_its_checks_is_damaged() {
        let both = || metadata::Error::Corruption("both copies".into());
        let failed = [
            Error::from(Journal::Runtime(Runtime::InvalidChecksum)),
            Error::from(Journal::Metadata(both())),
            Error::from(merkle::Error::Metadata(both())),
            Error::from(merkle::Error::DataCorrupted("a node's digest")),
        ];
        for error in failed {
            assert_eq!(damage(&error), Damage::Found, "{error}");
        }
        let pruned = Error::from(Journal::ItemPruned(7));
        assert_eq!(damage(&pruned), Damage::None);
        let unread = Error::from(Journal::Runtime(Runtime::ReadFailed));
        assert_eq!(damage(&unread), Damage::Suspected);
    }
}
