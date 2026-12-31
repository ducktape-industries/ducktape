//! An ask somebody else made, asked as this client: under its read pass, a query or a scan signed by its
//! key in place of the key that asked. What a halo's own node API does for the commands it runs.

use abi::chain::{Frame, Layer};
use abi::{ProgramId, Refusal};
use bytes::Bytes;
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};

use super::Client;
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
    is_signed: bool,
}

/// The program an ask is put to, and whether whoever made it signed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asks {
    pub program: ProgramId,
    pub is_signed: bool,
}

impl Handed {
    /// None for an ask of the node itself.
    pub fn asks(&self) -> std::result::Result<Option<Asks>, Refusal> {
        let question = Question::of(self)?;
        Ok(question.map(|asked| Asks {
            program: asked.target,
            is_signed: asked.is_signed,
        }))
    }
}

impl Question {
    fn of(handed: &Handed) -> std::result::Result<Option<Question>, Refusal> {
        let route = handed.at.split('?').next().unwrap_or_default();
        let asks_a_program = [route::QUERY, route::SCAN].contains(&route);
        if !asks_a_program {
            return Ok(None);
        }
        let Query { layer, ask } = abi::decode(&handed.body)?;
        let (target, payload, is_signed) = match ask {
            Ask::Signed(frame) => {
                let body = Frame::decode(&frame)?.body;
                (body.target, body.payload, true)
            }
            Ask::Unsigned { target, payload } => (target, payload, false),
        };
        Ok(Some(Question {
            layer,
            target,
            payload,
            is_signed,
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
                .http()?
                .request(handed.method.clone(), self.url(&handed.at))
                .headers(handed.headers.clone())
                .body(body);
            let response = self.send(self.read(request, &used).await?).await?;
            match response.status() {
                StatusCode::BAD_REQUEST => judged(response).await,
                _ => Ok(response),
            }
        })
        .await
    }
}

/// The node's refusal of the key that asked, where a 400 holds one, since a pass gone stale is told so
/// and signed again. Any other 400 is the route's own answer, handed on as it came.
async fn judged(response: reqwest::Response) -> Result<reqwest::Response> {
    let (status, headers) = (response.status(), response.headers().clone());
    let body = response.bytes().await?;
    if let Ok(refusal) = abi::decode::<Refusal>(&body) {
        return Err(Error::Refused(refusal));
    }
    let mut answer = http::Response::new(body);
    *answer.status_mut() = status;
    *answer.headers_mut() = headers;
    Ok(answer.into())
}
