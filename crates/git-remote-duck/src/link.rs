// Putting this machine's git key on an account: a push, and a clone of a network that answers its own accounts alone,
// asks for it by itself and waits while its person types the code it shows on a device of theirs; or on an agent, by a
// key request its manager pastes. All it says while it waits goes to stderr, since stdout is git's own.

use abi::kernel::identity::{Admission, CONSENT_NAMESPACE, Consent};
use device_code::{Code, Network as _};
use ducklink::ChainId;
use identity_client::Identity;

use crate::keys;
use crate::node::Node;

const NO_END: u64 = u64::MAX;

fn a_person_reads_this() -> bool {
    use std::io::IsTerminal as _;
    let told = std::env::var("GIT_TERMINAL_PROMPT");
    told.map_or(true, |told| prompts(&told)) && std::io::stderr().is_terminal()
}

fn prompts(told: &str) -> bool {
    !["", "0", "false", "no", "off"].contains(&told.to_ascii_lowercase().as_str())
}

pub async fn signing(chain: &ChainId, then: &str, again: &str) -> Result<Node, String> {
    if crate::workspace::acts_on(chain)? {
        return Node::through_workspace(chain).await;
    }
    let kept = match keys::open(chain)? {
        Some(key) => Some(Node::of(chain, key).await?),
        None => None,
    };
    let account = match &kept {
        Some(node) => account_of(node).await?,
        None => None,
    };
    if let (Some(node), Some(_)) = (&kept, account) {
        return Ok(node.clone());
    }
    if !a_person_reads_this() {
        return Err(unread(chain, again));
    }
    let node = match kept {
        Some(node) => node,
        None => Node::of(chain, keys::open_or_make(chain, None)?).await?,
    };
    join(&node, chain, then).await?;
    Ok(node)
}

fn unread(chain: &ChainId, again: &str) -> String {
    format!(
        "git on this computer is on no account of {} yet, and no terminal shows the code that connects it: run {again} once in a terminal. A bot's key goes on with `git duck login --agent <number> <node-url>`",
        chain.label
    )
}

pub async fn join(node: &Node, chain: &ChainId, then: &str) -> Result<(), String> {
    let identity = identity(node).await?;
    let key = device_code::fingerprint(&node.key());
    let shows = |code: &Code| asks(&chain.label, code, &key, then);
    let on = identity_client::join(&identity, &label(), "duck: ", shows).await?;
    eprintln!(
        "duck: approved, git on this computer now acts as {} (account {})",
        on.name, on.account
    );
    eprintln!(
        "duck: if that is not you, take the key off again: git duck logout --remove {}",
        chain.authority()
    );
    Ok(())
}

fn asks(network: &str, code: &Code, key: &str, then: &str) -> String {
    format!(
        "duck: git on this computer is on no account of {network} yet\n\
         duck: type this code on a device that is on your account\n\n    \
         {code}\n\n\
         duck: in the Ducktape app, \"Add a device\u{2026}\" in the account menu takes it; in a terminal, `ducktape device add {code}`\n\
         duck: it shows this key before you approve it: {key}\n\
         duck: waiting, {then}"
    )
}

async fn identity(node: &Node) -> Result<Identity, String> {
    node.identity().await.map_err(|failure| failure.to_string())
}

pub async fn account_of(node: &Node) -> Result<Option<u64>, String> {
    let account = identity(node).await?.account_of(&node.key()).await;
    account.map_err(|fault| fault.to_string())
}

pub async fn take_off(node: &Node, account: u64) -> Result<(), String> {
    let removed = identity(node).await?.remove_key(account, &node.key()).await;
    removed.map_err(|fault| format!("identity kept the key on account {account}: {fault}"))
}

pub fn label() -> String {
    identity_client::label("git")
}

pub async fn agent_request(node: &Node, agent: u64, label: &str) -> Result<String, String> {
    let identity = identity(node).await?;
    let generation = identity.generation(&node.key()).await;
    let generation = generation.map_err(|fault| fault.to_string())?;
    let consent = own_consent(node.network(), node.signer(), generation, agent);
    let add = identity.add_key_encoded(label, &consent);
    Ok(hex::encode(add.map_err(|refusal| refusal.to_string())?))
}

pub async fn await_account(node: &Node, account: u64) -> Result<(), String> {
    let on = identity(node).await?.once_on_an_account().await;
    match on.map_err(|fault| fault.to_string())? {
        on if on == account => Ok(()),
        other => Err(format!("the key went onto account {other}, not {account}")),
    }
}

/// `key`'s consent to itself joining `account`, for the manager who adds it there.
fn own_consent(
    network: &str,
    key: &dyn keyscheme::Signer,
    generation: u64,
    account: u64,
) -> Consent {
    let public = key.public_key();
    let admission = Admission {
        network: network.as_bytes().to_vec(),
        scheme: key.scheme().scheme(),
        key: public.clone(),
        generation,
        account,
        expires_at: NO_END,
    };
    Consent {
        key: public,
        account,
        expires_at: NO_END,
        proof: key.sign(CONSENT_NAMESPACE, &admission.preimage()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: u64 = 40;

    #[test]
    fn a_script_that_turns_gits_prompts_off_is_not_waited_on() {
        for told in ["0", "false", "No", "off", ""] {
            assert!(!prompts(told), "{told:?}");
        }
        assert!(prompts("1"));
    }

    #[test]
    fn a_key_requests_proof_covers_what_it_asks_and_has_no_end() {
        use commonware_cryptography::{Signer as _, ed25519};
        let key = ed25519::PrivateKey::from_seed(3);
        let admission = Admission {
            network: b"loopback".to_vec(),
            scheme: abi::Scheme::Ed25519,
            key: key.public_key().as_ref().to_vec(),
            generation: 5,
            account: AGENT,
            expires_at: NO_END,
        };
        let proof = key.sign(CONSENT_NAMESPACE, &admission.preimage());
        let consent = Consent {
            key: admission.key.clone(),
            account: AGENT,
            expires_at: NO_END,
            proof: proof.as_ref().to_vec(),
        };
        assert_eq!(own_consent("loopback", &key, 5, AGENT), consent);
    }
}
