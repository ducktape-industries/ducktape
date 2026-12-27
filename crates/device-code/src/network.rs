// What the two sides of a join ask of identity, told apart from how it is asked: a client whose
// programs are compiled in and one that reads their live interface each implement `Network`.

use abi::{Refusal, Scheme, reason};

use crate::Answer;

/// A network's identity, spoken to by one key.
pub trait Network {
    /// Why it was not reached or its answer not read, in the caller's own words.
    type Failed;

    fn name(&self) -> &str;

    fn scheme(&self) -> Scheme;

    fn key(&self) -> Vec<u8>;

    fn sign(
        &self,
        namespace: &[u8],
        message: &[u8],
    ) -> impl Future<Output = Result<Vec<u8>, Self::Failed>>;

    fn asking(&self, place: u64) -> impl Future<Output = Result<Standing, Fault<Self::Failed>>>;

    /// A request's answer by its number, from 0; none where it holds no such answer or one that does not read.
    fn answer(
        &self,
        request: u64,
        nth: u32,
    ) -> impl Future<Output = Result<Option<Answer>, Fault<Self::Failed>>>;

    fn holder(
        &self,
        key: &[u8],
    ) -> impl Future<Output = Result<Option<Holder>, Fault<Self::Failed>>>;

    fn generation(&self, key: &[u8]) -> impl Future<Output = Result<u64, Fault<Self::Failed>>>;

    fn ask_to_join(
        &self,
        hello: Vec<u8>,
    ) -> impl Future<Output = Result<Asked, Fault<Self::Failed>>>;

    fn answer_asking(
        &self,
        request: u64,
        answer: Answer,
    ) -> impl Future<Output = Result<(), Fault<Self::Failed>>>;

    fn stop_asking(&self, request: u64) -> impl Future<Output = Result<(), Fault<Self::Failed>>>;

    /// What `look` finds: it looks at once, and again at each block until it finds something.
    fn watch<T>(
        &self,
        look: impl AsyncFnMut() -> Result<Option<T>, Fault<Self::Failed>>,
    ) -> impl Future<Output = Result<T, Fault<Self::Failed>>>;
}

/// A request to join that landed: its number, and the place it stands at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub request: u64,
    pub place: u64,
}

/// A request to join as it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asking {
    pub request: u64,
    pub key: Vec<u8>,
    pub scheme: Scheme,
    pub hello: Vec<u8>,
    pub answered: u32,
    pub takes: u32,
}

/// What stands at a place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Nothing,
    Asks(Asking),
    /// A request of a kind made after this build.
    Unread,
}

impl Standing {
    pub(crate) fn of(self, request: u64) -> Option<Asking> {
        match self {
            Standing::Asks(asking) if asking.request == request => Some(asking),
            _ => None,
        }
    }
}

/// The account a key is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub account: u64,
    pub name: String,
}

/// Why the network did not do or answer what it was asked: identity refused it, or it never came to that.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Fault<F> {
    #[error("{}", .0.sentence)]
    Refused(Refusal),
    #[error("{0}")]
    Failed(F),
}

/// Why a device is not on the account.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unjoined<F> {
    #[error("this network has to update before a device can join an account by a code")]
    BeforeCodes,
    /// The request stands where no code this build shows would lead another device.
    #[error(
        "no device would find this code, since this build is older than the network: update it"
    )]
    Misplaced,
    /// An answer came that this device's code does not open.
    #[error("the code typed on the other device does not match: check it and type it there again")]
    Unopened,
    #[error("account {0} did not take this key: {1}")]
    NotTaken(u64, Fault<F>),
    #[error("others tried this code as often as it takes answers: make a new one")]
    Full,
    #[error("this code no longer stands on the network: make a new one")]
    Gone,
    #[error("a code is 8 letters and digits, like KQ4M-9XPT")]
    NotACode,
    #[error(
        "no device on {0} is waiting on that code: check it, and that the new device is up to date"
    )]
    NoneWaiting(String),
    #[error(
        "the new device's key is of a kind this build does not know: update it, then try again"
    )]
    Unread,
    #[error(
        "others tried that code as often as it takes answers: make a new one on the new device"
    )]
    Spent,
    #[error("the new device stopped waiting before it joined: type the code it shows now")]
    Stopped,
    #[error("the new device joined account {0}, not yours")]
    Elsewhere(u64),
    #[error("{0}")]
    Fault(Fault<F>),
}

impl<F> From<Fault<F>> for Unjoined<F> {
    fn from(fault: Fault<F>) -> Unjoined<F> {
        match fault {
            Fault::Refused(refusal) if refusal.reason == reason::INVALID_INPUT => {
                Unjoined::BeforeCodes
            }
            fault => Unjoined::Fault(fault),
        }
    }
}

/// Whether `network`'s identity lets a device on by a code: one from before codes knows no such query.
pub async fn takes_codes<N: Network>(network: &N) -> Result<(), Unjoined<N::Failed>> {
    let nobodys = 0;
    network.asking(nobodys).await?;
    Ok(())
}
