//! The setup channel over HTTP, the same before and after the genesis: each ask is taken once under
//! the setup code, and its answer is closed over it. An app that speaks the route before it is
//! told to update.
use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::routing::post;
use node_seal::SetupCode;
use node_seal::channel::{Answering, Untaken};

use crate::wire::{SetupAnswer, SetupAsk, route};

pub(crate) const EARLIER: &str = "Update the app to create a workspace on this computer.";

/// The channel's routes; `answer` says what one ask comes to, or none once the node is founded.
pub(crate) fn routes<S, Answered>(
    code: SetupCode,
    answer: impl Fn(SetupAsk) -> Answered + Clone + Send + Sync + 'static,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    Answered: Future<Output = Option<SetupAnswer>> + Send,
{
    let answering = Arc::new(Answering::new(code));
    let asked = move |body: Bytes| {
        let (answering, answer) = (answering.clone(), answer.clone());
        async move { answered(&answering, &body, answer).await }
    };
    Router::new()
        .route(route::SETUP_ASK, post(asked))
        .route(route::SETUP, post(earlier))
}

async fn earlier() -> (StatusCode, &'static str) {
    (StatusCode::UPGRADE_REQUIRED, EARLIER)
}

async fn answered<Answered: Future<Output = Option<SetupAnswer>>>(
    answering: &Answering,
    closed: &[u8],
    answer: impl Fn(SetupAsk) -> Answered,
) -> (StatusCode, Vec<u8>) {
    let said = |status, sentence: &str| (status, sentence.as_bytes().to_vec());
    let (plain, owed) = match answering.take(closed) {
        Ok(taken) => taken,
        Err(Untaken::AnotherRun) => {
            return (StatusCode::CONFLICT, answering.run().bytes().to_vec());
        }
        Err(why) => return said(StatusCode::FORBIDDEN, &why.to_string()),
    };
    let Ok(ask) = abi::decode::<SetupAsk>(&plain) else {
        return said(StatusCode::BAD_REQUEST, "the ask is not a setup ask");
    };
    let Some(answered) = answer(ask).await else {
        return said(StatusCode::GONE, super::ALREADY_CREATED);
    };
    match owed.close(&abi::encode(&answered)) {
        Some(closed) => (StatusCode::OK, closed),
        None => said(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the answer could not be closed",
        ),
    }
}

#[cfg(test)]
mod tests;
