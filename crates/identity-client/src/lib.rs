// The program in the identity role as one key speaks to it: in JSON, by the interface its live code
// carries, so what identity adds to itself changes nothing here. It is the network `device-code` joins
// a device over, and `terminal` is a command's wait on that join.

mod shapes;
mod stops;
mod terminal;

use std::sync::Arc;

use abi::chain::Layer;
use abi::kernel::identity::Consent;
use abi::{Outcome, Refusal, Scheme, reason};
use borsh_json::Interface;
use chain_frame::frame::{Frame, Signing as _};
use device_code::{Answer, Asked, Fault, Holder, Network, Standing};
use futures::{Stream, StreamExt as _};
use keyscheme::Signer;
use node_client::Client;
use program_client::asks::{consent as consented, identity as asks};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use terminal::{join, label};

/// The command that speaks: the name its frames carry, and how it words what a node failed at.
#[derive(Clone, Copy)]
pub struct Tool {
    pub name: &'static str,
    pub words: fn(&node_client::Error) -> String,
}

/// identity as a network runs it.
#[derive(Clone)]
pub struct Live {
    pub network: String,
    pub program: String,
    pub interface: Arc<Interface>,
}

/// identity, spoken to by one key.
#[derive(Clone)]
pub struct Identity {
    client: Client,
    key: Arc<dyn Signer>,
    tool: Tool,
    live: Live,
}

impl Identity {
    pub fn of(client: Client, key: Arc<dyn Signer>, tool: Tool, live: Live) -> Identity {
        Identity {
            client: client.asking_as(key.clone()),
            key,
            tool,
            live,
        }
    }

    pub async fn account_of(&self, key: &[u8]) -> Result<Option<u64>, Fault<String>> {
        self.said(&asks::of_key(abi::hex(key)), "number").await
    }

    /// The account this key is on, once it is on one.
    pub async fn once_on_an_account(&self) -> Result<u64, Fault<String>> {
        let key = self.key.public_key();
        self.watch(async || self.account_of(&key).await).await
    }

    pub async fn add_key(&self, label: &str, consent: &Consent) -> Result<(), Fault<String>> {
        self.land(&self.adds(label, consent)).await.map(drop)
    }

    /// `add_key`'s bytes, for whoever else signs it: an agent's manager.
    pub fn add_key_encoded(&self, label: &str, consent: &Consent) -> Result<Vec<u8>, Refusal> {
        self.encoded(&self.adds(label, consent))
    }

    fn adds(&self, label: &str, consent: &Consent) -> Value {
        let (key, proof) = (abi::hex(&consent.key), abi::hex(&consent.proof));
        let consent = consented(key, consent.account, consent.expires_at, proof);
        asks::add_key(self.key.scheme(), label, consent)
    }

    pub async fn remove_key(&self, account: u64, key: &[u8]) -> Result<(), Fault<String>> {
        let remove = asks::remove_key(account, abi::hex(key));
        self.land(&remove).await.map(drop)
    }

    fn encoded(&self, op: &Value) -> Result<Vec<u8>, Refusal> {
        self.live.interface.encode_op(op).map_err(unknown)
    }

    async fn land(&self, op: &Value) -> Result<Value, Fault<String>> {
        let payload = self.encoded(op).map_err(Fault::Refused)?;
        let status = self.client.status().await;
        let anchor = status.map_err(|error| self.fault(error))?.anchor();
        let frame = Frame::sign_as(
            self.tool.name,
            &self.key,
            self.live.network.as_bytes(),
            anchor,
            Some(rand::random()),
            &self.live.program,
            payload.clone(),
        );
        let landed = self.client.land(&frame).await;
        let (_, receipt) = landed.map_err(|error| self.fault(error))?;
        match receipt.outcome {
            Outcome::Applied { output } => {
                let interface = &self.live.interface;
                let mut answer = interface.returned(&self.live.program, &payload, &output);
                Ok(answer["returned"].take())
            }
            Outcome::Rejected(refusal) => Err(Fault::Refused(refusal)),
        }
    }

    async fn told(&self, query: &Value) -> Result<Value, Fault<String>> {
        let (program, interface) = (&self.live.program, &self.live.interface);
        let request = interface.encode_query(query);
        let request = request.map_err(|fault| Fault::Refused(unknown(fault)))?;
        let answer = self.client.ask(Layer::Confirmed, program, request).await;
        interface
            .decode_reply(&answer.map_err(|error| self.fault(error))?)
            .map_err(|unread| Fault::Failed(format!("identity's answer does not read: {unread}")))
    }

