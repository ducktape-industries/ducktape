//! A light client of a ducktape network: it trusts one epoch's validators, takes a later block that
//! settles an earlier height, with its finalization and validator set, and checks the rows a node
//! proves under the roots that block settles, so a reader need not believe the node it asks.
pub use abi::role::crosspond::{CertificateKind, Header, StateProof};
use abi::{Entry, ProgramId, ProgramRoot};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Decode as _, Encode as _, ReadExt as _, varint::UInt};
use commonware_cryptography::sha256::Digest;
use commonware_cryptography::{Hasher as _, Sha256};
use commonware_storage::merkle::hasher::Standard;
use commonware_storage::merkle::{Bagging, Location, MAX_PROOF_DIGESTS_PER_ELEMENT, Proof, mmr};
use keyscheme::KeyScheme;

pub mod roots;

pub const ROUTE: &str = "/v1/prove";
pub const NETWORK: &str = "$network";
const SETTLED: &[u8] = b"\xffducktape:settled";
const FINALIZE: &[u8] = b"_FINALIZE";
const UPDATE: u8 = 0xD2;
const SIGNATURE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Trust {
    pub network: String,
    pub epoch_length: u64,
    pub epoch: u64,
    pub validators: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    pub epoch: u64,
    pub height: u64,
    pub block: u64,
    pub roots: Vec<ProgramRoot>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Prove {
    pub program: ProgramId,
    pub rows: Vec<Asked>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Asked {
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
    pub before: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Proved {
    pub header: Header,
    pub rows: Vec<Proven>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Proven {
    pub key: Vec<u8>,
    pub found: Found,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Found {
    Written { value: Vec<u8>, proof: StateProof },
    Absent,
    Before(u64),
    Unheld,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("this client trusts epoch {trusted}, and the header is for epoch {header}")]
    Earlier { trusted: u64, header: u64 },
    #[error(
        "{overlap} of the {trusted} validators trusted at epoch {epoch} signed, not more than a \
         third: trust a later epoch's validator set"
    )]
    Unlinked {
        epoch: u64,
        overlap: usize,
        trusted: usize,
    },
    #[error("{0}")]
    Forged(String),
}

fn forged(sentence: impl Into<String>) -> Refused {
    Refused::Forged(sentence.into())
}

impl Trust {
    pub fn accept(&self, header: &Header) -> Result<(Trust, Accepted), Refused> {
        match header.kind {
            CertificateKind::Ed25519SimplexFinalize => self.ed25519_simplex_finalize(header),
        }
    }

    fn ed25519_simplex_finalize(&self, header: &Header) -> Result<(Trust, Accepted), Refused> {
        let validators = seated(&header.validators)?;
        let finalized = Finalized::read(&header.certificate, validators.len())?;
        let epoch = finalized.epoch;
        if epoch < self.epoch {
            return Err(Refused::Earlier {
                trusted: self.epoch,
                header: epoch,
            });
        }
        if finalized.payload != sha256(&header.block) {
            return Err(forged(
                "the certificate finalizes another block than the header's",
            ));
        }
        let block = Block::read(&header.block)?;
        let first = epoch
            .checked_mul(self.epoch_length)
            .ok_or_else(|| forged(format!("epoch {epoch} opens past the last height")))?;
        let next = first.saturating_add(self.epoch_length);
        let inside = block.height >= first && block.height < next;
        if !inside {
            return Err(forged(format!(
                "the block is at height {}, outside epoch {epoch}, which runs from height {first} \
                 below {next}",
                block.height
            )));
        }
        let settled = block.settled()?;
        let floor = first.saturating_sub(1);
        let stamps = settled.height >= floor && settled.height < block.height;
        if !stamps {
            return Err(forged(format!(
                "the block settles height {}, not one from the close before epoch {epoch} up to \
                 the block",
                settled.height
            )));
        }
        if !roots::holds(&settled.root, &header.roots, &header.roots_proof) {
            return Err(forged("the roots are not the ones the block settles"));
        }
        let opened: Vec<ProgramRoot> = header
            .roots
            .iter()
            .map(|(_, program)| program.clone())
            .collect();
        let network = root_of(&opened, NETWORK)?;
        let key = format!("validators/{epoch}");
        let seated_here = holds(
            &network,
            &header.validators_proof,
            key.as_bytes(),
            &abi::encode(&header.validators),
        );
        if !seated_here {
            return Err(forged(format!(
                "the proof does not hold the validators of epoch {epoch} under the {NETWORK} root"
            )));
        }
        let quorum = validators.len() - (validators.len() - 1) / 3;
        if finalized.signers.len() < quorum {
            return Err(forged(format!(
                "{} of the {} validators of epoch {epoch} signed, short of a quorum of {quorum}",
                finalized.signers.len(),
                validators.len()
            )));
        }
        let namespace = [self.network.as_bytes(), FINALIZE].concat();
        for (index, signature) in finalized.signers.iter().zip(&finalized.signatures) {
            let signed = KeyScheme::Ed25519.verify(
                &validators[*index],
                &namespace,
                &finalized.proposal,
                signature,
            );
            if !signed {
                return Err(forged(format!(
                    "validator {index} of epoch {epoch} did not sign the certificate"
                )));
            }
        }
        let overlap = finalized
            .signers
            .iter()
            .filter(|index| self.validators.contains(&validators[**index]))
            .count();
        if overlap * 3 <= self.validators.len() {
            return Err(Refused::Unlinked {
                epoch: self.epoch,
                overlap,
                trusted: self.validators.len(),
            });
        }
        let trust = Trust {
            network: self.network.clone(),
            epoch_length: self.epoch_length,
            epoch,
            validators,
        };
        let accepted = Accepted {
            epoch,
            height: settled.height,
            block: block.height,
            roots: opened,
        };
        Ok((trust, accepted))
    }

    pub fn read(&self, program: &str, proved: &Proved) -> Result<(Trust, Accepted), Refused> {
        let (trust, accepted) = self.accept(&proved.header)?;
        accepted.verify(program, &proved.rows)?;
        Ok((trust, accepted))
    }
}

impl Accepted {
    pub fn root(&self, program: &str) -> Result<[u8; 32], Refused> {
        root_of(&self.roots, program)
    }

    pub fn verify(&self, program: &str, rows: &[Proven]) -> Result<(), Refused> {
        let root = self.root(program)?;
        for Proven { key, found } in rows {
            let Found::Written { value, proof } = found else {
                continue;
            };
            if !holds(&root, proof, key, value) {
                return Err(forged(format!(
                    "the proof does not hold the row {} of {program} at epoch {}",
                    hex(key),
                    self.epoch
                )));
            }
        }
        Ok(())
    }
}

pub fn update(key: &[u8], value: &[u8]) -> Option<Vec<u8>> {
    let leaf = abi::encode(&Entry {
        key: key.to_vec(),
        value: value.to_vec(),
    });
    let length = UInt(u32::try_from(leaf.len()).ok()?).encode();
    Some(
        [
            [UPDATE].as_slice(),
            Sha256::hash(&[key]).as_ref(),
            length.as_ref(),
            leaf.as_slice(),
        ]
        .concat(),
    )
}

pub fn holds(root: &[u8; 32], proven: &StateProof, key: &[u8], value: &[u8]) -> bool {
    let Some(operation) = update(key, value) else {
        return false;
    };
    let Ok(proof) = Proof::<mmr::Family, Digest>::decode_cfg(
        proven.proof.as_slice(),
        &MAX_PROOF_DIGESTS_PER_ELEMENT,
    ) else {
        return false;
    };
    let hasher = Standard::<Sha256>::new(Bagging::BackwardFold);
    proof.verify_range_inclusion(
        &hasher,
        &[operation],
        Location::new(proven.location),
        &Digest(*root),
    )
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::hash(&[bytes]).0
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn seated(validators: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, Refused> {
    let mut sorted = validators.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return Err(forged("a validator set holds at least one key"));
    }
    if sorted.len() != validators.len() {
        return Err(forged("the validator set names a key twice"));
    }
    Ok(sorted)
}

fn root_of(roots: &[ProgramRoot], program: &str) -> Result<[u8; 32], Refused> {
    roots
        .iter()
        .find(|opened| opened.program == program)
        .map(|opened| opened.root.0)
        .ok_or_else(|| forged(format!("the roots hold none for {program}")))
}

struct Finalized {
    epoch: u64,
    proposal: Vec<u8>,
    payload: [u8; 32],
    signers: Vec<usize>,
    signatures: Vec<[u8; SIGNATURE]>,
}

impl Finalized {
    fn read(bytes: &[u8], seats: usize) -> Result<Finalized, Refused> {
        let mut rest = bytes;
        let epoch = uint(&mut rest)?;
        uint(&mut rest)?;
        uint(&mut rest)?;
        let payload = array(&mut rest)?;
        let proposal = bytes[..bytes.len() - rest.len()].to_vec();
        let width = u64::from_be_bytes(array(&mut rest)?);
        if usize::try_from(width).ok() != Some(seats) {
            return Err(forged(format!(
                "the certificate counts {width} signer seats, and the epoch seats {seats}"
            )));
        }
        let bitmap = take(&mut rest, seats.div_ceil(8))?;
        let signers: Vec<usize> = (0..seats)
            .filter(|seat| bitmap[seat / 8] & (1 << (seat % 8)) != 0)
            .collect();
        let trailing = (seats..bitmap.len() * 8).any(|bit| bitmap[bit / 8] & (1 << (bit % 8)) != 0);
        if trailing {
            return Err(forged(
                "the certificate's signer bitmap sets a bit past its seats",
            ));
        }
        let count = uint(&mut rest)?;
        if usize::try_from(count).ok() != Some(signers.len()) {
            return Err(forged(format!(
                "the certificate carries {count} signatures for {} signers",
                signers.len()
            )));
        }
        let signatures = signers
            .iter()
            .map(|_| array(&mut rest))
            .collect::<Result<Vec<_>, Refused>>()?;
        if !rest.is_empty() {
            return Err(forged("the certificate runs on past its signatures"));
        }
        Ok(Finalized {
            epoch,
            proposal,
            payload,
            signers,
            signatures,
        })
    }
}

struct Block<'a> {
    height: u64,
    last: Option<&'a [u8]>,
}

struct Settled {
    height: u64,
    root: [u8; 32],
}

impl<'a> Block<'a> {
    fn read(bytes: &'a [u8]) -> Result<Block<'a>, Refused> {
        let mut rest = bytes;
        let height = uint(&mut rest)?;
        array::<32>(&mut rest)?;
        uint(&mut rest)?;
        let frames = uint(&mut rest)?;
        let mut last = None;
        for _ in 0..frames {
            let length = usize::try_from(uint(&mut rest)?)
                .map_err(|_| forged("a frame of the block is longer than this host holds"))?;
            last = Some(take(&mut rest, length)?);
        }
        if !rest.is_empty() {
            return Err(forged("the block runs on past its frames"));
        }
        Ok(Block { height, last })
    }

    fn settled(&self) -> Result<Settled, Refused> {
        let unsettled = || forged("the block's last frame is no Settled record");
        let record = self
            .last
            .and_then(|frame| frame.strip_prefix(SETTLED))
            .ok_or_else(unsettled)?;
        let (height, root) = record.split_first_chunk::<8>().ok_or_else(unsettled)?;
        let root = <[u8; 32]>::try_from(root).map_err(|_| unsettled())?;
        Ok(Settled {
            height: u64::from_le_bytes(*height),
            root,
        })
    }
}

fn uint(rest: &mut &[u8]) -> Result<u64, Refused> {
    UInt::<u64>::read(rest)
        .map(u64::from)
        .map_err(|error| forged(format!("the header does not decode: {error}")))
}

fn take<'a>(rest: &mut &'a [u8], length: usize) -> Result<&'a [u8], Refused> {
    let (head, tail) = rest
        .split_at_checked(length)
        .ok_or_else(|| forged("the header ends early"))?;
    *rest = tail;
    Ok(head)
}

fn array<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], Refused> {
    let head = take(rest, N)?;
    <[u8; N]>::try_from(head).map_err(|_| forged("the header ends early"))
}

#[cfg(test)]
mod tests;
