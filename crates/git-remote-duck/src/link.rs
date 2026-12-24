// Putting this machine's git key on an account: by a code a device already on it takes, or on an
// agent by a key request its manager pastes.

use abi::kernel::identity::{Admission, CONSENT_NAMESPACE, Consent};
use abi::reason;
use device_code::{Asker, Code, NewKey};
use futures::stream::LocalBoxStream;
use futures::{Stream, StreamExt as _};
use keyscheme::KeyScheme;
use node_client::wire::Change;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::Failure;
use crate::node::Node;

const NO_END: u64 = u64::MAX;

#[derive(Deserialize)]
struct Asked {
    request: u64,
    place: u64,
}

#[derive(Deserialize)]
struct Asking {
    request: u64,
    answered: u32,
    takes: u32,
}

#[derive(Deserialize)]
struct AskingAnswer {
    hello: String,
    sealed: String,
}

#[derive(Deserialize)]
struct Profile {
    name: String,
}

/// This machine's request to join an account, as it stands on the network.
pub struct Request<'a> {
    node: &'a Node,
    asker: Asker,
    request: u64,
    code: Code,
    changes: LocalBoxStream<'static, node_client::Result<Change>>,
}

/// What to do next about a request, by what stands at its place.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Read,
    Wait,
    Full,
    Gone,
}

fn next(standing: Option<&Asking>, request: u64, read: u32) -> Next {
    let ours = standing.filter(|asking| asking.request == request);
    let Some(asking) = ours else {
        return Next::Gone;
    };
    match (read < asking.answered, read < asking.takes) {
        (true, _) => Next::Read,
        (false, true) => Next::Wait,
        (false, false) => Next::Full,
    }
}

