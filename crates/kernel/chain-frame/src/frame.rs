use std::sync::Arc;

use abi::chain::{BORSH_LENGTH, Submission, SubmissionId, Tip};
use abi::{Refusal, reason};
use bytes::Bytes;
use keyscheme::{KeyScheme, Signer};

pub use abi::chain::{
    Body, EGRESS_READ_NAMESPACE, FORWARD_NAMESPACE, FRAME_NAMESPACE, Frame, HOLD_NAMESPACE,
    QUERY_NAMESPACE, READ_NAMESPACE,
};

const NODE_NAMESPACES: [&[u8]; 6] = [
    FRAME_NAMESPACE,
    QUERY_NAMESPACE,
    FORWARD_NAMESPACE,
    HOLD_NAMESPACE,
    EGRESS_READ_NAMESPACE,
    READ_NAMESPACE,
];

pub trait Signing: Sized {
    fn sign(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Self;

    fn sign_as(
        client: &str,
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Self;

    fn sign_query(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Self;

    fn sign_query_as(
        client: &str,
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Self;

    fn sign_forward(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Self;

    fn sign_egress_read(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        service: &str,
        payload: Vec<u8>,
    ) -> Self;

    fn sign_read(key: &dyn Signer, network: &[u8], anchor: Tip) -> Self;

    fn sign_in(
        namespace: &[u8],
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Option<Self>;

    fn sign_hold(key: &dyn Signer, network: &[u8], anchor: Tip, payload: Vec<u8>) -> Self;
}

impl Signing for Frame {
    fn sign(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        signed(
            FRAME_NAMESPACE,
            None,
            key,
            network,
            anchor,
            salt,
            target,
            payload,
        )
    }

    fn sign_as(
        client: &str,
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        let client = Some(client);
        signed(
            FRAME_NAMESPACE,
            client,
            key,
            network,
            anchor,
            salt,
            target,
            payload,
        )
    }

    fn sign_query(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        signed(
            QUERY_NAMESPACE,
            None,
            key,
            network,
            anchor,
            None,
            target,
            payload,
        )
    }

    fn sign_query_as(
        client: &str,
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        let client = Some(client);
        signed(
            QUERY_NAMESPACE,
            client,
            key,
            network,
            anchor,
            None,
            target,
            payload,
        )
    }

    fn sign_forward(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        signed(
            FORWARD_NAMESPACE,
            None,
            key,
            network,
            anchor,
            None,
            target,
            payload,
        )
    }

    fn sign_egress_read(
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        service: &str,
        payload: Vec<u8>,
    ) -> Frame {
        signed(
            EGRESS_READ_NAMESPACE,
            None,
            key,
            network,
            anchor,
            None,
            service,
            payload,
        )
    }

    fn sign_read(key: &dyn Signer, network: &[u8], anchor: Tip) -> Frame {
        signed(
            READ_NAMESPACE,
            None,
            key,
            network,
            anchor,
            None,
            "",
            Vec::new(),
        )
    }

    fn sign_in(
        namespace: &[u8],
        key: &dyn Signer,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Option<Frame> {
        let read_by_the_node = NODE_NAMESPACES.contains(&namespace);
        if read_by_the_node {
            return None;
        }
        Some(signed(
            namespace, None, key, network, anchor, salt, target, payload,
        ))
    }

    fn sign_hold(key: &dyn Signer, network: &[u8], anchor: Tip, payload: Vec<u8>) -> Frame {
        signed(
            HOLD_NAMESPACE,
            None,
            key,
            network,
            anchor,
            None,
            "",
            payload,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn signed(
    namespace: &[u8],
    client: Option<&str>,
    key: &dyn Signer,
    network: &[u8],
    anchor: Tip,
    salt: Option<u64>,
    target: &str,
    payload: Vec<u8>,
) -> Frame {
    let body = Body {
        scheme: key.scheme().scheme(),
        signer: key.public_key(),
        network: network.to_vec(),
        anchor,
        salt,
        target: target.to_owned(),
        payload,
        client: client.map(str::to_owned),
    };
    let proof = key.sign(namespace, &body.preimage());
    Frame { body, proof }
}

fn proven(frame: &Frame, namespace: &[u8], network: &[u8], preimage: &[u8]) -> Result<(), Refusal> {
    let on_this_network = frame.body.network == network;
    if !on_this_network {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "the frame names another network",
        ));
    }
    let bound = KeyScheme::from_scheme(frame.body.scheme)
        .is_some_and(|scheme| scheme.verify(&frame.body.signer, namespace, preimage, &frame.proof));
    if !bound {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "the proof does not bind the frame to its signer",
        ));
    }
    Ok(())
}

fn verified_bytes(bytes: &[u8], namespace: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    proven_bytes(Frame::decode(bytes)?, bytes, namespace, network)
}

fn proven_bytes(
    frame: Frame,
    bytes: &[u8],
    namespace: &[u8],
    network: &[u8],
) -> Result<Submission, Refusal> {
    let signed_body_length = bytes.len() - BORSH_LENGTH - frame.proof.len();
    proven(&frame, namespace, network, &bytes[..signed_body_length])?;
    Ok(frame.body.into_submission())
}

pub fn verify(bytes: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    verified_bytes(bytes, FRAME_NAMESPACE, network)
}

pub fn verify_at(bytes: &[u8], network: &[u8], version: u64) -> Result<Submission, Refusal> {
    let frame = Frame::decode(bytes)?;
    begun(frame.body.scheme, version)?;
    proven_bytes(frame, bytes, FRAME_NAMESPACE, network)
}

fn begun(scheme: abi::Scheme, version: u64) -> Result<(), Refusal> {
    let began = scheme.began();
    if began > version {
        return Err(Refusal::new(
            reason::UNSUPPORTED,
            format!(
                "the frame is signed with {scheme:?}, which begins at protocol {began}; this network runs protocol {version}"
            ),
        ));
    }
    Ok(())
}

pub fn verify_read(bytes: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    verified_bytes(bytes, READ_NAMESPACE, network)
}

pub fn verify_query(bytes: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    verified_bytes(bytes, QUERY_NAMESPACE, network)
}

pub fn verify_forward(bytes: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    verified_bytes(bytes, FORWARD_NAMESPACE, network)
}

pub fn verify_hold(bytes: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    verified_bytes(bytes, HOLD_NAMESPACE, network)
}

pub fn verify_egress_read(bytes: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    verified_bytes(bytes, EGRESS_READ_NAMESPACE, network)
}

#[derive(Clone, Debug)]
pub struct Checked(Arc<Verdict>);

#[derive(Debug)]
struct Verdict {
    frame: Bytes,
    network: Vec<u8>,
    scheme: abi::Scheme,
    id: SubmissionId,
    submission: Submission,
}

impl Checked {
    pub fn began(&self) -> u64 {
        self.0.scheme.began()
    }

    pub fn begun(&self, version: u64) -> Result<(), Refusal> {
        begun(self.0.scheme, version)
    }

    pub fn frame(&self) -> &[u8] {
        &self.0.frame
    }

    pub fn shared(&self) -> Bytes {
        self.0.frame.clone()
    }

    pub fn network(&self) -> &[u8] {
        &self.0.network
    }

    /// What its submission is known by, hashed once, as the frame was checked: the hash reads all of a
    /// frame, so whoever holds one asks here.
    pub fn id(&self) -> SubmissionId {
        self.0.id
    }

    pub fn submission(&self) -> &Submission {
        &self.0.submission
    }
}

pub(crate) fn check(frame: Bytes, network: &[u8]) -> Result<Checked, Refusal> {
    let read = Frame::decode(&frame)?;
    let scheme = read.body.scheme;
    let submission = proven_bytes(read, &frame, FRAME_NAMESPACE, network)?;
    let verdict = Verdict {
        frame,
        network: network.to_vec(),
        scheme,
        id: submission.id(),
        submission,
    };
    Ok(Checked(Arc::new(verdict)))
}

pub(crate) fn unproven(body: Body, network: &[u8]) -> Result<Checked, Refusal> {
    let on_this_network = body.network == network;
    if !on_this_network {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "the frame names another network",
        ));
    }
    let submission = body.submission();
    let scheme = body.scheme;
    let frame = Bytes::from(
        Frame {
            body,
            proof: Vec::new(),
        }
        .encode(),
    );
    let verdict = Verdict {
        frame,
        network: network.to_vec(),
        scheme,
        id: submission.id(),
        submission,
    };
    Ok(Checked(Arc::new(verdict)))
}

#[cfg(test)]
mod tests;
