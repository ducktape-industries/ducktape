//! What each program's live code tells of itself: its ops, queries, shapes, examples and guide, in
//! programs' own words (borsh-json's discover), for `ducktape schema` and `ducktape mcp` alike.
use std::sync::Arc;

use abi::BlobId;
use borsh_json::discover::{self, Ask, Refusal, Side};
use keyscheme::Signer;
use noded::{Client, Workspace};
use serde_json::Value;

use crate::Sentence as _;
use crate::json::{self, Code};

pub(crate) trait Codes {
    async fn running(
        &self,
        only: Option<&str>,
    ) -> Result<Vec<(String, Result<Code, String>)>, String>;
    async fn guide(&self, program: &str) -> Result<Option<Vec<u8>>, String>;
}

pub(crate) struct Node<'a, S> {
    pub workspace: &'a Workspace,
    pub client: &'a Client,
    pub signer: S,
}

impl<S: Fn() -> Result<Arc<dyn Signer>, String>> Node<'_, S> {
    async fn code(&self, program: &str) -> Result<BlobId, String> {
        json::running(self.workspace, self.client, &self.signer, program).await
    }
}

impl<S: Fn() -> Result<Arc<dyn Signer>, String>> Codes for Node<'_, S> {
    async fn running(
        &self,
        only: Option<&str>,
    ) -> Result<Vec<(String, Result<Code, String>)>, String> {
        let chosen: Vec<(String, BlobId)> = match only {
            None => {
                let programs = self.client.programs().await.sentence()?;
                programs.into_iter().collect()
            }
            Some(program) => vec![(program.to_owned(), self.code(program).await?)],
        };
        json::codes(self.workspace, self.client, chosen).await
    }

    async fn guide(&self, program: &str) -> Result<Option<Vec<u8>>, String> {
        let code = self.code(program).await?;
        json::guide(self.client, program, &code).await.sentence()
    }
}

fn declined(refusal: Refusal) -> String {
    match refusal {
        Refusal::Asked(why) | Refusal::Corrupt(why) => why,
    }
}

pub(crate) async fn one<C: Codes>(codes: &C, program: &str) -> Result<Code, String> {
    codes
        .running(Some(program))
        .await?
        .into_iter()
        .find(|(running, _)| running == program)
        .map(|(_, code)| code)
        .ok_or_else(|| json::unknown(program))?
}

pub(crate) async fn answer<C: Codes>(codes: &C, ask: Ask) -> Result<Value, String> {
    match ask {
        Ask::Roster => roster(codes).await,
        Ask::Index(program) => index(codes, &program).await,
        Ask::Whole(program) => whole(codes, &program).await,
        Ask::Op(program, op) => unfolded(codes, &program, Side::Op, &op).await,
        Ask::Query(program, query) => unfolded(codes, &program, Side::Query, &query).await,
        Ask::Guide(program) => {
            let guide = codes.guide(&program).await?;
            discover::guide_headings(&program, guide.as_deref()).map_err(declined)
        }
        Ask::Heading(program, heading) => {
            let guide = codes.guide(&program).await?;
            discover::guide_section(&program, guide.as_deref(), &heading).map_err(declined)
        }
    }
}

async fn roster<C: Codes>(codes: &C) -> Result<Value, String> {
    let told = codes
        .running(None)
        .await?
        .into_iter()
        .map(|(program, code)| (program, code.and_then(|code| code.told)))
        .collect();
    Ok(discover::roster(told))
}

async fn index<C: Codes>(codes: &C, program: &str) -> Result<Value, String> {
    let code = one(codes, program).await?;
    Ok(discover::index(program, &code.interface?, &code.told?))
}

async fn whole<C: Codes>(codes: &C, program: &str) -> Result<Value, String> {
    let interface = one(codes, program).await?.interface?;
    discover::whole(program, &interface).map_err(declined)
}

async fn unfolded<C: Codes>(
    codes: &C,
    program: &str,
    side: Side,
    name: &str,
) -> Result<Value, String> {
    let code = one(codes, program).await?;
    discover::unfold(program, &code.interface?, &code.told?, side, name).map_err(declined)
}
