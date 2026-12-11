//! A pack's founding.wasm run by this node: the procedure names what it needs next, the node does
//! what is its own, and what needs the founder waits on the setup wire until the founder answers.

mod chain;
mod wasm;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::founding::{
    Answer, Blob, Consent, Found, Founded, Genesis, Input, Key, Progress, Reply, Request, Start,
    Step,
};
use abi::{BlobId, Outcome, Refusal};
use blob::contract::{Entry, Op};
use node::{Body, Frame};
use tokio::sync::{oneshot, watch};

use crate::wire::{Setup, SetupAnswer, SetupAsk, Waiting, Watching};

pub(crate) use chain::{Node, Open};
pub(crate) use wasm::Wasm;

pub(crate) trait Procedure: Send {
    fn next(&mut self, answer: &Answer) -> Result<abi::founding::Next, String>;
}

/// What landing a signed frame came to.
pub(crate) enum Landed {
    /// The block that carried it says what it did.
    Outcome(Outcome),
    /// Its anchor aged out before it landed: it needs a fresh body and a fresh signature.
    Stale,
}

pub(crate) trait Host: Sync {
    type Procedure: Procedure;

    fn procedure(&self) -> Result<Self::Procedure, String>;
    fn now(&self) -> u64;
    fn blobs(&self) -> &str;
    fn pack(&self, path: &str) -> Result<Vec<u8>, String>;
    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Option<Vec<u8>>, String>;
    fn codes(&self, entries: &[Entry]) -> Result<Vec<Vec<u8>>, String>;
    fn consent(&self, account: u64, generation: u64, expires_at: u64) -> Result<Consent, String>;
    fn found(&self, found: &Found) -> impl Future<Output = Result<Genesis, String>> + Send;
    fn query(
        &self,
        program: &str,
        query: Vec<u8>,
    ) -> impl Future<Output = Result<Result<Vec<u8>, Refusal>, String>> + Send;
    fn written(
        &self,
        program: &str,
        after: u64,
    ) -> impl Future<Output = Result<u64, String>> + Send;
    fn held(&self, bundle: u64) -> impl Future<Output = Result<(), String>> + Send;
    fn body(
        &self,
        program: &str,
        op: Vec<u8>,
        founder: &[u8],
    ) -> impl Future<Output = Result<Body, String>> + Send;
    fn land(
        &self,
        frame: Frame,
        framed: Vec<Vec<u8>>,
    ) -> impl Future<Output = Result<Landed, String>> + Send;
}

/// How a run of the procedure ended.
pub(crate) enum Ended {
    /// The procedure said the founding is done.
    Done,
    /// The node made the genesis; the procedure goes on once the network runs.
    Found(Founded),
}

/// The founding as the founder sees it, and the answer the procedure waits on from them.
pub(crate) struct Founder {
    founding: u64,
    shared: Mutex<Shared>,
    moved: watch::Sender<Moved>,
}

/// How far the founding has moved, and whether this node has stopped showing it here.
#[derive(Clone, Copy)]
struct Moved {
    seen: u64,
    closed: bool,
}

struct Shared {
    setup: Setup,
    first: Doing,
    doing: Doing,
    asked: Option<oneshot::Sender<Said>>,
}

#[derive(Clone)]
struct Doing {
    title: String,
    caption: String,
}

impl Doing {
    fn new(title: &str, caption: impl Into<String>) -> Doing {
        Doing {
            title: title.to_owned(),
            caption: caption.into(),
        }
    }

    fn step(&self, progress: Progress) -> Step {
        Step {
            title: self.title.clone(),
            caption: self.caption.clone(),
            progress,
        }
    }
}

impl Shared {
    fn shown(&self) -> Setup {
        let mut setup = self.setup.clone();
        let standing = match setup.waiting {
            Waiting::Working | Waiting::Sign { .. } => Progress::Running,
            Waiting::Failed(_) => Progress::Failed,
            Waiting::Input(_) | Waiting::Key { .. } | Waiting::Done => return setup,
        };
        let named = setup.progress.iter().any(|step| step.progress == standing);
        if !named {
            setup.progress.push(self.doing.step(standing));
        }
        setup
    }
}

