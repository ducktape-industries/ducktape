//! A database its disk took back to an earlier block than the op logs of its programs reached. The
//! logs are cut back to its block, and the root each one had is kept beside the rows until the store
//! is at that block again, where it must have the same one.
use abi::{ProgramId, Root};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_runtime::Spawner;

use crate::commitment::Commitment;
use crate::storage::Change;
use crate::{Context, Cut, Error, Result, Storage, commitment_name};

const REACHED: &[u8] = b"\xffreached";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "the disk lost some of what the node wrote: the database is at block {at}, before the \
     {reached} the op logs of {} programs are at",
    .programs.len()
)]
pub struct Behind {
    pub at: u64,
    pub reached: u64,
    pub programs: Vec<Reached>,
}

/// The last block a program's op log took, and the root it had there.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Reached {
    pub program: ProgramId,
    pub height: u64,
    pub root: Root,
}

/// The roots the op logs of the store `store` had before they were cut back. A branch of its network
/// copies the row and has op logs of its own, under another name.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(crate) struct Witness {
    store: String,
    programs: Vec<Reached>,
}

impl stored::Stored for Witness {
    const RECORD: &'static str = "the row of the roots before the cut";
}

pub async fn cut_back<E>(context: &E, name: &str, storage: &Storage, behind: &Behind) -> Result<()>
where
    E: Context + Spawner,
{
    let mut witness = Witness::read(storage, name)?;
    witness.programs.extend(behind.programs.iter().cloned());
    let row = (REACHED.to_vec(), stored::encode(&witness));
    storage.write_rows(Change::puts(vec![row]))?;
    for Reached { program, .. } in &behind.programs {
        let context = context.child("behind").with_attribute("program", program);
        Commitment::cut_back(&context, &commitment_name(name, program), behind.at).await?;
    }
    Ok(())
}

impl Witness {
    pub(crate) fn read(storage: &Storage, name: &str) -> Result<Witness> {
        let none = Witness {
            store: name.to_owned(),
            programs: Vec::new(),
        };
        let Some(row) = storage.raw(REACHED)? else {
            return Ok(none);
        };
        let read: Witness =
            stored::decode(&row).map_err(|unread| Error::Corrupt(unread.to_string()))?;
        Ok(match read.store == name {
            true => read,
            false => none,
        })
    }

    pub(crate) fn holds(
        &mut self,
        storage: &Storage,
        at: u64,
        root: impl Fn(&ProgramId) -> Result<Option<Root>>,
    ) -> Result<()> {
        let Some(last) = self.programs.iter().map(|reached| reached.height).max() else {
            return Ok(());
        };
        for reached in self.programs.iter().filter(|reached| reached.height == at) {
            let same = root(&reached.program)? == Some(reached.root);
            if !same {
                return Err(Cut(format!(
                    "block {at} applied once more gives {} another root than it had there",
                    reached.program
                ))
                .into());
            }
        }
        if at >= last {
            storage.write_rows(Change::deletes(vec![REACHED.to_vec()]))?;
            self.programs.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_the_first_layout_wrote_is_read_and_is_what_this_release_writes() {
        let row = [
            &[1, 0, 0, 0][..],
            b"s",
            &[1, 0, 0, 0],
            &[4, 0, 0, 0],
            b"blog",
            &[9, 0, 0, 0, 0, 0, 0, 0],
            &[0x44; 32],
        ]
        .concat();
        let written = Witness {
            store: "s".into(),
            programs: vec![Reached {
                program: "blog".into(),
                height: 9,
                root: Root([0x44; 32]),
            }],
        };
        assert_eq!(stored::decode::<Witness>(&row), Ok(written.clone()));
        assert_eq!(stored::encode(&written), row);
    }
}
