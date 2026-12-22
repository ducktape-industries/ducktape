//! A pack's founding.wasm run by this node: the procedure names what it needs next, the node does
//! what is its own, and what needs the founder waits on the setup wire until the founder answers.

mod chain;
mod shown;
mod wasm;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::founding::{
    Action, Answer, Blob, Build, Consent, Found, Input, Key, LEVEL, NAMED_LEVEL, Named, Opened,
    Request, Start,
};
use abi::{BlobId, Outcome, Refusal};
use blob::contract::{Entry, Op};
use node::{Body, Frame};
use tokio::sync::{oneshot, watch};

use crate::wire::setup::{
    self, Progress, Reply, Setup, SetupAnswer, SetupAsk, Step, Waiting, Watching,
};

pub(crate) use chain::{Node, Open, Recorded};
pub(crate) use wasm::Wasm;

pub(crate) trait Procedure: Send {
    fn level(&self) -> u32;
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
    fn create(
        &self,
        input: Recorded,
        picked: &[String],
        params: Vec<(String, Vec<u8>)>,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send;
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
    fn random(&self, len: u32) -> Vec<u8>;
    fn lane(
        &self,
        node: Vec<u8>,
        lane: String,
        body: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, String>> + Send;
}

/// How a run of the procedure ended.
pub(crate) enum Ended {
    /// The procedure said the founding is done.
    Done,
    /// The node made the genesis; the procedure goes on once the network runs.
    Found {
        network: String,
        halo: Option<String>,
    },
    Recover(String),
}

/// The founding as the founder sees it, and the answer the procedure waits on from them.
pub(crate) struct Founder {
    founding: u64,
    shared: Mutex<Shared>,
    moved: watch::Sender<Moved>,
}

/// How far the founding has moved, and whether this node has stopped showing it here.
#[derive(Clone)]
struct Moved {
    seen: u64,
    closed: bool,
    rejection: Option<String>,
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
            about: String::new(),
            parts: Vec::new(),
        }
    }
}

impl Shared {
    fn shown(&self) -> Setup {
        let mut setup = self.setup.clone();
        let standing = match setup.waiting {
            Waiting::Working | Waiting::Sign { .. } => Progress::Running,
            Waiting::Failed(_) | Waiting::Stopped { .. } => Progress::Failed,
            Waiting::Details { .. } | Waiting::Input(_) | Waiting::Key { .. } | Waiting::Done => {
                return setup;
            }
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
    /// The network's name and the founder's, to found it with.
    Name(setup::Named),
    OpenDesk,
}

impl Said {
    fn name(&self) -> &'static str {
        match self {
            Said::Reply(_) => "answer",
            Said::Keyed(_) => "key",
            Said::Signed(_) => "signature",
            Said::Restart => "restart",
            Said::Name(_) => "founding names",
            Said::OpenDesk => "request to open the desk",
        }
    }
}

const UNSIGNED: &str = "Update the app: this node founds a network from its name and yours, and its model account is added on the network once it runs.";

const OLDER_APP: &str = "Update the app to continue founding.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryMode {
    Interview,
    Bundle,
}

impl EntryMode {
    pub(crate) fn requested(ask: &SetupAsk) -> Option<Self> {
        match ask {
            SetupAsk::Watch(_) => Some(Self::Interview),
            SetupAsk::WatchAt { .. } => Some(Self::Bundle),
            _ => None,
        }
    }

    pub(crate) fn check(self, level: u32) -> Result<(), String> {
        match (self, level) {
            (Self::Interview, level) if level < abi::founding::BUNDLE_LEVEL => Ok(()),
            (Self::Bundle, NAMED_LEVEL..=LEVEL) => Ok(()),
            (Self::Interview, _) => Err("Update the app before starting a new network.".into()),
            (Self::Bundle, level) if level < abi::founding::BUNDLE_LEVEL => Err("This pack still asks questions one at a time. Install the matching node and pack before starting a new network.".into()),
            (Self::Bundle, level) if level < NAMED_LEVEL => Err("This pack is older than this node. Install the matching node and pack before starting a new network.".into()),
            (Self::Bundle, _) => Err("This pack is newer than this node. Update the node before starting a new network.".into()),
        }
    }
}