/// What the founder said on the setup wire.
enum Said {
    /// The answer to an Input.
    Reply(Reply),
    /// The founder's public key for the founding time shown.
    Keyed(Vec<u8>),
    /// The proof over the body shown.
    Signed(Vec<u8>),
    /// Start the stopped founding again.
    Restart,
}

impl Said {
    fn name(&self) -> &'static str {
        match self {
            Said::Reply(_) => "answer",
            Said::Keyed(_) => "key",
            Said::Signed(_) => "signature",
            Said::Restart => "restart",
        }
    }
}

impl Founder {
    pub(crate) fn new(founding: u64, (title, caption): (&str, &str)) -> Founder {
        let first = Doing::new(title, caption);
        let setup = Setup {
            founding,
            seen: 0,
            progress: Vec::new(),
            waiting: Waiting::Working,
        };
        let moved = Moved {
            seen: 0,
            closed: false,
        };
        Founder {
            founding,
            shared: Mutex::new(Shared {
                setup,
                doing: first.clone(),
                first,
                asked: None,
            }),
            moved: watch::channel(moved).0,
        }
    }

    pub(crate) fn close(&self) {
        self.moved.send_modify(|moved| moved.closed = true);
    }

    pub(crate) async fn answer(&self, ask: SetupAsk) -> Option<SetupAnswer> {
        let heard = match ask {
            SetupAsk::Watch(asked) => return Some(SetupAnswer::State(self.watched(asked).await)),
            SetupAsk::Answer(reply) => self.heard(Said::Reply(reply), None),
            SetupAsk::Keyed(key) => self.heard(Said::Keyed(key), None),
            SetupAsk::Signed(signed) => self.heard(Said::Signed(signed.proof), Some(signed.body)),
            SetupAsk::Restart => self.heard(Said::Restart, None),
            SetupAsk::Facts
            | SetupAsk::Found(_)
            | SetupAsk::Join(_)
            | SetupAsk::Catalog
            | SetupAsk::Onboarding(_)
            | SetupAsk::Shapes(_) => return None,
        };
        Some(heard.map_or_else(SetupAnswer::Refused, SetupAnswer::State))
    }

    pub(crate) async fn restarted(&self, why: String) {
        let _restart = self.ask(Waiting::Failed(why)).await;
    }

    async fn watched(&self, asked: Watching) -> Setup {
        let mut moved = self.moved.subscribe();
        let this_founding = asked.founding == self.founding;
        if this_founding {
            let _moved = moved
                .wait_for(|now| now.closed || now.seen != asked.seen)
                .await;
        }
        self.locked().shown()
    }

    fn heard(&self, said: Said, signing: Option<Vec<u8>>) -> Result<Setup, String> {
        let mut shared = self.locked();
        takes(&shared.setup.waiting, &said, signing.as_deref())?;
        let asked = shared
            .asked
            .take()
            .ok_or_else(|| "this founding is not waiting on the founder now".to_owned())?;
        let doing = match &said {
            Said::Reply(_) => Doing::new("Your answer", "The founding goes on with it"),
            Said::Keyed(_) => Doing::new("Your key", "The founding goes on with it"),
            Said::Signed(_) => Doing::new(
                "Sending to the network",
                "Your signed op, until a block carries it",
            ),
            Said::Restart => {
                shared.setup.progress = Vec::new();
                shared.first.clone()
            }
        };
        shared.doing = doing;
        asked.send(said).ok();
        shared.setup.waiting = Waiting::Working;
        Ok(self.moved(&mut shared))
    }

    fn show(&self, progress: Vec<Step>, waiting: Waiting) {
        let mut shared = self.locked();
        shared.setup.progress = progress;
        shared.setup.waiting = waiting;
        shared.asked = None;
        self.moved(&mut shared);
    }

    pub(crate) async fn first_step<T>(
        &self,
        work: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        let first = self.locked().first.clone();
        self.working(Vec::new(), first);
        work.await
    }

