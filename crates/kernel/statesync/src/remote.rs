use abi::ProgramId;
use commonware_codec::{Decode as _, Encode as _};
use futures::future::{Either, select};
use state::{Source, SyncRequest, SyncResponse};

use crate::wire::{Request, Response, unpacked};
use crate::{Error, Exchange, Failure, Fault as _, Stopped};

/// The source of one program's operations as one member's head names them. The head and the hold on
/// it are that member's, so where it does not answer the sync ends here and goes on elsewhere.
pub struct Remote<X> {
    pub(crate) exchange: X,
    pub(crate) program: ProgramId,
    pub(crate) stopped: Stopped,
}

impl<X: Exchange> Source for Remote<X> {
    type Error = Error;

    async fn serve(&self, request: SyncRequest) -> Result<SyncResponse, Error> {
        let max_ops = request.max_ops().get() as usize;
        let request = Request::Sync {
            program: self.program.clone(),
            request: request.encode().to_vec(),
        };
        let asked = std::pin::pin!(self.exchange.exchange(request));
        let answered = match select(asked, self.stopped.clone()).await {
            Either::Left((answered, _)) => answered,
            Either::Right(_) => return Err(Error::Stopped),
        };
        let answer = answered.map_err(|error| match error.failure() {
            Failure::Transient(reason) => Error::Unanswered(reason),
            Failure::Definite => Error::Exchange(Box::new(error)),
        })?;
        let bytes = match answer {
            Response::Sync(bytes) => bytes,
            Response::SyncZstd(frame) => unpacked(&frame).map_err(Error::Unpacked)?,
            Response::Refused(refusal) => return Err(Error::Refused(refusal)),
            other => return Err(Error::Answer(Box::new(other))),
        };
        Ok(SyncResponse::decode_cfg(bytes, &max_ops)?)
    }
}