impl<'a> Request<'a> {
    pub async fn make(node: &'a Node) -> Result<Request<'a>, String> {
        let changes = node.changes(node.identity()).await;
        let changes = changes.map_err(|error| crate::with_causes(&error))?;
        let scheme = node.signer().scheme();
        let asker = Asker::new(NewKey {
            network: node.network().as_bytes().to_vec(),
            scheme: scheme.scheme(),
            key: node.key(),
        });
        let (_, asked): (u64, Asked) = node
            .returned(node.identity(), &ask_to_join(scheme, &asker.hello()))
            .await
            .map_err(unasked)?;
        let code = asker.code(asked.place).ok_or_else(|| {
            format!(
                "identity answered the place {}, which no code of 8 letters names",
                asked.place
            )
        })?;
        Ok(Request {
            node,
            asker,
            request: asked.request,
            code,
            changes: changes.boxed_local(),
        })
    }

    pub fn code(&self) -> &Code {
        &self.code
    }

    pub fn number(&self) -> u64 {
        self.request
    }

    pub async fn join(mut self, label: &str) -> Result<u64, String> {
        let mut read = 0;
        loop {
            let place = asking(self.code.place());
            let standing: Option<Asking> = said(self.node, &place, "asking").await?;
            match next(standing.as_ref(), self.request, read) {
                Next::Read => {
                    if let Some(account) = self.joined_by(read, label).await? {
                        return Ok(account);
                    }
                    read += 1;
                }
                Next::Wait => {
                    heard(self.changes.next().await)?;
                }
                Next::Full => {
                    return Err(
                        "others tried this code as often as it takes answers: log in again for a new one"
                            .into(),
                    );
                }
                Next::Gone => {
                    let held = account_of(self.node, self.node.key()).await?;
                    return held.ok_or_else(|| {
                        "a later request took this code's place: log in again for a new one".into()
                    });
                }
            }
        }
    }

    async fn joined_by(&self, nth: u32, label: &str) -> Result<Option<u64>, String> {
        let Some(consent) = self.opened(nth).await? else {
            println!(
                "The code typed on the other device does not match. Check it and type it there again."
            );
            return Ok(None);
        };
        let add = add_key(label, self.node.signer().scheme(), &consent);
        match self.node.land(self.node.identity(), &add).await {
            Ok(_) => Ok(Some(consent.account)),
            Err(Failure::Refused(refusal)) => {
                println!(
                    "Account {} did not take the key: {}. Approve it on the other device again.",
                    consent.account, refusal.sentence
                );
                Ok(None)
            }
            Err(failure) => Err(failure.to_string()),
        }
    }

    async fn opened(&self, nth: u32) -> Result<Option<Consent>, String> {
        let one = asking_answer(self.request, nth);
        let told: Result<Value, Failure> = self.node.told(self.node.identity(), &one).await;
        match told {
            Ok(told) => Ok(read_answer(&self.asker, self.request, &told)),
            Err(Failure::Refused(_)) => Ok(None),
            Err(failure) => Err(failure.to_string()),
        }
    }
}

fn read_answer(asker: &Asker, request: u64, told: &Value) -> Option<Consent> {
    let answer = AskingAnswer::deserialize(&told["asking_answers"][0]).ok()?;
    let hello = hex::decode(answer.hello).ok()?;
    let sealed = hex::decode(answer.sealed).ok()?;
    asker.open(request, &hello, &sealed)
}

fn unasked(failure: Failure) -> String {
    match failure {
        Failure::Refused(refusal) if refusal.reason == reason::INVALID_INPUT => format!(
            "this network's identity takes no device by a code yet, so the network has to update first ({})",
            refusal.sentence
        ),
        failure => format!("identity took no request to join: {failure}"),
    }
}

pub async fn stop_asking(node: &Node, request: u64) {
    let ended = node.land(node.identity(), &stop_asking_of(request)).await;
    if let Err(Failure::Host(error)) = ended {
        eprintln!("git duck: the code still stands, and nothing here answers to it: {error}");
    }
}

async fn said<R>(node: &Node, query: &Value, reply: &str) -> Result<R, String>
where
    R: DeserializeOwned,
{
    let mut told: Value = node
        .told(node.identity(), query)
        .await
        .map_err(|failure| failure.to_string())?;
    match told.get_mut(reply) {
        Some(said) => serde_json::from_value(said.take())
            .map_err(|error| format!("identity's {reply}: {error}")),
        None => Err(format!("identity answered {told}")),
    }
}

pub async fn account_of(node: &Node, key: Vec<u8>) -> Result<Option<u64>, String> {
    said(node, &of_key(&key), "number").await
}

pub async fn called(node: &Node, account: u64) -> String {
    let profile: Result<Option<Profile>, String> =
        said(node, &profile_of(account), "profile").await;
    match profile {
        Ok(Some(profile)) => format!("{account} ({})", profile.name),
        _ => account.to_string(),
    }
}

pub fn label() -> String {
    let host = std::process::Command::new("hostname")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|host| !host.is_empty());
    match host {
        Some(host) => format!("git ({host})"),
        None => "git".into(),
    }
}

pub async fn agent_request(node: &Node, agent: u64, label: &str) -> Result<String, String> {
    let generation: u64 = said(node, &generation_of(&node.key()), "generation").await?;
    let add = key_request(node.network(), node.signer(), generation, agent, label);
    let add = node
        .encoded(node.identity(), &add)
        .await
        .map_err(|failure| failure.to_string())?;
    Ok(hex::encode(add))
}

fn key_request(
    network: &str,
    key: &dyn keyscheme::Signer,
    generation: u64,
    agent: u64,
    label: &str,
) -> Value {
    let (scheme, public) = (key.scheme(), key.public_key());
    let admission = Admission {
        network: network.as_bytes().to_vec(),
        scheme: scheme.scheme(),
        key: public.clone(),
        generation,
        account: agent,
        expires_at: NO_END,
    };
    let proof = key.sign(CONSENT_NAMESPACE, &admission.preimage());
    let consent = Consent {
        key: public,
        account: agent,
        expires_at: NO_END,
        proof,
    };
    add_key(label, scheme, &consent)
}

fn of_key(key: &[u8]) -> Value {
    json!({ "of_key": { "key": abi::hex(key) } })
}