    pub(crate) fn told(&self, caption: String) {
        let mut shared = self.locked();
        let moved = shared.doing.caption != caption;
        if moved {
            shared.doing.caption = caption;
            self.moved(&mut shared);
        }
    }

    fn working(&self, progress: Vec<Step>, doing: Doing) {
        let mut shared = self.locked();
        shared.doing = doing;
        shared.setup.progress = progress;
        shared.setup.waiting = Waiting::Working;
        shared.asked = None;
        self.moved(&mut shared);
    }

    async fn ask(&self, waiting: Waiting) -> Result<Said, String> {
        let (asked, said) = oneshot::channel();
        {
            let mut shared = self.locked();
            shared.setup.waiting = waiting;
            shared.asked = Some(asked);
            self.moved(&mut shared);
        }
        said.await
            .map_err(|_| "the founder's answer was dropped".to_owned())
    }

    fn moved(&self, shared: &mut Shared) -> Setup {
        shared.setup.seen += 1;
        let seen = shared.setup.seen;
        self.moved.send_modify(|moved| moved.seen = seen);
        shared.shown()
    }

    fn locked(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn takes(waiting: &Waiting, said: &Said, signing: Option<&[u8]>) -> Result<(), String> {
    match waiting {
        Waiting::Working => refused(waiting, said),
        Waiting::Input(_) => takes_reply(waiting, said),
        Waiting::Key { .. } => takes_key(waiting, said),
        Waiting::Sign { body } => takes_signature(waiting, said, body, signing),
        Waiting::Done => refused(waiting, said),
        Waiting::Failed(_) => takes_restart(waiting, said),
    }
}

fn takes_reply(waiting: &Waiting, said: &Said) -> Result<(), String> {
    let Said::Reply(_) = said else {
        return refused(waiting, said);
    };
    Ok(())
}

fn takes_key(waiting: &Waiting, said: &Said) -> Result<(), String> {
    let Said::Keyed(key) = said else {
        return refused(waiting, said);
    };
    let is_ed25519_key = key.len() == 32;
    if !is_ed25519_key {
        return Err("the founder's key is an ed25519 public key, 32 bytes".to_owned());
    }
    Ok(())
}

fn takes_signature(
    waiting: &Waiting,
    said: &Said,
    body: &[u8],
    signing: Option<&[u8]>,
) -> Result<(), String> {
    let Said::Signed(_) = said else {
        return refused(waiting, said);
    };
    let signs_the_body_shown = signing == Some(body);
    if !signs_the_body_shown {
        return Err("the proof signs another frame than the one this founding waits on".to_owned());
    }
    Ok(())
}

fn takes_restart(waiting: &Waiting, said: &Said) -> Result<(), String> {
    let Said::Restart = said else {
        return refused(waiting, said);
    };
    Ok(())
}

fn refused(waiting: &Waiting, said: &Said) -> Result<(), String> {
    let doing = match waiting {
        Waiting::Working => "working",
        Waiting::Input(_) => "asking the founder a question",
        Waiting::Key { .. } => "waiting on the founder's key",
        Waiting::Sign { .. } => "waiting on the founder's signature",
        Waiting::Done => "done",
        Waiting::Failed(_) => "stopped",
    };
    Err(format!(
        "this founding is {doing} and takes no {}",
        said.name()
    ))
}

pub(crate) async fn run<H: Host>(
    founder: &Founder,
    host: &H,
    start: Start,
) -> Result<Ended, String> {
    let key = start.founded.as_ref().map(key_of);
    let ended = Run { founder, host, key }.ended(start).await?;
    if let Ended::Done = ended {
        let progress = founder.locked().setup.progress.clone();
        founder.show(progress, Waiting::Done);
    }
    Ok(ended)
}

fn key_of(founded: &Founded) -> Key {
    Key {
        founded: founded.found.founded,
        founder: founded.found.founder.clone(),
    }
}

fn doing_of(request: &Request) -> Doing {
    match request {
        Request::Query { program, .. } => {
            Doing::new("Reading the network", format!("A query to {program}"))
        }
        Request::Send { program, .. } => {
            Doing::new("Sending to the network", format!("An op to {program}"))
        }
        Request::Put { kind, .. } => Doing::new(
            "Holding blobs",
            format!("The {kind} blobs this founding puts"),
        ),
        Request::Found(found) => Doing::new(
            "Founding the network",
            format!("{} at {}", found.network, found.halo),
        ),
        Request::Written { program, .. } => Doing::new(
            "Waiting on the network",
            format!("The next write of {program}"),
        ),
        Request::Read { path, .. } => Doing::new(
            "Reading the founding folder",
            format!("{path} in this release's programs"),
        ),
        Request::NodeConsent { .. } => Doing::new(
            "This node's consent",
            "Signing for your account with this node's key",
        ),
        Request::Ask(input) => Doing::new(&input.title, input.caption.clone()),
        Request::FounderKey { network } => {
            Doing::new("Your key", format!("The founder's key for {network}"))
        }
        Request::Done => Doing::new("Founding done", "The founding has no step left"),
        Request::Failed(_) => Doing::new("The founding's procedure", "It stopped the founding"),
    }
}

/// What one request of the procedure came to.
enum Turn {
    /// The answer the procedure is handed next.
    Answer(Answer),
    /// The run is over.
    Ended(Ended),
}

struct Run<'a, H> {
    founder: &'a Founder,
    host: &'a H,
    key: Option<Key>,
}

impl<H: Host> Run<'_, H> {
    async fn ended(mut self, start: Start) -> Result<Ended, String> {
        let mut procedure = self.host.procedure()?;
        let mut answer = Answer::Start(start);
        loop {
            let next = procedure.next(&answer)?;
            self.founder.working(next.progress, doing_of(&next.request));
            answer = match self.turn(next.request).await? {
                Turn::Answer(answer) => answer,
                Turn::Ended(ended) => return Ok(ended),
            };
        }
    }