    async fn said<R: DeserializeOwned>(
        &self,
        query: &Value,
        reply: &str,
    ) -> Result<R, Fault<String>> {
        let mut told = self.told(query).await?;
        let Some(said) = told.get_mut(reply) else {
            return Err(Fault::Failed(format!("identity answered {told}")));
        };
        serde_json::from_value(said.take())
            .map_err(|unread| Fault::Failed(format!("identity's {reply}: {unread}")))
    }

    fn fault(&self, error: node_client::Error) -> Fault<String> {
        match error {
            node_client::Error::Refused(refusal) => Fault::Refused(refusal),
            error => Fault::Failed((self.tool.words)(&error)),
        }
    }
}

fn unknown(fault: borsh_json::Fault) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, fault.to_string())
}

impl Network for Identity {
    type Failed = String;

    fn name(&self) -> &str {
        &self.live.network
    }

    fn scheme(&self) -> Scheme {
        self.key.scheme().scheme()
    }

    fn key(&self) -> Vec<u8> {
        self.key.public_key()
    }

    async fn sign(&self, namespace: &[u8], message: &[u8]) -> Result<Vec<u8>, String> {
        Ok(self.key.sign(namespace, message))
    }

    async fn asking(&self, place: u64) -> Result<Standing, Fault<String>> {
        let said: Value = self.said(&asks::asking(place), "asking").await?;
        Ok(shapes::standing(&said))
    }

    async fn answer(&self, request: u64, nth: u32) -> Result<Option<Answer>, Fault<String>> {
        let one = asks::asking_answer(request, nth);
        let said: Value = self.said(&one, "asking_answers").await?;
        Ok(shapes::answer(&said[0]))
    }

    async fn holder(&self, key: &[u8]) -> Result<Option<Holder>, Fault<String>> {
        let Some(account) = self.account_of(key).await? else {
            return Ok(None);
        };
        let profile: Value = self.said(&asks::profile(account), "profile").await?;
        Ok(Some(Holder {
            account,
            name: profile["name"].as_str().unwrap_or_default().to_owned(),
        }))
    }

    async fn generation(&self, key: &[u8]) -> Result<u64, Fault<String>> {
        self.said(&asks::generation(abi::hex(key)), "generation")
            .await
    }

    async fn ask_to_join(&self, hello: Vec<u8>) -> Result<Asked, Fault<String>> {
        let ask = asks::ask_to_join(self.key.scheme(), abi::hex(&hello));
        let returned = self.land(&ask).await?;
        shapes::asked(&returned).ok_or_else(|| {
            Fault::Failed(format!("identity took a request and returned {returned}"))
        })
    }

    async fn answer_asking(&self, request: u64, answer: Answer) -> Result<(), Fault<String>> {
        let (hello, sealed) = (abi::hex(&answer.hello), abi::hex(&answer.sealed));
        let answer = asks::answer_asking(request, hello, sealed);
        self.land(&answer).await.map(drop)
    }

    async fn stop_asking(&self, request: u64) -> Result<(), Fault<String>> {
        self.land(&asks::stop_asking(request)).await.map(drop)
    }

    async fn watch<T>(
        &self,
        look: impl AsyncFnMut() -> Result<Option<T>, Fault<String>>,
    ) -> Result<T, Fault<String>> {
        let heads = self.client.heads().await;
        let heads = heads.map_err(|error| self.fault(error))?;
        watched(
            heads.map(|head| head.map_err(|error| self.fault(error))),
            look,
        )
        .await
    }
}

async fn watched<Head, T>(
    mut heads: impl Stream<Item = Result<Head, Fault<String>>> + Unpin,
    mut look: impl AsyncFnMut() -> Result<Option<T>, Fault<String>>,
) -> Result<T, Fault<String>> {
    loop {
        if let Some(found) = look().await? {
            return Ok(found);
        }
        match heads.next().await {
            Some(head) => head?,
            None => {
                let closed = "the node closed the connection: run this again";
                return Err(Fault::Failed(closed.to_owned()));
            }
        };
    }
}

#[cfg(test)]
mod tests;