fn generation_of(key: &[u8]) -> Value {
    json!({ "generation": { "key": abi::hex(key) } })
}

fn profile_of(account: u64) -> Value {
    json!({ "profile": { "number": account } })
}

fn asking(place: u64) -> Value {
    json!({ "asking": { "place": place } })
}

fn asking_answer(request: u64, nth: u32) -> Value {
    json!({ "asking_answers": { "request": request, "from": nth, "limit": 1 } })
}

fn ask_to_join(scheme: KeyScheme, hello: &[u8]) -> Value {
    json!({ "ask_to_join": { "scheme": scheme, "hello": abi::hex(hello) } })
}

fn stop_asking_of(request: u64) -> Value {
    json!({ "stop_asking": { "request": request } })
}

pub fn remove_key(account: u64, key: &[u8]) -> Value {
    json!({ "remove_key": { "account": account, "key": abi::hex(key) } })
}

fn add_key(label: &str, scheme: KeyScheme, consent: &Consent) -> Value {
    json!({ "add_key": {
        "scheme": scheme,
        "label": label,
        "consent": {
            "key": abi::hex(&consent.key),
            "account": consent.account,
            "expires_at": consent.expires_at,
            "proof": abi::hex(&consent.proof),
        },
    }})
}

pub async fn await_account(node: &Node, account: u64) -> Result<(), String> {
    let changes = node.changes(node.identity()).await;
    let changes = changes.map_err(|error| crate::with_causes(&error))?;
    joined(|| account_of(node, node.key()), changes, account).await
}

async fn joined<Held>(
    holder: impl Fn() -> Held,
    mut changes: impl Stream<Item = node_client::Result<Change>> + Unpin,
    account: u64,
) -> Result<(), String>
where
    Held: Future<Output = Result<Option<u64>, String>>,
{
    loop {
        match holder().await? {
            Some(held) if held == account => return Ok(()),
            Some(other) => return Err(format!("the key went onto account {other}, not {account}")),
            None => heard(changes.next().await)?,
        };
    }
}

fn heard<T>(said: Option<node_client::Result<T>>) -> Result<T, String> {
    said.ok_or("the node closed the connection; log in again")?
        .map_err(|error| crate::with_causes(&error))
}

#[cfg(test)]
mod tests {
    use futures::stream;

    use super::*;

    const AGENT: u64 = 40;

    fn change(height: u64) -> node_client::Result<Change> {
        Ok(Change {
            height,
            root: abi::Root::ZERO,
            writes: Vec::new(),
        })
    }

    #[tokio::test]
    async fn a_login_ends_on_the_change_that_puts_the_key_on() {
        let changes = stream::iter([change(7), change(8), change(9)]).chain(stream::pending());
        let asks = std::cell::Cell::new(0);
        let holder = async || {
            asks.set(asks.get() + 1);
            Ok((asks.get() > 3).then_some(AGENT))
        };
        joined(holder, changes, AGENT).await.unwrap();
        assert_eq!(asks.get(), 4, "asked once at first, and once a change");
    }

    #[tokio::test]
    async fn a_login_ends_with_its_connection_and_says_so() {
        let unheld = async || Ok(None);
        let refused = joined(unheld, stream::empty(), AGENT).await;
        assert!(refused.unwrap_err().contains("closed the connection"));
    }

    #[test]
    fn a_request_is_read_to_its_last_answer_and_ends_with_its_place() {
        let standing = |answered| {
            Some(Asking {
                request: 9,
                answered,
                takes: 2,
            })
        };
        for (standing, read, expected) in [
            (standing(0), 0, Next::Wait),
            (standing(1), 0, Next::Read),
            (standing(1), 1, Next::Wait),
            (standing(2), 1, Next::Read),
            (standing(2), 2, Next::Full),
            (None, 0, Next::Gone),
        ] {
            assert_eq!(next(standing.as_ref(), 9, read), expected);
        }
        let of_another = standing(1);
        assert_eq!(next(of_another.as_ref(), 8, 0), Next::Gone);
    }

