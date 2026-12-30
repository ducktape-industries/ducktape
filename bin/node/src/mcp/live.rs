//! The node `ducktape mcp` speaks to: each program's live code and the sections it carries, the
//! active wallet key's signed queries and ops, and chunk blobs put through the node's upload.
use std::sync::Arc;

use abi::{BlobId, Outcome, role};
use host::Layer;
use keyscheme::Signer;
use node::{Frame, Signing as _};
use noded::wire::Status;
use noded::{Client, Workspace};
use program_client::asks;
use serde_json::Value;

use super::{Landed, Network};
use crate::json::{self, Code};
use crate::told::{Codes, Node};
use crate::{Sentence as _, salt, under_way};

pub struct Live<'a> {
    workspace: &'a Workspace,
    client: &'a Client,
    key: Arc<dyn Signer>,
    whom: String,
}

impl<'a> Live<'a> {
    pub async fn seat(
        workspace: &'a Workspace,
        client: &'a Client,
        key: Arc<dyn Signer>,
    ) -> Result<Live<'a>, String> {
        let mut live = Live {
            workspace,
            client,
            key,
            whom: String::new(),
        };
        live.whom = live.account().await?;
        Ok(live)
    }
}

impl Live<'_> {
    fn node(&self) -> Node<'_, impl Fn() -> Result<Arc<dyn Signer>, String>> {
        Node {
            workspace: self.workspace,
            client: self.client,
            signer: || Ok(self.key.clone()),
        }
    }

    fn public(&self) -> String {
        hex::encode(self.key.public_key())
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
            Ok((height, receipt)) => {
                let id = frame.body.submission().id();
                Ok(Landed {
                    id: hex::encode(id),
                    height,
                    end: under_way::end(self.client, id, height, &receipt).await?,
                    outcome: receipt.outcome,
                })
            }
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

    async fn account(&self) -> Result<String, String> {
        let status = self.client.status().await.sentence()?;
        let program = status
            .roles
            .bound(role::IDENTITY)
            .map_err(|refusal| refusal.sentence)?
            .to_string();
        let of_key = asks::identity::of_key(self.public());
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
                let asked = asks::identity::profile(number);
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
        let (profile, manager) = super::agent(profile)?;
        Ok(format!(
            "You act on network {} through the node at {} as agent account {} ({}), managed by account {manager}. Every op you send with network_call and every file you write with files_write is that account's, and each program decides what it may do. network_schema with no program lists the programs that run.",
            status.network,
            self.client.base(),
            profile.number,
            profile.name
        ))
    }
}

impl Codes for Live<'_> {
    async fn running(
        &self,
        only: Option<&str>,
    ) -> Result<Vec<(String, Result<Code, String>)>, String> {
        self.node().running(only).await
    }

    async fn guide(&self, program: &str) -> Result<Option<Vec<u8>>, String> {
        self.node().guide(program).await
    }
}

impl Network for Live<'_> {
    async fn whom(&self) -> String {
        self.whom.clone()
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

    async fn ended(&self, id: &str, said: String) -> Result<Value, String> {
        under_way::ended(self.client, &self.node(), id, said).await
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
