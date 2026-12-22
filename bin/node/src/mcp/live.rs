//! The node `ducktape mcp` speaks to: each program's live code and the sections it carries, the
//! active wallet key's signed queries and ops, and chunk blobs put through the node's upload.
use abi::{AccountNumber, BlobId, Outcome, role};
use borsh_json::Interface;
use commonware_cryptography::{Signer as _, ed25519};
use host::Layer;
use node::{Frame, Signing as _};
use noded::wire::Status;
use noded::{Client, Workspace};
use serde_json::{Value, json};

use super::{Landed, Network};
use crate::json::{self, Code};
use crate::{Sentence as _, salt};

pub struct Live<'a> {
    workspace: &'a Workspace,
    client: &'a Client,
    key: ed25519::PrivateKey,
    whom: String,
    number: AccountNumber,
}

impl<'a> Live<'a> {
    pub async fn seat(
        workspace: &'a Workspace,
        client: &'a Client,
        key: ed25519::PrivateKey,
    ) -> Result<Live<'a>, String> {
        let mut live = Live {
            workspace,
            client,
            key,
            whom: String::new(),
            number: 0,
        };
        (live.whom, live.number) = live.account().await?;
        Ok(live)
    }
}

impl Live<'_> {
    pub fn number(&self) -> AccountNumber {
        self.number
    }

    pub async fn interface(&self, program: &str) -> Result<Interface, String> {
        json::followed(self.workspace, self.client, &self.key, program).await
    }

    async fn code(&self, program: &str) -> Result<BlobId, String> {
        json::running(self.workspace, self.client, &self.key, program).await
    }

    fn public(&self) -> String {
        hex::encode(self.key.public_key().as_ref())
    }

    fn signed(&self, status: &Status, program: &str, payload: Vec<u8>) -> Frame {
        Frame::sign_as(
            crate::CLIENT,
            &self.key,
            status.network.as_bytes(),
            status.anchor(),
            Some(salt()),
            program,
            payload,
        )
    }

    async fn landed(&self, frame: &Frame) -> Result<Landed, String> {
        match self.client.land(frame).await {
            Ok((height, receipt)) => Ok(Landed {
                height,
                outcome: receipt.outcome,
            }),
            Err(node_client::Error::Unlanded) => Err(format!(
                "unlanded: no block carried frame {} before its anchor aged out",
                hex::encode(frame.body.submission().id())
            )),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn identity(
        &self,
        status: &Status,
        program: &str,
        query: Value,
    ) -> Result<Value, String> {
        let identity = json::of_role(self.workspace, self.client, status, role::IDENTITY).await?;
        let request = identity.encode_query(&query).sentence()?;
        let answer = json::ask(
            self.client,
            &self.key,
            status,
            program,
            request,
            Layer::Preconfirmed,
        )
        .await?;
        json::reply(&identity, program, &answer)
    }

    async fn account(&self) -> Result<(String, AccountNumber), String> {
        let status = self.client.status().await.sentence()?;
        let program = status
            .roles
            .bound(role::IDENTITY)
            .map_err(|refusal| refusal.sentence)?
            .to_string();
        let of_key = json!({"of_key": {"key": self.public()}});
        let answered = self.identity(&status, &program, of_key).await?;
        let Some(number) = answered.get("number") else {
            return Err(format!("program {program} answered no account: {answered}"));
        };
        let number =
            match number {
                Value::Null => None,
                number => Some(number.as_u64().ok_or_else(|| {
                    format!("program {program} answered {answered}, not an account")
                })?),
            };
        let profile = match number {
            None => None,
            Some(number) => {
                let asked = json!({"profile": {"number": number}});
                let answered = self.identity(&status, &program, asked).await?;
                match answered.get("profile") {
                    Some(Value::Null) => None,
                    Some(profile) => Some(profile.clone()),
                    None => {
                        return Err(format!("program {program} answered no profile: {answered}"));
                    }
                }
            }
        };
        let (profile, manager) = super::agent(&self.public(), profile)?;
        let whom = format!(
            "You act on network {} through the node at {} as agent account {} ({}), managed by account {manager}, with the key {}. Every op you send with network_call and every file you write with files_write is that account's, and each program decides what it may do. network_schema with no program lists the programs that run.",
            status.network,
            self.client.base(),
            profile.number,
            profile.name,
            self.public()
        );
        Ok((whom, profile.number))
    }
}

impl Network for Live<'_> {
    async fn whom(&self) -> String {
        self.whom.clone()
    }

    async fn running(
        &self,
        only: Option<&str>,
    ) -> Result<Vec<(String, Result<Code, String>)>, String> {
        let chosen: Vec<(String, BlobId)> = match only {
            None => self
                .client
                .programs()
                .await
                .sentence()?
                .into_iter()
                .collect(),
            Some(program) => vec![(program.to_owned(), self.code(program).await?)],
        };
        json::codes(self.workspace, self.client, chosen).await
    }

    async fn guide(&self, program: &str) -> Result<Option<Vec<u8>>, String> {
        let code = self.code(program).await?;
        json::guide(self.client, program, &code).await
    }

    async fn query(&self, program: &str, request: Vec<u8>) -> Result<Vec<u8>, String> {
        let status = self.client.status().await.sentence()?;
        json::ask(
            self.client,
            &self.key,
            &status,
            program,
            request,
            Layer::Preconfirmed,
        )
        .await
    }

    async fn send(&self, program: &str, payload: Vec<u8>) -> Result<Landed, String> {
        let status = self.client.status().await.sentence()?;
        let frame = self.signed(&status, program, payload);
        self.landed(&frame).await
    }

    async fn egress(&self) -> Result<Option<String>, String> {
        let status = self.client.status().await.sentence()?;
        Ok(status.roles.bound(role::EGRESS).ok().cloned())
    }

    async fn put(&self, kind: &str, bodies: Vec<Vec<u8>>) -> Result<Vec<BlobId>, String> {
        let framed = bodies
            .iter()
            .map(|body| blob::frame(kind, body))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|refusal| refusal.sentence)?;
        let entries = framed
            .iter()
            .map(|framed| blob::contract::Entry::of(framed))
            .collect::<Option<Vec<_>>>()
            .ok_or("a framed chunk does not read as a blob")?;
        let ids: Vec<BlobId> = entries.iter().map(|entry| entry.id).collect();
        let status = self.client.status().await.sentence()?;
        let role = status
            .roles
            .bound(role::BLOBS)
            .map_err(|refusal| refusal.sentence)?
            .to_string();
        let put = blob::contract::Op::Put { blobs: entries };
        let frame = self.signed(&status, &role, abi::encode(&put));
        let (height, receipt) = self.client.land_framed(&frame, framed).await.sentence()?;
        let output = match receipt.outcome {
            Outcome::Applied { output } => output,
            Outcome::Rejected(refusal) => {
                return Err(format!(
                    "the chunks' put was rejected at block {height}: {}: {}",
                    refusal.reason, refusal.sentence
                ));
            }
        };
        let bundle: u64 = abi::decode(&output).map_err(|refusal| refusal.sentence)?;
        self.client
            .held(&role, bundle, &self.key)
            .await
            .sentence()?;
        Ok(ids)
    }
}
