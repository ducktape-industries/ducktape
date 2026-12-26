//! An ask somebody else made, asked as this client: under its read pass, a query or a scan signed by its
//! key in place of the key that asked. What a halo's own node API does for the commands it runs.

use abi::chain::{Frame, Layer};
use abi::{ProgramId, Refusal};
use bytes::Bytes;
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};

use super::{Client, unanswered};
use crate::wire::{Ask, Query, route};
use crate::{Error, Result};

pub struct Handed {
    pub method: Method,
    pub at: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

struct Question {
    layer: Layer,
    target: ProgramId,
    payload: Vec<u8>,
}

impl Question {
    fn of(handed: &Handed) -> std::result::Result<Option<Question>, Refusal> {
        let asks_a_program = [route::QUERY, route::SCAN].contains(&handed.at.as_str());
        if !asks_a_program {
            return Ok(None);
        }
        let Query { layer, ask } = abi::decode(&handed.body)?;
        let (target, payload) = match ask {
            Ask::Signed(frame) => {
                let body = Frame::decode(&frame)?.body;
                (body.target, body.payload)
            }
            Ask::Unsigned { target, payload } => (target, payload),
        };
        Ok(Some(Question {
            layer,
            target,
            payload,
        }))
    }
}

impl Client {
    pub async fn asked_for(&self, handed: &Handed) -> Result<reqwest::Response> {
        let question = &Question::of(handed).map_err(Error::Refused)?;
        self.answering(move |used| async move {
            let body = match question {
                Some(asked) => {
                    let asker = self.asker.as_deref();
                    let payload = asked.payload.clone();
                    let ask = self.asking(asker, &asked.target, payload, &used).await?;
                    let layer = asked.layer;
                    abi::encode(&Query { layer, ask }).into()
                }
                None => handed.body.clone(),
            };
            let request = self
                .http
                .request(handed.method.clone(), self.url(&handed.at))
                .headers(handed.headers.clone())
                .body(body);
            let response = self.read(request, &used).await?.send().await?;
            let refused = response.status() == StatusCode::BAD_REQUEST;
            match refused {
                true => Err(unanswered(
                    StatusCode::BAD_REQUEST,
                    &response.bytes().await?,
                )),
                false => Ok(response),
            }
        })
        .await
    }
}
