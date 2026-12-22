use abi::ProgramId;
use commonware_codec::{Decode as _, Encode as _};
use futures::future::{Either, select};
use state::{Source, SyncRequest, SyncResponse};

use crate::wire::{Request, Response};
use crate::{Asking, Context, Error, Exchange, Stopped};

pub struct Remote<E, X> {
    pub(crate) asking: Asking<E, X>,
    pub(crate) program: ProgramId,
    pub(crate) stopped: Stopped,
}

impl<E: Context, X: Exchange> Source for Remote<E, X> {
    type Error = Error;

    async fn serve(&self, request: SyncRequest) -> Result<SyncResponse, Error> {
        let max_ops = request.max_ops().get() as usize;
        let request = Request::Sync {
            program: self.program.clone(),
            request: request.encode().to_vec(),
        };
        let asked = std::pin::pin!(self.asking.ask(request));
        let answer = match select(asked, self.stopped.clone()).await {
            Either::Left((answer, _)) => answer?,
            Either::Right(_) => return Err(Error::Stopped),
        };
        let bytes = match answer {
            Response::Sync(bytes) => bytes,
            Response::Refused(refusal) => return Err(Error::Refused(refusal)),
            other => return Err(Error::Answer(Box::new(other))),
        };
        Ok(SyncResponse::decode_cfg(bytes, &max_ops)?)
    }
}
