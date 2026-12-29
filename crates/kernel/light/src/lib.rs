//! A light client of a ducktape network: it trusts one epoch's validators, takes a later block that
//! settles an earlier height, with its finalization and validator set, and checks the rows a node
//! proves under the roots that block settles, so no node makes up a write; which write is a row's
//! last, and that a row is absent, it takes on the node's word. Hashes and signatures are checked by
//! whoever runs it: a program asks its host, a process computes. It also makes a network's id from
//! what the network says it was founded with.
use abi::ProgramRoot;
#[cfg(feature = "local")]
use abi::chain::Tip;
use abi::protocol::Beginning;
pub use abi::prove::{CertificateKind, Header, NETWORK, StateProof};
use abi::prove::{SETTLED, validators_key};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, Encode as _, ReadExt as _, varint::UInt};
#[cfg(feature = "local")]
use commonware_cryptography::{Hasher as _, Sha256};
#[cfg(feature = "local")]
use keyscheme::KeyScheme;

pub use state_proof::roots;

#[cfg(feature = "local")]
mod walking;

#[cfg(feature = "local")]
pub use walking::{Walk, Walking};

const FINALIZE: &[u8] = b"_FINALIZE";
const SIGNATURE: usize = 64;
const GOES_BY: &[u8] = b"ducktape goes by";

/// What a set of validators goes by, at whatever epoch: whoever holds it knows the set once shown it.
/// It is cut to 16 bytes, for a person copies it in a link: another set of the same digest takes 2^128
/// tries to find.
pub type SetDigest = [u8; 16];

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Trust {
    pub network: String,
    pub epoch_length: u64,
    pub epoch: u64,
    pub validators: Vec<Vec<u8>>,
}

/// The round a validator set last showed itself at, the later one the greater.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, BorshSerialize, BorshDeserialize)]
pub struct Stood {
    pub epoch: u64,
    pub view: u64,
}

/// The two checks a header needs of where it is read.
pub trait Checks {
    fn sha256(&self, bytes: &[u8]) -> [u8; 32];
    fn ed25519(&self, key: &[u8], namespace: &[u8], message: &[u8], signature: &[u8]) -> bool;
}

/// A process that computes them itself.
#[cfg(feature = "local")]
pub struct Local;

#[cfg(feature = "local")]
impl Checks for Local {
    fn sha256(&self, bytes: &[u8]) -> [u8; 32] {
        Sha256::hash(&[bytes]).0
    }

    fn ed25519(&self, key: &[u8], namespace: &[u8], message: &[u8], signature: &[u8]) -> bool {
        KeyScheme::Ed25519.verify(key, namespace, message, signature)
    }
}

/// The digest of a network's genesis block. A network founded before its genesis said what it began
/// with has no `beginning`.
pub fn genesis(
    checks: &impl Checks,
    network: &[u8],
    time: u64,
    beginning: Option<&Beginning>,
) -> [u8; 32] {
    let frame = beginning.map(|beginning| beginning.frame(|facts| checks.sha256(facts)));
    let mut block = UInt(0u64).encode().to_vec();
    block.extend(checks.sha256(network));
    block.extend(UInt(time).encode());
    block.extend(UInt(u32::from(frame.is_some())).encode());
    if let Some(frame) = frame {
        block.extend(UInt(frame.len() as u32).encode());
        block.extend(frame);
    }
    checks.sha256(&block)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    pub epoch: u64,
    pub height: u64,
    pub block: u64,
    pub time: u64,
    pub settled: [u8; 32],
    pub roots: Vec<ProgramRoot>,
}

/// A trust as far as a node's proofs led it on, and the newest height they settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Followed {
    pub trust: Trust,
    pub close: Option<Accepted>,
}

