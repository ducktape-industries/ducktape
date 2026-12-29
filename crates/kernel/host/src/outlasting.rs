//! What a block did about signed ops that wait past their own run: the frame such an op parked in, and
//! how each frame nobody waits on ended. The state keeps neither, since whoever signed the op is no
//! program it could tell, so the block says it as it runs and the node keeps it for them.
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::Outcome;
use abi::kernel::awaits::FrameId;

#[derive(Default)]
pub(crate) struct Outlasting(Mutex<Noted>);

#[derive(Default)]
struct Noted {
    parked: Option<FrameId>,
    ended: BTreeMap<FrameId, Outcome>,
}

impl Outlasting {
    fn noted(&self) -> MutexGuard<'_, Noted> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn parked(&self, frame: FrameId) {
        self.noted().parked = Some(frame);
    }

    pub(crate) fn ended(&self, frame: FrameId, outcome: Outcome) {
        self.noted().ended.insert(frame, outcome);
    }

    /// The frame the submission just run parked in, if it did.
    pub(crate) fn take_parked(&self) -> Option<FrameId> {
        self.noted().parked.take()
    }

    pub(crate) fn take_ended(&self) -> BTreeMap<FrameId, Outcome> {
        std::mem::take(&mut self.noted().ended)
    }
}
