// Putting this machine's git key on an account: a push, and a clone of a network that answers its own accounts alone,
// asks for it by itself and waits while its person types the code it shows in the app, as they add any device; or on an
// agent, by a key request its manager pastes. All it says while it waits goes to stderr, since stdout is git's own.

use abi::kernel::identity::{Admission, CONSENT_NAMESPACE, Consent};
use abi::reason;
use device_code::{Asker, Code, NewKey};
use ducklink::ChainId;
use futures::{Stream, StreamExt as _};
use keyscheme::KeyScheme;
use node_client::wire::Head;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::node::Node;
use crate::stops::Stops;
use crate::{Failure, keys};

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

fn a_person_reads_this() -> bool {
    use std::io::IsTerminal as _;
    let told = std::env::var("GIT_TERMINAL_PROMPT");
    told.map_or(true, |told| prompts(&told)) && std::io::stderr().is_terminal()
}

fn prompts(told: &str) -> bool {
    !["", "0", "false", "no", "off"].contains(&told.to_ascii_lowercase().as_str())
}

pub async fn signing(chain: &ChainId, then: &str, again: &str) -> Result<Node, String> {
    if crate::workspace::runs_here() {
        return Node::through_workspace(chain).await;
    }
    let kept = match keys::open(chain)? {
        Some(key) => Some(Node::of(chain, key).await?),
        None => None,
    };
    let account = match &kept {
        Some(node) => account_of(node, node.key()).await?,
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
    let mut stops = Stops::listened_for()?;
    let request = Request::make(node).await?;
    let ended = tokio::select! {
        joined = request.join(&chain.label, then) => joined,
        () = stops.heard() => Err("stopped while it waited to be approved".into()),
    };
    match ended {
        Ok(account) => {
            stops.end_the_program_from_here_on();
            let account = called(node, account).await;
            eprintln!("duck: approved, git on this computer now acts as {account}");
            eprintln!(
                "duck: if that is not you, take the key off again: git duck logout --remove {}",
                chain.authority()
            );
            Ok(())
        }
        Err(sentence) => {
            request.take_back().await;
            Err(sentence)
        }
    }
}

fn asks(network: &str, code: &Code, key: &str, then: &str) -> String {
    format!(
        "duck: git on this computer is on no account of {network} yet\n\
         duck: in the Ducktape app, open the account menu, choose \"Add a device\u{2026}\" and type\n\n    \
         {code}\n\n\
         duck: it shows this key before you approve it: {key}\n\
         duck: waiting, {then}"
    )
}

/// This machine's request to join an account, standing on the network from the moment it is made:
/// whoever made it takes it back unless it ends in a join.
struct Request<'a> {
    node: &'a Node,
    asker: Asker,
    asked: Asked,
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
    async fn make(node: &'a Node) -> Result<Request<'a>, String> {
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
        Ok(Request { node, asker, asked })
    }

    async fn join(&self, network: &str, then: &str) -> Result<u64, String> {
        let heads = self.node.heads().await;
        let mut heads = heads.map_err(|error| crate::with_causes(&error))?;
        let code = self.code().await?;
        let key = device_code::fingerprint(&self.node.key());
        eprintln!("{}", asks(network, &code, &key, then));
        let label = label();
        let mut read = 0;
        loop {
            match self.next(&code, read).await? {
                Next::Read => {
                    if let Some(account) = self.joined_by(read, &label).await? {
                        return Ok(account);
                    }
                    read += 1;
                }
                Next::Wait => {
                    heard(heads.next().await)?;
                }
                Next::Full => {
                    return Err(
                        "others tried this code as often as it takes answers: run this again for a new one"
                            .into(),
                    );
                }
                Next::Gone => {
                    let held = account_of(self.node, self.node.key()).await?;
                    return held.ok_or_else(|| {
                        "a later request took this code's place: run this again for a new one"
                            .into()
                    });
                }
            }
        }
    }

    async fn code(&self) -> Result<Code, String> {
        let place = self.asked.place;
        let code = self.asker.code(place).ok_or_else(|| {
            format!("identity answered the place {place}, which no code of 8 letters names")
        })?;
        match self.next(&code, 0).await? {
            Next::Gone => Err("no device would find this code, since this git-remote-duck is older than the network: update it".into()),
            _ => Ok(code),
        }
    }

    async fn next(&self, code: &Code, read: u32) -> Result<Next, String> {
        let standing: Option<Asking> = said(self.node, &asking(code.place()), "asking").await?;
        Ok(next(standing.as_ref(), self.asked.request, read))
    }

    async fn take_back(self) {
        let stop = stop_asking_of(self.asked.request);
        let ended = self.node.land(self.node.identity(), &stop).await;
        if let Err(Failure::Host(error)) = ended {
            eprintln!("duck: the code still stands, and nothing here answers to it: {error}");
        }
    }

    async fn joined_by(&self, nth: u32, label: &str) -> Result<Option<u64>, String> {
        let Some(consent) = self.opened(nth).await? else {
            eprintln!(
                "duck: the code typed on the other device does not match: check it and type it there again"
            );
            return Ok(None);
        };
        let add = add_key(label, self.node.signer().scheme(), &consent);
        match self.node.land(self.node.identity(), &add).await {
            Ok(_) => Ok(Some(consent.account)),
            Err(Failure::Refused(refusal)) => Err(format!(
                "account {} did not take the key: {}",
                consent.account, refusal.sentence
            )),
            Err(failure) => Err(failure.to_string()),
        }
    }

    async fn opened(&self, nth: u32) -> Result<Option<Consent>, String> {
        let one = asking_answer(self.asked.request, nth);
        let told: Result<Value, Failure> = self.node.told(self.node.identity(), &one).await;
        match told {
            Ok(told) => Ok(read_answer(&self.asker, self.asked.request, &told)),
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

async fn called(node: &Node, account: u64) -> String {
    let profile: Result<Option<Profile>, String> =
        said(node, &profile_of(account), "profile").await;
    match profile {
        Ok(Some(profile)) => format!("{} (account {account})", profile.name),
        _ => format!("account {account}"),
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
    let heads = node.heads().await;
    let heads = heads.map_err(|error| crate::with_causes(&error))?;
    joined(|| account_of(node, node.key()), heads, account).await
}

async fn joined<Held>(
    holder: impl Fn() -> Held,
    mut heads: impl Stream<Item = node_client::Result<Head>> + Unpin,
    account: u64,
) -> Result<(), String>
where
    Held: Future<Output = Result<Option<u64>, String>>,
{
    loop {
        match holder().await? {
            Some(held) if held == account => return Ok(()),
            Some(other) => return Err(format!("the key went onto account {other}, not {account}")),
            None => heard(heads.next().await)?,
        };
    }
}

fn heard<T>(said: Option<node_client::Result<T>>) -> Result<T, String> {
    said.ok_or("the node closed the connection; run this again")?
        .map_err(|error| crate::with_causes(&error))
}

#[cfg(test)]
mod tests {
    use futures::stream;

    use super::*;

    const AGENT: u64 = 40;

    fn head(height: u64) -> node_client::Result<Head> {
        Ok(Head {
            height,
            id: [0; 32],
            time: height,
        })
    }

    #[tokio::test]
    async fn a_login_ends_on_the_block_that_puts_the_key_on() {
        let heads = stream::iter([head(7), head(8), head(9)]).chain(stream::pending());
        let asks = std::cell::Cell::new(0);
        let holder = async || {
            asks.set(asks.get() + 1);
            Ok((asks.get() > 3).then_some(AGENT))
        };
        joined(holder, heads, AGENT).await.unwrap();
        assert_eq!(asks.get(), 4, "asked once at first, and once a head");
    }

    #[tokio::test]
    async fn a_login_ends_with_its_connection_and_says_so() {
        let unheld = async || Ok(None);
        let refused = joined(unheld, stream::empty(), AGENT).await;
        assert!(refused.unwrap_err().contains("closed the connection"));
    }

    #[test]
    fn a_script_that_turns_gits_prompts_off_is_not_waited_on() {
        for told in ["0", "false", "No", "off", ""] {
            assert!(!prompts(told), "{told:?}");
        }
        assert!(prompts("1"));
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