    async fn turn(&mut self, request: Request) -> Result<Turn, String> {
        match request {
            Request::Query { program, query } => self.query(&program, query).await,
            Request::Send { program, op } => self.send(&program, op).await,
            Request::Ask(input) => self.asked(input).await,
            Request::FounderKey { network } => self.keyed(network).await,
            Request::Found(found) => self.found(found).await,
            Request::Put { kind, blobs } => self.put(&kind, blobs).await,
            Request::NodeConsent {
                account,
                generation,
                expires_at,
            } => self.consent(account, generation, expires_at),
            Request::Done => Ok(Turn::Ended(Ended::Done)),
            Request::Failed(why) => Err(why),
            Request::Read { path, offset, len } => self.read(&path, offset, len),
            Request::Written { program, after } => self.written(&program, after).await,
        }
    }

    async fn query(&self, program: &str, query: Vec<u8>) -> Result<Turn, String> {
        let queried = self.host.query(program, query).await?;
        Ok(Turn::Answer(Answer::Queried(queried)))
    }

    async fn send(&self, program: &str, op: Vec<u8>) -> Result<Turn, String> {
        let framed = self.framed(program, &op)?;
        let outcome = self.signed(program, op, framed).await?;
        Ok(Turn::Answer(Answer::Sent(outcome)))
    }

    fn framed(&self, program: &str, op: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        let to_the_blobs_program = program == self.host.blobs();
        if !to_the_blobs_program {
            return Ok(Vec::new());
        }
        match abi::decode::<Op>(op) {
            Ok(Op::Put { blobs }) => self.host.codes(&blobs),
            Ok(_) | Err(_) => Ok(Vec::new()),
        }
    }

    async fn signed(
        &self,
        program: &str,
        op: Vec<u8>,
        framed: Vec<Vec<u8>>,
    ) -> Result<Outcome, String> {
        let founder = self
            .key
            .as_ref()
            .map(|key| key.founder.clone())
            .ok_or_else(|| {
                "the procedure sent an op before the founder's key was made".to_owned()
            })?;
        loop {
            let body = self.host.body(program, op.clone(), &founder).await?;
            let shown = abi::encode(&body);
            let Said::Signed(proof) = self.founder.ask(Waiting::Sign { body: shown }).await? else {
                return Err("the founder answered a signature with something else".to_owned());
            };
            let frame = Frame { body, proof };
            match self.host.land(frame, framed.clone()).await? {
                Landed::Outcome(outcome) => return Ok(outcome),
                Landed::Stale => continue,
            }
        }
    }