pub use abi::prove::{Asked, Found, Prove, Proved, Proven};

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
    #[cfg(feature = "local")]
    pub fn set(&self) -> SetDigest {
        self.set_by(&Local)
    }

    pub fn set_by(&self, checks: &impl Checks) -> SetDigest {
        let mut validators = self.validators.clone();
        validators.sort();
        let named = abi::encode(&(&self.network, self.epoch_length, validators));
        let digest = checks.sha256(&[GOES_BY, &named].concat());
        let (set, _) = digest.split_at(size_of::<SetDigest>());
        set.try_into()
            .expect("a digest is longer than what is cut from it")
    }

    #[cfg(feature = "local")]
    pub fn accept(&self, header: &Header) -> Result<(Trust, Accepted), Refused> {
        self.accept_by(&Local, header)
    }

    pub fn accept_by(
        &self,
        checks: &impl Checks,
        header: &Header,
    ) -> Result<(Trust, Accepted), Refused> {
        match header.kind {
            CertificateKind::Ed25519SimplexFinalize => {
                self.ed25519_simplex_finalize(checks, header)
            }
        }
    }

    pub fn links(
        &self,
        kind: CertificateKind,
        certificate: &[u8],
        validators: &[Vec<u8>],
    ) -> Result<bool, Refused> {
        match kind {
            CertificateKind::Ed25519SimplexFinalize => {
                let validators = seated(validators)?;
                let finalized = Finalized::read(certificate, validators.len())?;
                Ok(self.carried(&validators, &finalized.signers).is_ok())
            }
        }
    }

    /// Until which round these validators stood, by a certificate of theirs alone. It says nothing of
    /// the block it finalizes.
    pub fn stood(
        &self,
        checks: &impl Checks,
        kind: CertificateKind,
        certificate: &[u8],
    ) -> Result<Stood, Refused> {
        match kind {
            CertificateKind::Ed25519SimplexFinalize => {
                let validators = seated(&self.validators)?;
                let finalized = Finalized::read(certificate, validators.len())?;
                if finalized.epoch < self.epoch {
                    return Err(Refused::Earlier {
                        trusted: self.epoch,
                        header: finalized.epoch,
                    });
                }
                self.finalized_by(checks, &validators, &finalized)?;
                Ok(Stood {
                    epoch: finalized.epoch,
                    view: finalized.view,
                })
            }
        }
    }

    fn finalized_by(
        &self,
        checks: &impl Checks,
        validators: &[Vec<u8>],
        finalized: &Finalized,
    ) -> Result<(), Refused> {
        let epoch = finalized.epoch;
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
            let signed = checks.ed25519(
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
        Ok(())
    }

    fn carried(&self, validators: &[Vec<u8>], signers: &[usize]) -> Result<(), Refused> {
        let overlap = signers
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
        Ok(())
    }

    fn ed25519_simplex_finalize(
        &self,
        checks: &impl Checks,
        header: &Header,
    ) -> Result<(Trust, Accepted), Refused> {
        let validators = seated(&header.validators)?;
        let finalized = Finalized::read(&header.certificate, validators.len())?;
        let epoch = finalized.epoch;
        if epoch < self.epoch {
            return Err(Refused::Earlier {
                trusted: self.epoch,
                header: epoch,
            });
        }
        if finalized.payload != checks.sha256(&header.block) {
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
        let seated_here = state_proof::holds(
            &network,
            header.validators_proof.location,
            &header.validators_proof.proof,
            &validators_key(epoch),
            &abi::encode(&header.validators),
        );
        if !seated_here {
            return Err(forged(format!(
                "the proof does not hold the validators of epoch {epoch} under the {NETWORK} root"
            )));
        }
        self.finalized_by(checks, &validators, &finalized)?;
        self.carried(&validators, &finalized.signers)?;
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
            time: block.time,
            settled: settled.root,
            roots: opened,
        };
        Ok((trust, accepted))
    }

    #[cfg(feature = "local")]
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
            if !state_proof::holds(&root, proof.location, &proof.proof, key, value) {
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn seated(validators: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, Refused> {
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

/// The block `header` is of, as a frame signed over it names it.
#[cfg(feature = "local")]
pub fn tip(header: &Header) -> Result<Tip, Refused> {
    Ok(Tip {
        height: Block::read(&header.block)?.height,
        id: Local.sha256(&header.block),
    })
}

pub fn settled_height(header: &Header) -> Result<u64, Refused> {
    Ok(Block::read(&header.block)?.settled()?.height)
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
    view: u64,
    proposal: Vec<u8>,
    payload: [u8; 32],
    signers: Vec<usize>,
    signatures: Vec<[u8; SIGNATURE]>,
}

impl Finalized {
    fn read(bytes: &[u8], seats: usize) -> Result<Finalized, Refused> {
        let mut rest = bytes;
        let epoch = uint(&mut rest)?;
        let view = uint(&mut rest)?;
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
            view,
            proposal,
            payload,
            signers,
            signatures,
        })
    }
}

struct Block<'a> {
    height: u64,
    time: u64,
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
        let time = uint(&mut rest)?;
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
        Ok(Block { height, time, last })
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
    let whole = *rest;
    let mut left = Copying(whole);
    let value = UInt::<u64>::read(&mut left)
        .map_err(|error| forged(format!("the header does not decode: {error}")))?;
    *rest = left.0;
    Ok(value.into())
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
