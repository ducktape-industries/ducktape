//! What a commitment asks of another to copy it, in the bytes peers exchange: the target it ends
//! at, a run of operations with their proof, and the nodes that stand for what lies before the
//! target's start.
use std::num::NonZeroU64;
use std::sync::Arc;

use bytes::BufMut;
use commonware_codec::{
    Buf, Encode as _, EncodeSize, Error as CodecError, Read, ReadExt as _, ReadRangeExt as _, Write,
};
use commonware_cryptography::sha256::Digest;
use commonware_storage::merkle::{self, MAX_PINNED_NODES, MAX_PROOF_DIGESTS_PER_ELEMENT};
use commonware_utils::range::NonEmptyRange;
use state_proof::tree::Tree;

use crate::{Family, Location, Op};

pub type Proof = merkle::Proof<Family, Digest>;

const OPERATIONS: u8 = 0;
const BOUNDARY: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncTarget {
    pub root: Digest,
    pub range: NonEmptyRange<Location>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncRequest {
    Operations {
        size: Location,
        start: Location,
        max_ops: NonZeroU64,
    },
    Boundary {
        size: Location,
        start: Location,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncResponse {
    Operations {
        proof: Proof,
        operations: Vec<Op>,
    },
    Boundary {
        proof: Proof,
        op: Op,
        pinned_nodes: Vec<Digest>,
    },
}

pub trait Source: Send + Sync {
    type Error: std::error::Error + Send + 'static;

    fn serve(
        &self,
        request: SyncRequest,
    ) -> impl Future<Output = Result<SyncResponse, Self::Error>> + Send;
}

impl<S: Source> Source for Arc<S> {
    type Error = S::Error;

    async fn serve(&self, request: SyncRequest) -> Result<SyncResponse, S::Error> {
        self.as_ref().serve(request).await
    }
}

impl SyncTarget {
    pub(crate) fn proves(&self, start: Location, proof: &Proof, operations: &[Op]) -> bool {
        let encoded = operations.iter().map(Op::encode);
        proof.leaves == self.range.end()
            && proof.verify_range_inclusion(&Tree::new(), start, encoded, &self.root)
    }

    pub(crate) fn pins(&self, proof: &Proof, op: &Op, pinned: &[Digest]) -> bool {
        let start = self.range.start();
        proof.leaves == self.range.end()
            && proof.verify_range_inclusion_with_pinned_nodes(
                &Tree::new(),
                start,
                [op.encode()],
                pinned,
                &self.root,
            )
    }
}

impl SyncRequest {
    pub fn size(&self) -> Location {
        match self {
            SyncRequest::Operations { size, .. } | SyncRequest::Boundary { size, .. } => *size,
        }
    }

    pub fn start(&self) -> Location {
        match self {
            SyncRequest::Operations { start, .. } | SyncRequest::Boundary { start, .. } => *start,
        }
    }

    pub fn max_ops(&self) -> NonZeroU64 {
        match self {
            SyncRequest::Operations { max_ops, .. } => *max_ops,
            SyncRequest::Boundary { .. } => NonZeroU64::MIN,
        }
    }
}

impl Write for SyncTarget {
    fn write(&self, buf: &mut impl BufMut) {
        self.root.write(buf);
        self.range.write(buf);
    }
}

impl EncodeSize for SyncTarget {
    fn encode_size(&self) -> usize {
        self.root.encode_size() + self.range.encode_size()
    }
}

impl Read for SyncTarget {
    type Cfg = ();

    fn read_cfg(buf: &mut impl Buf, _: &()) -> Result<SyncTarget, CodecError> {
        Ok(SyncTarget {
            root: Digest::read(buf)?,
            range: NonEmptyRange::read(buf)?,
        })
    }
}

impl Write for SyncRequest {
    fn write(&self, buf: &mut impl BufMut) {
        match self {
            SyncRequest::Operations {
                size,
                start,
                max_ops,
            } => {
                OPERATIONS.write(buf);
                size.write(buf);
                start.write(buf);
                max_ops.write(buf);
            }
            SyncRequest::Boundary { size, start } => {
                BOUNDARY.write(buf);
                size.write(buf);
                start.write(buf);
            }
        }
    }
}

impl EncodeSize for SyncRequest {
    fn encode_size(&self) -> usize {
        let most = match self {
            SyncRequest::Operations { max_ops, .. } => max_ops.encode_size(),
            SyncRequest::Boundary { .. } => 0,
        };
        OPERATIONS.encode_size() + self.size().encode_size() + self.start().encode_size() + most
    }
}

impl Read for SyncRequest {
    type Cfg = ();

    fn read_cfg(buf: &mut impl Buf, _: &()) -> Result<SyncRequest, CodecError> {
        let request = match u8::read(buf)? {
            OPERATIONS => SyncRequest::Operations {
                size: Location::read(buf)?,
                start: Location::read(buf)?,
                max_ops: NonZeroU64::read(buf)?,
            },
            BOUNDARY => SyncRequest::Boundary {
                size: Location::read(buf)?,
                start: Location::read(buf)?,
            },
            tag => return Err(CodecError::InvalidEnum(tag)),
        };
        if request.start() >= request.size() {
            return Err(CodecError::Invalid("SyncRequest", "start >= size"));
        }
        Ok(request)
    }
}

impl Write for SyncResponse {
    fn write(&self, buf: &mut impl BufMut) {
        match self {
            SyncResponse::Operations { proof, operations } => {
                OPERATIONS.write(buf);
                proof.write(buf);
                operations.write(buf);
            }
            SyncResponse::Boundary {
                proof,
                op,
                pinned_nodes,
            } => {
                BOUNDARY.write(buf);
                proof.write(buf);
                op.write(buf);
                pinned_nodes.write(buf);
            }
        }
    }
}

impl EncodeSize for SyncResponse {
    fn encode_size(&self) -> usize {
        let body = match self {
            SyncResponse::Operations { proof, operations } => {
                proof.encode_size() + operations.encode_size()
            }
            SyncResponse::Boundary {
                proof,
                op,
                pinned_nodes,
            } => proof.encode_size() + op.encode_size() + pinned_nodes.encode_size(),
        };
        OPERATIONS.encode_size() + body
    }
}

impl Read for SyncResponse {
    type Cfg = usize;

    fn read_cfg(buf: &mut impl Buf, max_ops: &usize) -> Result<SyncResponse, CodecError> {
        match u8::read(buf)? {
            OPERATIONS => {
                let digests = max_ops.saturating_mul(MAX_PROOF_DIGESTS_PER_ELEMENT);
                Ok(SyncResponse::Operations {
                    proof: Proof::read_cfg(buf, &digests)?,
                    operations: Vec::read_range(buf, ..=*max_ops)?,
                })
            }
            BOUNDARY => Ok(SyncResponse::Boundary {
                proof: Proof::read_cfg(buf, &MAX_PROOF_DIGESTS_PER_ELEMENT)?,
                op: Op::read(buf)?,
                pinned_nodes: Vec::read_range(buf, ..=MAX_PINNED_NODES)?,
            }),
            tag => Err(CodecError::InvalidEnum(tag)),
        }
    }
}