    async fn asked(&self, input: Input) -> Result<Turn, String> {
        let Said::Reply(reply) = self.founder.ask(Waiting::Input(input)).await? else {
            return Err("the founder answered a question with something else".to_owned());
        };
        Ok(Turn::Answer(Answer::Answered(reply)))
    }

    async fn keyed(&mut self, network: String) -> Result<Turn, String> {
        let founded = self.host.now();
        let Said::Keyed(founder) = self.founder.ask(Waiting::Key { network, founded }).await?
        else {
            return Err("the founder answered the key with something else".to_owned());
        };
        let key = Key { founded, founder };
        self.key = Some(key.clone());
        Ok(Turn::Answer(Answer::Keyed(key)))
    }

    async fn found(&self, found: Found) -> Result<Turn, String> {
        let keyed = self
            .key
            .as_ref()
            .is_some_and(|key| key.founded == found.founded && key.founder == found.founder);
        if !keyed {
            let why =
                "the founding names another time or founder than the founder's key was made for";
            return Ok(Turn::Answer(Answer::Genesis(Err(why.to_owned()))));
        }
        match self.host.found(&found).await {
            Ok(genesis) => Ok(Turn::Ended(Ended::Found(Founded { found, genesis }))),
            Err(why) => Ok(Turn::Answer(Answer::Genesis(Err(why)))),
        }
    }

    async fn put(&self, kind: &str, blobs: Vec<Blob>) -> Result<Turn, String> {
        let framed = match self.blobs_framed(kind, blobs) {
            Ok(framed) => framed,
            Err(why) => return Ok(Turn::Answer(Answer::Put(Err(why)))),
        };
        let entries: Option<Vec<Entry>> = framed.iter().map(|whole| Entry::of(whole)).collect();
        let Some(entries) = entries else {
            let why = format!("a {kind} blob does not frame");
            return Ok(Turn::Answer(Answer::Put(Err(why))));
        };
        let ids: Vec<BlobId> = entries.iter().map(|entry| entry.id).collect();
        let op = abi::encode(&Op::Put { blobs: entries });
        let blobs = self.host.blobs().to_owned();
        let output = match self.signed(&blobs, op, framed).await? {
            Outcome::Applied { output } => output,
            Outcome::Rejected(refusal) => {
                return Ok(Turn::Answer(Answer::Put(Err(refusal.sentence))));
            }
        };
        let bundle: u64 = match abi::decode(&output) {
            Ok(bundle) => bundle,
            Err(refusal) => {
                let why = format!(
                    "{blobs} answered the put with no bundle: {}",
                    refusal.sentence
                );
                return Ok(Turn::Answer(Answer::Put(Err(why))));
            }
        };
        self.host.held(bundle).await?;
        Ok(Turn::Answer(Answer::Put(Ok(ids))))
    }

    fn blobs_framed(&self, kind: &str, blobs: Vec<Blob>) -> Result<Vec<Vec<u8>>, String> {
        let mut framed = Vec::new();
        for blob in blobs {
            let bytes = match blob {
                Blob::Pack(path) => self.host.pack(&path)?,
                Blob::Bytes(bytes) => bytes,
            };
            framed.push(blob::frame(kind, &bytes).map_err(|refusal| refusal.sentence)?);
        }
        Ok(framed)
    }

    fn consent(&self, account: u64, generation: u64, expires_at: u64) -> Result<Turn, String> {
        let consented = self.host.consent(account, generation, expires_at);
        Ok(Turn::Answer(Answer::Consented(consented)))
    }

    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Turn, String> {
        Ok(Turn::Answer(Answer::Read(
            self.host.read(path, offset, len),
        )))
    }

    async fn written(&self, program: &str, after: u64) -> Result<Turn, String> {
        let height = self.host.written(program, after).await?;
        Ok(Turn::Answer(Answer::Written(height)))
    }
}