pub(crate) fn watch_refusal(ask: &SetupAsk, accepts_interview: bool) -> Option<SetupAnswer> {
    let why = match ask {
        SetupAsk::Watch(_) if !accepts_interview => "Update the app before starting a new network.",
        SetupAsk::WatchAt { level, .. } if *level < setup::FIRST_LEVEL => OLDER_APP,
        _ => return None,
    };
    Some(SetupAnswer::Refused(why.to_owned()))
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
            rejection: None,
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

    pub(crate) fn rejected(&self, why: String) {
        self.moved.send_modify(|moved| {
            moved.closed = true;
            moved.rejection = Some(why);
        });
    }

    pub(crate) fn follows(&self, ask: &SetupAsk) -> bool {
        let watching = match ask {
            SetupAsk::Watch(watching) | SetupAsk::WatchAt { watching, .. } => watching,
            _ => return false,
        };
        self.founding == watching.founding && self.moved.borrow().rejection.is_some()
    }

    pub(crate) fn close(&self) {
        self.moved.send_modify(|moved| moved.closed = true);
    }

    pub(crate) async fn answer(&self, ask: SetupAsk) -> Option<SetupAnswer> {
        let heard = match ask {
            SetupAsk::Watch(asked) => self.watched(asked).await,
            SetupAsk::WatchAt { level, watching } => {
                let shown = self.watched(watching).await;
                shown.and_then(|setup| setup.at(level).ok_or_else(|| OLDER_APP.to_owned()))
            }
            SetupAsk::Answer(reply) => self.heard(Said::Reply(reply), None),
            SetupAsk::Keyed(key) => self.heard(Said::Keyed(key), None),
            SetupAsk::Signed(signed) => self.heard(Said::Signed(signed.proof), Some(signed.body)),
            SetupAsk::Restart => self.heard(Said::Restart, None),
            SetupAsk::Name(named) => self.heard(Said::Name(named), None),
            SetupAsk::Begin(_) | SetupAsk::AddModel(_) => Err(UNSIGNED.to_owned()),
            SetupAsk::OpenDesk => self.heard(Said::OpenDesk, None),
            SetupAsk::Join(_)
            | SetupAsk::Catalog
            | SetupAsk::Onboarding(_)
            | SetupAsk::Shapes(_) => return None,
        };
        Some(heard.map_or_else(SetupAnswer::Refused, SetupAnswer::State))
    }

    pub(crate) async fn named(&self, node: Vec<u8>) -> Result<Named, String> {
        let waiting = Waiting::Details {
            level: setup::LEVEL,
            node,
        };
        let Said::Name(named) = self.ask(waiting).await? else {
            return Err("the founder did not send the founding names".to_owned());
        };
        Ok(shown::named(named))
    }

    async fn recovery(&self, why: String, node: Vec<u8>) -> Result<Option<Action>, String> {
        match self.ask(Waiting::Stopped { why, node }).await? {
            Said::Restart => Ok(Some(Action::Retry)),
            Said::OpenDesk => Ok(None),
            Said::Reply(_) | Said::Keyed(_) | Said::Signed(_) | Said::Name(_) => {
                Err("the founder did not choose how to continue".to_owned())
            }
        }
    }

    pub(crate) async fn restarted(&self, why: String) {
        let _restart = self.ask(Waiting::Failed(why)).await;
    }

    async fn watched(&self, asked: Watching) -> Result<Setup, String> {
        let mut moved = self.moved.subscribe();
        let this_founding = asked.founding == self.founding;
        if this_founding {
            let _moved = moved
                .wait_for(|now| now.closed || now.seen != asked.seen)
                .await;
        }
        if let Some(why) = moved.borrow().rejection.clone() {
            return Err(why);
        }
        Ok(self.locked().shown())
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
            Said::OpenDesk => Doing::new("Opening the desk", "Leaving setup"),
            Said::Restart | Said::Name(_) => {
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
        Waiting::Details { .. } => takes_names(waiting, said),
        Waiting::Stopped { .. } => takes_recovery(waiting, said),
    }
}

fn takes_names(waiting: &Waiting, said: &Said) -> Result<(), String> {
    let Said::Name(_) = said else {
        return refused(waiting, said);
    };
    Ok(())
}

fn takes_recovery(waiting: &Waiting, said: &Said) -> Result<(), String> {
    match said {
        Said::Restart | Said::OpenDesk => Ok(()),
        Said::Reply(_) | Said::Keyed(_) | Said::Signed(_) | Said::Name(_) => refused(waiting, said),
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
        Waiting::Failed(_) | Waiting::Stopped { .. } => "stopped",
        Waiting::Details { .. } => "waiting for the founding details",
    };
    Err(format!(
        "this founding is {doing} and takes no {}",
        said.name()
    ))
}

pub(crate) enum Opening {
    Interview(Start),
    Build(Build),
    Opened(Opened),
}

pub(crate) async fn run<H: Host>(
    founder: &Founder,
    host: &H,
    opening: Opening,
) -> Result<Ended, String> {
    run_with(founder, host, opening, host.procedure()?).await
}

pub(crate) async fn run_with<H: Host>(
    founder: &Founder,
    host: &H,
    opening: Opening,
    procedure: H::Procedure,
) -> Result<Ended, String> {
    let (key, named, answer) = match opening {
        Opening::Interview(start) => {
            let key = start.founded.as_ref().map(|made| Key {
                founded: made.found.founded,
                founder: made.found.founder.clone(),
            });
            (key, None, Answer::Start(start))
        }
        Opening::Build(build) => {
            let key = build.created.as_ref().map(|made| made.key.clone());
            (key, None, Answer::Build(build))
        }
        Opening::Opened(mut opened) => {
            opened.named.level = procedure.level();
            let key = opened.created.as_ref().map(|made| made.key.clone());
            let named = opened.created.is_none().then(|| opened.named.clone());
            (key, named, Answer::Opened(opened))
        }
    };
    let before_genesis = named.is_some();
    let ended = Run {
        founder,
        host,
        key,
        named,
    }
    .ended(procedure, answer)
    .await?;
    let premature = before_genesis && !matches!(ended, Ended::Found { .. });
    if premature {
        return Err("The procedure finished without creating a network.".into());
    }
    if let Ended::Done = ended {
        let progress = founder.locked().setup.progress.clone();
        founder.show(progress, Waiting::Done);
    }
    Ok(ended)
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
        Request::Found(_) | Request::Create { .. } => {
            Doing::new("Founding the network", "Writing the first block")
        }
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
        Request::Failed(_) | Request::Recover(_) => {
            Doing::new("The founding's procedure", "It stopped the founding")
        }
        Request::Random { .. } => Doing::new("Drawing random bytes", "Secrets a step seals"),
        Request::Lane { lane, .. } => {
            Doing::new("Asking a node", format!("A call on the lane {lane}"))
        }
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
    named: Option<Named>,
}

fn creation(network: String, result: Result<Option<String>, String>) -> Turn {
    match result {
        Ok(halo) => Turn::Ended(Ended::Found { network, halo }),
        Err(why) => Turn::Answer(Answer::Genesis(Err(why))),
    }
}

impl<H: Host> Run<'_, H> {
    async fn ended(
        mut self,
        mut procedure: H::Procedure,
        mut answer: Answer,
    ) -> Result<Ended, String> {
        loop {
            let next = procedure.next(&answer)?;
            let progress = next.progress.into_iter().map(shown::step).collect();
            self.founder.working(progress, doing_of(&next.request));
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
            Request::Found(found) => self.interviewed(found).await,
            Request::Create { picked, params } => self.create(&picked, params).await,
            Request::Put { kind, blobs } => self.put(&kind, blobs).await,
            Request::NodeConsent {
                account,
                generation,
                expires_at,
            } => self.consent(account, generation, expires_at),
            Request::Done => Ok(Turn::Ended(Ended::Done)),
            Request::Recover(why) => Ok(Turn::Ended(Ended::Recover(why))),
            Request::Failed(why) => Err(why),
            Request::Read { path, offset, len } => self.read(&path, offset, len),
            Request::Written { program, after } => self.written(&program, after).await,
            Request::Random { len } => Ok(Turn::Answer(Answer::Random(self.host.random(len)))),
            Request::Lane { node, lane, body } => {
                let laned = self.host.lane(node, lane, body).await;
                Ok(Turn::Answer(Answer::Laned(laned)))
            }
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
        let waiting = Waiting::Input(shown::input(input));
        let Said::Reply(reply) = self.founder.ask(waiting).await? else {
            return Err("the founder answered a question with something else".to_owned());
        };
        Ok(Turn::Answer(Answer::Answered(shown::reply(reply))))
    }

    async fn keyed(&mut self, network: String) -> Result<Turn, String> {
        let mismatched = self
            .named
            .as_ref()
            .is_some_and(|named| named.network != network);
        if mismatched {
            return Err("the procedure requested a key for another network".to_owned());
        }
        let founded = self.host.now();
        let Said::Keyed(founder) = self.founder.ask(Waiting::Key { network, founded }).await?
        else {
            return Err("the founder answered the key with something else".to_owned());
        };
        let key = Key { founded, founder };
        self.key = Some(key.clone());
        Ok(Turn::Answer(Answer::Keyed(key)))
    }

    async fn interviewed(&self, found: Found) -> Result<Turn, String> {
        let keyed = self
            .key
            .as_ref()
            .is_some_and(|key| key.founded == found.founded && key.founder == found.founder);
        let interview = self.named.is_none() && keyed;
        if !interview {
            return Err("This interview does not match the founder's key and time.".into());
        }
        let result = self
            .host
            .create(Recorded::Found(found.clone()), &found.picked, found.params)
            .await;
        Ok(creation(found.network, result))
    }

    async fn create(
        &self,
        picked: &[String],
        params: Vec<(String, Vec<u8>)>,
    ) -> Result<Turn, String> {
        let named = self.named.as_ref().ok_or("the founding needs its names")?;
        let key = self
            .key
            .as_ref()
            .ok_or("the founding needs the founder's key")?;
        let input = Recorded::Opened {
            named: named.clone(),
            key: key.clone(),
        };
        let result = self.host.create(input, picked, params).await;
        Ok(creation(named.network.clone(), result))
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
