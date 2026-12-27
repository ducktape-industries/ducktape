use std::collections::BTreeMap;
use std::io;

use abi::{ProgramId, Refusal};
use borsh::{BorshDeserialize, BorshSerialize};
use chain_frame::finalized::Anchor;
use commonware_codec::{DecodeExt as _, Encode as _};
use host::Tip;
use state::SyncTarget;

const MOST_ANY_BUILD_UNPACKS: usize = 32 << 20;

/// What an asker reads a program's sync answer in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Plain,
    Zstd,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Request {
    Head,
    Sync {
        program: ProgramId,
        request: Vec<u8>,
    },
    /// The joiner holding `hold` has synced `program`, so the hold lets go of it.
    Release {
        hold: u64,
        program: ProgramId,
    },
    Rules {
        at: u64,
    },
}

#[derive(Clone, Debug, PartialEq, BorshSerialize, BorshDeserialize)]
pub enum Response {
    Head(Head),
    Sync(Vec<u8>),
    Refused(Refusal),
    /// A release was taken; one naming no live hold changes nothing.
    Released,
    Rules {
        hash: [u8; 32],
        bytes: Vec<u8>,
        next: Option<u64>,
    },
    /// The bytes `Sync` holds as one zstd frame, for an asker that said it reads one.
    SyncZstd(Vec<u8>),
}

impl Response {
    pub fn in_form(self, form: Form) -> io::Result<Response> {
        match (self, form) {
            (Response::Sync(plain), Form::Zstd) => packed(plain),
            (answer, _) => Ok(answer),
        }
    }
}

fn packed(plain: Vec<u8>) -> io::Result<Response> {
    if plain.len() > MOST_ANY_BUILD_UNPACKS {
        return Ok(Response::Sync(plain));
    }
    let frame = zstd::bulk::compress(&plain, zstd::DEFAULT_COMPRESSION_LEVEL)?;
    Ok(Response::SyncZstd(frame))
}

pub(crate) fn unpacked(frame: &[u8]) -> io::Result<Vec<u8>> {
    zstd::bulk::decompress(frame, MOST_ANY_BUILD_UNPACKS)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub tip: Tip,
    pub anchor: Anchor,
    pub targets: BTreeMap<ProgramId, SyncTarget>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub tip: Tip,
    pub targets: BTreeMap<ProgramId, SyncTarget>,
}

impl Head {
    pub fn manifest(&self) -> Manifest {
        Manifest {
            tip: self.tip,
            targets: self.targets.clone(),
        }
    }
}

impl BorshSerialize for Head {
    fn serialize<W: io::Write>(&self, writer: &mut W) -> io::Result<()> {
        write_tip(&self.tip, writer)?;
        self.anchor.serialize(writer)?;
        write_targets(&self.targets, writer)
    }
}

impl BorshDeserialize for Head {
    fn deserialize_reader<R: io::Read>(reader: &mut R) -> io::Result<Head> {
        let tip = read_tip(reader)?;
        let anchor = Anchor::deserialize_reader(reader)?;
        let targets = read_targets(reader)?;
        Ok(Head {
            tip,
            anchor,
            targets,
        })
    }
}

impl BorshSerialize for Manifest {
    fn serialize<W: io::Write>(&self, writer: &mut W) -> io::Result<()> {
        write_tip(&self.tip, writer)?;
        write_targets(&self.targets, writer)
    }
}

impl BorshDeserialize for Manifest {
    fn deserialize_reader<R: io::Read>(reader: &mut R) -> io::Result<Manifest> {
        let tip = read_tip(reader)?;
        let targets = read_targets(reader)?;
        Ok(Manifest { tip, targets })
    }
}

fn write_tip<W: io::Write>(tip: &Tip, writer: &mut W) -> io::Result<()> {
    tip.height.serialize(writer)?;
    tip.id.serialize(writer)
}

fn read_tip<R: io::Read>(reader: &mut R) -> io::Result<Tip> {
    let height = u64::deserialize_reader(reader)?;
    let id = <[u8; 32]>::deserialize_reader(reader)?;
    Ok(Tip { height, id })
}

fn write_targets<W: io::Write>(
    targets: &BTreeMap<ProgramId, SyncTarget>,
    writer: &mut W,
) -> io::Result<()> {
    let targets: Vec<(&ProgramId, Vec<u8>)> = targets
        .iter()
        .map(|(program, target)| (program, target.encode().to_vec()))
        .collect();
    targets.serialize(writer)
}

fn read_targets<R: io::Read>(reader: &mut R) -> io::Result<BTreeMap<ProgramId, SyncTarget>> {
    Vec::<(ProgramId, Vec<u8>)>::deserialize_reader(reader)?
        .into_iter()
        .map(|(program, target)| Ok((program, SyncTarget::decode(target).map_err(invalid)?)))
        .collect()
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHAT_EVERY_BUILD_HOLDS_TO: usize = 32 << 20;

    #[test]
    fn an_answer_is_packed_only_for_an_asker_that_reads_it_and_up_to_what_any_joiner_unpacks() {
        let most = vec![7; WHAT_EVERY_BUILD_HOLDS_TO];
        let plain = Response::Sync(most.clone());
        assert_eq!(plain.clone().in_form(Form::Plain).unwrap(), plain);
        let Response::SyncZstd(frame) = plain.in_form(Form::Zstd).unwrap() else {
            panic!("the longest answer any build unpacks is packed");
        };
        assert!(frame.len() < most.len());
        assert!(unpacked(&frame).unwrap() == most);

        let longer = Response::Sync(vec![7; WHAT_EVERY_BUILD_HOLDS_TO + 1]);
        assert!(longer.clone().in_form(Form::Zstd).unwrap() == longer);
        assert_eq!(
            Response::Released.in_form(Form::Zstd).unwrap(),
            Response::Released
        );
    }

    #[test]
    fn a_frame_that_unpacks_to_more_than_any_source_packs_is_refused() {
        let longer = vec![7; WHAT_EVERY_BUILD_HOLDS_TO + 1];
        let frame = zstd::bulk::compress(&longer, zstd::DEFAULT_COMPRESSION_LEVEL).unwrap();
        assert!(unpacked(&frame).is_err());
        assert!(unpacked(b"no frame").is_err());
    }
}