    #[test]
    fn an_answer_is_read_by_the_code_shown_and_anything_else_is_none() {
        let key = NewKey {
            network: b"loopback".to_vec(),
            scheme: abi::Scheme::MlDsa65,
            key: vec![3; 1952],
        };
        let asker = Asker::new(key.clone());
        let code = asker.code(5).unwrap();
        let consent = Consent {
            key: vec![8; 32],
            account: 18,
            expires_at: NO_END,
            proof: vec![9; 64],
        };
        let answer = device_code::answer(&code, &key, 5, &asker.hello(), &consent).unwrap();
        let told = |sealed: &[u8]| {
            json!({ "asking_answers": [
                { "hello": abi::hex(&answer.hello), "sealed": abi::hex(sealed) },
            ]})
        };
        assert_eq!(read_answer(&asker, 5, &told(&answer.sealed)), Some(consent));
        for other in [told(b"noise"), json!({ "asking_answers": [] })] {
            assert_eq!(read_answer(&asker, 5, &other), None);
        }
    }

    #[test]
    fn a_key_requests_proof_covers_what_it_asks_and_has_no_end() {
        use commonware_cryptography::{Signer as _, ed25519};
        let key = ed25519::PrivateKey::from_seed(3);
        let request = key_request("loopback", &key, 5, AGENT, "git");
        let admission = Admission {
            network: b"loopback".to_vec(),
            scheme: abi::Scheme::Ed25519,
            key: key.public_key().as_ref().to_vec(),
            generation: 5,
            account: AGENT,
            expires_at: NO_END,
        };
        let proof = key.sign(CONSENT_NAMESPACE, &admission.preimage());
        let consent = json!({
            "key": abi::hex(&admission.key),
            "account": AGENT,
            "expires_at": NO_END,
            "proof": abi::hex(proof.as_ref()),
        });
        assert_eq!(request["add_key"]["consent"], consent);
    }

    #[test]
    fn identity_takes_what_this_machine_says_and_answers_what_it_reads() {
        let identity = crate::tests::carried(include_str!("link/identity.schema"));
        let consent = Consent {
            key: vec![1, 2],
            account: 17,
            expires_at: NO_END,
            proof: vec![3],
        };
        for scheme in [KeyScheme::Ed25519, KeyScheme::MlDsa65] {
            for op in [add_key("git", scheme, &consent), ask_to_join(scheme, &[4])] {
                let encoded = identity.encode_op(&op).unwrap();
                assert_eq!(identity.decode_op(&encoded).unwrap(), op);
            }
        }
        for op in [remove_key(17, &[1]), stop_asking_of(5)] {
            identity.encode_op(&op).unwrap();
        }
        for query in [
            of_key(&[1]),
            generation_of(&[1]),
            profile_of(17),
            asking(5),
            asking_answer(5, 0),
        ] {
            identity.encode_query(&query).unwrap();
        }
        let standing = json!({
            "request": 5, "key": "03", "scheme": "ml_dsa65", "hello": "04", "answered": 1, "takes": 1024,
        });
        for reply in [
            json!({ "number": null }),
            json!({ "number": 17 }),
            json!({ "generation": 2 }),
            json!({ "asking": null }),
            json!({ "asking": standing }),
            json!({ "asking_answers": [{ "hello": "01", "sealed": "02" }] }),
        ] {
            let bytes =
                borsh_json::encode(&identity.schema, &identity.reply, "reply", &reply).unwrap();
            assert_eq!(identity.decode_reply(&bytes).unwrap(), reply);
        }
        let ask = identity
            .encode_op(&ask_to_join(KeyScheme::MlDsa65, &[4]))
            .unwrap();
        let asked = identity.returned("identity", &ask, &abi::encode(&(98305u64, 1u64)));
        let asked: Asked = serde_json::from_value(asked["returned"].clone()).unwrap();
        assert_eq!((asked.request, asked.place), (98305, 1));
    }
}
