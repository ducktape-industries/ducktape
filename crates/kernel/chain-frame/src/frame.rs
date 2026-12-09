use std::sync::Arc;

use abi::chain::{BORSH_LENGTH, Submission, Tip};
use abi::{Refusal, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use bytes::Bytes;
use commonware_cryptography::{Signer as _, ed25519};
use keyscheme::KeyScheme;

pub const NAMESPACE: &[u8] = b"ducktape:frame";
pub const QUERY_NAMESPACE: &[u8] = b"ducktape:query";
pub const FORWARD_NAMESPACE: &[u8] = b"ducktape:forward";
pub const HOLD_NAMESPACE: &[u8] = b"ducktape:blobs-hold";
pub const EGRESS_READ_NAMESPACE: &[u8] = b"ducktape:egress-read";
pub const READ_NAMESPACE: &[u8] = b"ducktape:read";
pub const NODE_NAMESPACES: [&[u8]; 6] = [
    NAMESPACE,
    QUERY_NAMESPACE,
    FORWARD_NAMESPACE,
    HOLD_NAMESPACE,
    EGRESS_READ_NAMESPACE,
    READ_NAMESPACE,
];

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Body {
    pub scheme: KeyScheme,
    pub signer: Vec<u8>,
    pub network: Vec<u8>,
    pub anchor: Tip,
    pub salt: Option<u64>,
    pub target: String,
    pub payload: Vec<u8>,
    pub client: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Frame {
    pub body: Body,
    pub proof: Vec<u8>,
}

impl Body {
    pub fn preimage(&self) -> Vec<u8> {
        abi::encode(self)
    }

    pub fn submission(&self) -> Submission {
        Submission {
            signer: self.signer.clone(),
            anchor: self.anchor,
            salt: self.salt,
            target: self.target.clone(),
            payload: self.payload.clone(),
            client: self.client.clone(),
        }
    }

    pub fn into_submission(self) -> Submission {
        Submission {
            signer: self.signer,
            anchor: self.anchor,
            salt: self.salt,
            target: self.target,
            payload: self.payload,
            client: self.client,
        }
    }
}

impl Frame {
    pub fn sign(
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        Frame::signed(NAMESPACE, None, key, network, anchor, salt, target, payload)
    }

    pub fn sign_as(
        client: &str,
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        let client = Some(client);
        Frame::signed(
            NAMESPACE, client, key, network, anchor, salt, target, payload,
        )
    }

    pub fn sign_query(
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        Frame::signed(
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

    pub fn sign_query_as(
        client: &str,
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        let client = Some(client);
        Frame::signed(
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

    pub fn sign_forward(
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        Frame::signed(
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

    pub fn sign_egress_read(
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        service: &str,
        payload: Vec<u8>,
    ) -> Frame {
        Frame::signed(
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

    pub fn sign_read(key: &ed25519::PrivateKey, network: &[u8], anchor: Tip) -> Frame {
        Frame::signed(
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

    pub fn sign_in(
        namespace: &[u8],
        key: &ed25519::PrivateKey,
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
        Some(Frame::signed(
            namespace, None, key, network, anchor, salt, target, payload,
        ))
    }

    pub fn sign_hold(
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        payload: Vec<u8>,
    ) -> Frame {
        Frame::signed(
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

    #[allow(clippy::too_many_arguments)]
    fn signed(
        namespace: &[u8],
        client: Option<&str>,
        key: &ed25519::PrivateKey,
        network: &[u8],
        anchor: Tip,
        salt: Option<u64>,
        target: &str,
        payload: Vec<u8>,
    ) -> Frame {
        let body = Body {
            scheme: KeyScheme::Ed25519,
            signer: key.public_key().as_ref().to_vec(),
            network: network.to_vec(),
            anchor,
            salt,
            target: target.to_owned(),
            payload,
            client: client.map(str::to_owned),
        };
        let proof = key.sign(namespace, &body.preimage()).as_ref().to_vec();
        Frame { body, proof }
    }

    pub fn encode(&self) -> Vec<u8> {
        abi::encode(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Frame, Refusal> {
        abi::decode(bytes)
    }

    pub fn verify(&self, network: &[u8]) -> Result<Submission, Refusal> {
        self.verified(NAMESPACE, network)
    }

    pub fn verify_query(&self, network: &[u8]) -> Result<Submission, Refusal> {
        self.verified(QUERY_NAMESPACE, network)
    }

    pub fn verify_forward(&self, network: &[u8]) -> Result<Submission, Refusal> {
        self.verified(FORWARD_NAMESPACE, network)
    }

    pub fn verify_hold(&self, network: &[u8]) -> Result<Submission, Refusal> {
        self.verified(HOLD_NAMESPACE, network)
    }

    pub fn verify_egress_read(&self, network: &[u8]) -> Result<Submission, Refusal> {
        self.verified(EGRESS_READ_NAMESPACE, network)
    }

    pub fn verify_read(&self, network: &[u8]) -> Result<Submission, Refusal> {
        self.verified(READ_NAMESPACE, network)
    }

    fn verified(&self, namespace: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
        self.proven(namespace, network, &self.body.preimage())?;
        Ok(self.body.submission())
    }

    fn proven(&self, namespace: &[u8], network: &[u8], preimage: &[u8]) -> Result<(), Refusal> {
        let on_this_network = self.body.network == network;
        if !on_this_network {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                "the frame names another network",
            ));
        }
        let bound = self
            .body
            .scheme
            .verify(&self.body.signer, namespace, preimage, &self.proof);
        if !bound {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                "the proof does not bind the frame to its signer",
            ));
        }
        Ok(())
    }
}

fn verified_bytes(bytes: &[u8], namespace: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    let frame = Frame::decode(bytes)?;
    let signed_body_length = bytes.len() - BORSH_LENGTH - frame.proof.len();
    frame.proven(namespace, network, &bytes[..signed_body_length])?;
    Ok(frame.body.into_submission())
}

pub fn verify(bytes: &[u8], network: &[u8]) -> Result<Submission, Refusal> {
    verified_bytes(bytes, NAMESPACE, network)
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
    submission: Submission,
}

impl Checked {
    pub fn frame(&self) -> &[u8] {
        &self.0.frame
    }

    pub fn shared(&self) -> Bytes {
        self.0.frame.clone()
    }

    pub fn network(&self) -> &[u8] {
        &self.0.network
    }

    pub fn submission(&self) -> &Submission {
        &self.0.submission
    }
}

pub(crate) fn check(frame: Bytes, network: &[u8]) -> Result<Checked, Refusal> {
    let submission = verify(&frame, network)?;
    let verdict = Verdict {
        frame,
        network: network.to_vec(),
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
        submission,
    };
    Ok(Checked(Arc::new(verdict)))
}

#[cfg(test)]
mod tests;
