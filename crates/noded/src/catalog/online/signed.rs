//! A release channel's `release.signed.json`: the release's text, its signature by the key that
//! signs releases now, and the handovers that lead there from the key a build pins, each signed by
//! the key before it.
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;

pub const RELEASE_NS: &[u8] = b"ducktape:node-release";
pub const HANDOVER_NS: &[u8] = b"ducktape:release-key-handover";

#[derive(Deserialize)]
struct Signed {
    manifest: String,
    signature: String,
    #[serde(default)]
    handovers: Vec<Handover>,
}

#[derive(Deserialize)]
struct Handover {
    from: String,
    to: String,
    from_sequence: u64,
    signature: String,
}

impl Handover {
    fn taken_over_from(&self, last: &VerifyingKey) -> Result<VerifyingKey, String> {
        let to = key(&self.to)?;
        let sequence = self.from_sequence.to_be_bytes();
        let statement = [HANDOVER_NS, last.as_bytes(), to.as_bytes(), &sequence].concat();
        let invalid = |_| {
            format!(
                "the release key {} did not hand over to {}",
                self.from, self.to
            )
        };
        last.verify_strict(&statement, &signature(&self.signature)?)
            .map_err(invalid)?;
        Ok(to)
    }
}

pub fn opened(file: &[u8], pinned: &str) -> Result<String, String> {
    let signed: Signed = serde_json::from_slice(file).map_err(|error| error.to_string())?;
    let preimage = [RELEASE_NS, signed.manifest.as_bytes()].concat();
    let signature = signature(&signed.signature)?;
    let keys = walked(key(pinned)?, &signed.handovers)?;
    let theirs = keys
        .iter()
        .any(|key| key.verify_strict(&preimage, &signature).is_ok());
    if !theirs {
        return Err("the release key did not sign it".to_owned());
    }
    Ok(signed.manifest)
}

fn walked(pinned: VerifyingKey, handovers: &[Handover]) -> Result<Vec<VerifyingKey>, String> {
    let mut last = pinned;
    let mut keys = vec![pinned];
    let from_the_pinned = handovers
        .iter()
        .skip_while(|handover| key(&handover.from) != Ok(pinned));
    for handover in from_the_pinned {
        last = handover.taken_over_from(&last)?;
        keys.push(last);
    }
    Ok(keys)
}

fn key(text: &str) -> Result<VerifyingKey, String> {
    let mut public = [0; 32];
    hex::decode_to_slice(text, &mut public).map_err(|error| format!("release key: {error}"))?;
    VerifyingKey::from_bytes(&public).map_err(|error| format!("release key: {error}"))
}

fn signature(text: &str) -> Result<Signature, String> {
    let mut signature = [0; 64];
    hex::decode_to_slice(text, &mut signature).map_err(|error| format!("signature: {error}"))?;
    Ok(Signature::from_bytes(&signature))
}
