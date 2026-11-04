//! What a halo node calls on this member over the egress lane for the programs on its computer: a
//! frame to pool and a blob put, each answered as this node's own HTTP answers the same call.
use std::sync::Arc;

use abi::{Refusal, reason};
use egress_lane::member::{self, Call, Replied};
use egress_lane::{with_causes, write};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use super::TARGET;
use crate::ctx::Ctx;
use crate::server::{self, Reply};
use crate::{Context, Daemon};

pub(crate) async fn answer<E: Context, S: AsyncRead + AsyncWrite + Send + 'static>(
    daemon: Arc<Daemon<E>>,
    call: Call,
    stream: S,
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let replied = match Ctx::of(&daemon) {
        Ok(ctx) => replied(&ctx, call, reader).await,
        Err(error) => Reply::<()>::Failed(error.to_string()).replied(),
    };
    if let Err(error) = write(&mut writer, &replied).await {
        tracing::debug!(
            target: TARGET,
            event = "egress_member_call_unanswered",
            ?call,
            error = %with_causes(&error),
            "a halo node's call left before this node answered it"
        );
    }
    let _ = writer.shutdown().await;
}

async fn replied<E: Context>(
    ctx: &Ctx<E>,
    call: Call,
    reader: impl AsyncRead + Unpin + Send + 'static,
) -> Replied {
    let mut body = member::body(reader);
    match call {
        Call::Submit => {
            let most = server::SUBMIT_BODY_BYTES as u64;
            let mut bytes = Vec::new();
            let read = (&mut body).take(most + 1).read_to_end(&mut bytes).await;
            let refused = match read {
                Err(error) => Some(format!("the submit did not arrive whole: {error}")),
                Ok(_) if bytes.len() as u64 > most => {
                    Some(format!("a submit is at most {most} bytes"))
                }
                Ok(_) => None,
            };
            match refused {
                Some(said) => {
                    Reply::<()>::Refused(Refusal::new(reason::INVALID_INPUT, said)).replied()
                }
                None => server::submit_body(ctx, &bytes).await.replied(),
            }
        }
        Call::Put => server::put(ctx, &mut body).await.replied(),
        Call::PutPart => server::put_part(ctx, &mut body).await.replied(),
    }
}
