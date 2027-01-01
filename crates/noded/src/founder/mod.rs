//! A pack's founding.wasm run by this node: the procedure names what it needs next, the node does
//! what is its own, and what needs the founder waits on the setup wire until the founder answers.

mod chain;
pub(crate) mod channel;
mod shown;
mod wasm;
pub(crate) mod words;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::founding::{
    Action, Answer, Blob, Build, Consent, GENESIS_LEVEL, Input, Key, LANGUAGES_LEVEL, Named,
    Opened, Request, Start,
};
use abi::{BlobId, Outcome, Refusal, Scheme};
use blob::contract::{Entry, Op};
use keyscheme::KeyScheme;
use node::{Body, Frame};
use tokio::sync::{oneshot, watch};

use crate::wire::setup::{
    self, Progress, Said, Setup, SetupAnswer, SetupAsk, Step, Waiting, Watching,
};

pub(crate) use chain::{Node, Open};
pub(crate) use wasm::Wasm;

use words::{Both, Phrase, Tongue, fault, phrase};

pub(crate) trait Procedure: Send {
    fn level(&self) -> u32;
    fn next(&mut self, answer: &Answer) -> Result<abi::founding::Next, Phrase>;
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

    fn procedure(&self) -> Result<Self::Procedure, Phrase>;
    fn now(&self) -> u64;
    fn blobs(&self) -> &str;
    fn pack(&self, path: &str) -> Result<Vec<u8>, String>;
    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Option<Vec<u8>>, String>;
    fn codes(&self, entries: &[Entry]) -> Result<Vec<Vec<u8>>, String>;
    fn consent(&self, account: u64, generation: u64, expires_at: u64) -> Result<Consent, String>;
    fn create(
        &self,
        named: Named,
        languages: &[String],
        key: Key,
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
        founder: &Key,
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
    rejection: Option<Phrase>,
}

/// What the founder said, and the languages of the app they said it from.
struct Heard {
    said: Said,
    languages: Vec<String>,
}

struct Shared {
    standing: Watching,
    progress: Vec<Step>,
    waiting: Both<Waiting>,
    first: Doing,
    doing: Doing,
    asked: Option<oneshot::Sender<Heard>>,
}

/// What a step the node names itself is called, and what it says now.
pub(crate) type Naming = (Both<&'static str>, Both<&'static str>);

#[derive(Clone)]
struct Doing {
    title: Phrase,
    caption: Phrase,
}

impl Doing {
    fn new(title: impl Into<Phrase>, caption: impl Into<Phrase>) -> Doing {
        Doing {
            title: title.into(),
            caption: caption.into(),
        }
    }

    fn step(&self, progress: Progress, tongue: Tongue) -> Step {
        let caption = match progress {
            Progress::Failed => String::new(),
            Progress::Waiting | Progress::Running | Progress::Done => {
                self.caption.of(tongue).clone()
            }
        };
        Step {
            title: self.title.of(tongue).clone(),
            caption,
            progress,
            about: String::new(),
            parts: Vec::new(),
        }
    }
}

impl Shared {
    fn shown(&self, tongue: Tongue) -> Setup {
        let mut setup = Setup {
            founding: self.standing.founding,
            seen: self.standing.seen,
            progress: self.progress.clone(),
            waiting: self.waiting.of(tongue).clone(),
        };
        let standing = match setup.waiting {
            Waiting::Working | Waiting::Sign { .. } => Progress::Running,
            Waiting::Failed(_) | Waiting::Stopped { .. } => Progress::Failed,
            Waiting::Details { .. } | Waiting::Input(_) | Waiting::Key { .. } | Waiting::Done => {
                return setup;
            }
        };
        let named = setup.progress.iter().any(|step| step.progress == standing);
        if !named {
            setup.progress.push(self.doing.step(standing, tongue));
        }
        setup
    }
}

fn name(said: &Said) -> Both<&'static str> {
    match said {
        Said::Reply(_) => Both::new("answer", "답"),
        Said::Keyed { .. } => Both::new("account key", "계정 키"),
        Said::Signed(_) => Both::new("approval", "승인"),
        Said::Restart => Both::new("restart", "다시 시작"),
        Said::Name(_) => Both::new("names", "워크스페이스 이름과 내 이름"),
        Said::OpenDesk => Both::new("request to open the desk", "데스크 열기"),
    }
}

pub(crate) const ALREADY_CREATED: &str = "A workspace has already been created here.";

const OLDER_APP: Both<&str> = Both::new(
    "Update the app to continue setup.",
    "설정을 계속하려면 앱을 업데이트하세요.",
);

const PASSED: Both<&str> = Both::new(
    "Setup has moved on. Please answer the current question.",
    "이 답을 묻던 단계는 이미 지나갔습니다. 지금 묻는 것에 답해 주세요.",
);

const OLDER_PACK: Both<&str> = Both::new(
    "The setup files are too old. Install the files that came with this version of Ducktape.",
    "설정 파일이 너무 오래되었습니다. 이 버전의 Ducktape와 함께 나온 파일을 설치하세요.",
);

const ONE_QUESTION_AT_A_TIME: Both<&str> = Both::new(
    "These files use an older setup process. Install the files that came with this version of Ducktape.",
    "받은 파일은 예전 설정 방식으로만 작동합니다. 이 버전의 Ducktape와 함께 나온 파일을 설치하세요.",
);

/// Whether a new founding starts from a pack whose procedure speaks `level`. One newer than this node
/// does not load at all (`Wasm::load`).
pub(crate) fn starts(level: u32) -> Result<(), Phrase> {
    match level < GENESIS_LEVEL {
        true => Err(OLDER_PACK.into()),
        false => Ok(()),
    }
}

pub(crate) fn watch_refusal(ask: &SetupAsk) -> Option<SetupAnswer> {
    match ask {
        SetupAsk::Watch { level, .. } | SetupAsk::WatchFor { level, .. }
            if *level < setup::FIRST_LEVEL =>
        {
            let tongue = Tongue::among(&ask.languages());
            Some(SetupAnswer::Refused((*OLDER_APP.of(tongue)).to_owned()))
        }
        _ => None,
    }
}

impl Founder {
    pub(crate) fn new(founding: u64, (title, caption): Naming) -> Founder {
        let first = Doing::new(title, caption);
        let moved = Moved {
            seen: 0,
            closed: false,
            rejection: None,
        };
        Founder {
            founding,
            shared: Mutex::new(Shared {
                standing: Watching { founding, seen: 0 },
                progress: Vec::new(),
                waiting: Both::as_is(Waiting::Working),
                doing: first.clone(),
                first,
                asked: None,
            }),
            moved: watch::channel(moved).0,
        }
    }

    pub(crate) fn rejected(&self, why: Phrase) {
        self.moved.send_modify(|moved| {
            moved.closed = true;
            moved.rejection = Some(why);
        });
    }

    pub(crate) fn follows(&self, ask: &SetupAsk) -> bool {
        let (SetupAsk::Watch { watching, .. } | SetupAsk::WatchFor { watching, .. }) = ask else {
            return false;
        };
        self.founding == watching.founding && self.moved.borrow().rejection.is_some()
    }

    pub(crate) fn close(&self) {
        self.moved.send_modify(|moved| moved.closed = true);
    }

    pub(crate) async fn answer(&self, ask: SetupAsk) -> Option<SetupAnswer> {
        let languages = ask.languages();
        let tongue = Tongue::among(&languages);
        let level = ask.level();
        let heard = match ask {
            SetupAsk::Watch { watching, .. } | SetupAsk::WatchFor { watching, .. } => {
                self.watched(watching, tongue).await
            }
            SetupAsk::Say { at, said } | SetupAsk::SayFor { at, said, .. } => {
                self.heard(at, Heard { said, languages }, tongue)
            }
            SetupAsk::Join(_)
            | SetupAsk::Catalog
            | SetupAsk::Onboarding(_)
            | SetupAsk::Shapes(_) => return None,
        };
        let shown = heard.and_then(|setup| setup.at(level).ok_or_else(|| OLDER_APP.into()));
        let refused = |why: Phrase| SetupAnswer::Refused(why.of(tongue).clone());
        Some(shown.unwrap_or_else(refused))
    }

    /// The names the founder sent, and the languages of the app they were sent from.
    pub(crate) async fn named(&self, node: Vec<u8>) -> Result<(Named, Vec<String>), String> {
        let waiting = Waiting::Details {
            level: setup::LEVEL,
            node,
        };
        let Heard { said, languages } = self.asking(Both::as_is(waiting)).await?;
        let Said::Name(named) = said else {
            return Err("the app did not send the workspace name and your name".to_owned());
        };
        Ok((shown::named(named), languages))
    }

    async fn recovery(&self, why: String, node: Vec<u8>) -> Result<Option<Action>, String> {
        match self.ask(Waiting::Stopped { why, node }).await? {
            Said::Restart => Ok(Some(Action::Retry)),
            Said::OpenDesk => Ok(None),
            Said::Reply(_) | Said::Keyed { .. } | Said::Signed(_) | Said::Name(_) => {
                Err("no choice was made about how to continue".to_owned())
            }
        }
    }

    pub(crate) async fn restarted(&self, why: Phrase) {
        let failed = Both::each(|tongue| Waiting::Failed(why.of(tongue).clone()));
        let _restart = self.asking(failed).await;
    }

    async fn watched(&self, asked: Watching, tongue: Tongue) -> Result<Setup, Phrase> {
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
        Ok(self.locked().shown(tongue))
    }

    fn heard(&self, at: Watching, heard: Heard, tongue: Tongue) -> Result<Setup, Phrase> {
        let mut shared = self.locked();
        let stands = shared.standing == at;
        if !stands {
            return Err(PASSED.into());
        }
        takes(shared.waiting.of(tongue), &heard.said)?;
        let asked = shared.asked.take().ok_or_else(|| {
            phrase(
                "Setup is not waiting for an answer.",
                "지금은 답을 기다리는 질문이 없습니다.",
            )
        })?;
        let doing = match &heard.said {
            Said::Reply(_) => Doing::new(
                Both::new("Your answer", "내 답"),
                Both::new(
                    "Continuing setup with your answer",
                    "이 답으로 설정을 계속하는 중",
                ),
            ),
            Said::Keyed { .. } => Doing::new(
                Both::new("Your account key", "내 계정 키"),
                Both::new("Using it to finish setup", "이 키로 설정을 계속하는 중"),
            ),
            Said::Signed(_) => Doing::new(
                Both::new("Saving changes", "변경 사항을 저장하는 중"),
                Both::new(
                    "Waiting for the workspace to save your change",
                    "워크스페이스에 변경 사항이 저장될 때까지 기다리는 중",
                ),
            ),
            Said::OpenDesk => Doing::new(
                Both::new("Opening the desk", "데스크를 여는 중"),
                Both::new("Leaving setup", "설정을 마치는 중"),
            ),
            Said::Restart | Said::Name(_) => {
                shared.progress = Vec::new();
                shared.first.clone()
            }
        };
        shared.doing = doing;
        asked.send(heard).ok();
        shared.waiting = Both::as_is(Waiting::Working);
        self.moved(&mut shared);
        Ok(shared.shown(tongue))
    }

    fn done(&self) {
        let mut shared = self.locked();
        shared.waiting = Both::as_is(Waiting::Done);
        shared.asked = None;
        self.moved(&mut shared);
    }

    pub(crate) async fn first_step<T, E>(
        &self,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let first = self.locked().first.clone();
        self.working(Vec::new(), first);
        work.await
    }

    pub(crate) fn told(&self, caption: Phrase) {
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
        shared.progress = progress;
        shared.waiting = Both::as_is(Waiting::Working);
        shared.asked = None;
        self.moved(&mut shared);
    }

    async fn ask(&self, waiting: Waiting) -> Result<Said, String> {
        let heard = self.asking(Both::as_is(waiting)).await?;
        Ok(heard.said)
    }

    async fn asking(&self, waiting: Both<Waiting>) -> Result<Heard, String> {
        let (asked, heard) = oneshot::channel();
        {
            let mut shared = self.locked();
            shared.waiting = waiting;
            shared.asked = Some(asked);
            self.moved(&mut shared);
        }
        heard
            .await
            .map_err(|_| "setup stopped waiting before your answer arrived".to_owned())
    }

    fn moved(&self, shared: &mut Shared) {
        shared.standing.seen += 1;
        let seen = shared.standing.seen;
        self.moved.send_modify(|moved| moved.seen = seen);
    }

    fn locked(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn takes(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    match waiting {
        Waiting::Working => refused(waiting, said),
        Waiting::Input(_) => takes_reply(waiting, said),
        Waiting::Key { .. } => takes_key(waiting, said),
        Waiting::Sign { .. } => takes_signature(waiting, said),
        Waiting::Done => refused(waiting, said),
        Waiting::Failed(_) => takes_restart(waiting, said),
        Waiting::Details { .. } => takes_names(waiting, said),
        Waiting::Stopped { .. } => takes_recovery(waiting, said),
    }
}

fn takes_names(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    let Said::Name(named) = said else {
        return refused(waiting, said);
    };
    ducklink::network_label(&named.network).map_err(|_| {
        phrase(
            format!("Enter a workspace name using only lowercase letters (a–z), digits and hyphens. You entered `{}`.", named.network),
            format!(
                "워크스페이스 이름에는 영문 소문자, 숫자, -만 쓸 수 있습니다: `{}`",
                named.network
            ),
        )
    })
}

fn takes_recovery(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    match said {
        Said::Restart | Said::OpenDesk => Ok(()),
        Said::Reply(_) | Said::Keyed { .. } | Said::Signed(_) | Said::Name(_) => {
            refused(waiting, said)
        }
    }
}

fn takes_reply(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    let Said::Reply(_) = said else {
        return refused(waiting, said);
    };
    Ok(())
}

fn takes_key(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    let Said::Keyed { scheme, key } = said else {
        return refused(waiting, said);
    };
    let is_a_key_of_its_scheme =
        KeyScheme::from_scheme(*scheme).is_some_and(|scheme| scheme.pubkey_wellformed(key));
    if !is_a_key_of_its_scheme {
        return Err(phrase(
            "The account key does not match its format.",
            "계정 키가 지정된 형식에 맞지 않습니다.",
        ));
    }
    Ok(())
}

fn takes_signature(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    let Said::Signed(_) = said else {
        return refused(waiting, said);
    };
    Ok(())
}

fn takes_restart(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    let Said::Restart = said else {
        return refused(waiting, said);
    };
    Ok(())
}

fn refused(waiting: &Waiting, said: &Said) -> Result<(), Phrase> {
    let doing = match waiting {
        Waiting::Working => Both::new("working", "일하는 중"),
        Waiting::Input(_) => Both::new("waiting for an answer", "질문의 답을 기다리는 중"),
        Waiting::Key { .. } => Both::new("waiting for your account key", "계정 키를 기다리는 중"),
        Waiting::Sign { .. } => Both::new(
            "waiting for your device to approve a change",
            "기기에서 승인을 기다리는 중",
        ),
        Waiting::Done => Both::new("done", "다 끝난 상태"),
        Waiting::Failed(_) | Waiting::Stopped { .. } => Both::new("stopped", "멈춘 상태"),
        Waiting::Details { .. } => Both::new("waiting for the names", "이름을 기다리는 중"),
    };
    let taken = name(said);
    let (english, korean) = (Tongue::English, Tongue::Korean);
    Err(phrase(
        format!(
            "Setup is {} and cannot accept this response ({}).",
            doing.of(english),
            taken.of(english)
        ),
        format!(
            "지금은 {}입니다. 보낸 것({})은 받지 않습니다.",
            doing.of(korean),
            taken.of(korean)
        ),
    ))
}

pub(crate) enum Opening {
    Interview(Start),
    Build(Build),
    Opened {
        opened: Opened,
        languages: Vec<String>,
    },
}

pub(crate) const NO_NETWORK: Both<&str> = Both::new(
    "Setup ended without creating a workspace.",
    "워크스페이스를 만들지 못한 채 설정이 끝났습니다.",
);

/// Words from inside the node or the procedure, which a founder can only pass on.
fn unfinished(why: String) -> Phrase {
    fault("이 단계를 마치지 못했습니다", why)
}

pub(crate) async fn run<H: Host>(
    founder: &Founder,
    host: &H,
    opening: Opening,
) -> Result<Ended, Phrase> {
    let procedure = host.procedure()?;
    run_with(founder, host, opening, procedure).await
}

pub(crate) async fn run_with<H: Host>(
    founder: &Founder,
    host: &H,
    opening: Opening,
    procedure: H::Procedure,
) -> Result<Ended, Phrase> {
    let (key, begun, answer) = match opening {
        Opening::Interview(start) => {
            let key = start.founded.as_ref().map(|made| Key {
                founded: made.found.founded,
                scheme: Scheme::Ed25519,
                founder: made.found.founder.clone(),
            });
            (key, None, Answer::Start(start))
        }
        Opening::Build(build) => {
            let key = build.created.as_ref().map(|made| made.key.clone());
            (key, None, Answer::Build(build))
        }
        Opening::Opened {
            mut opened,
            languages,
        } => {
            let level = procedure.level();
            opened.named.level = level;
            let key = opened.created.as_ref().map(|made| made.key.clone());
            let begins = opened.created.is_none();
            let begun = begins.then(|| (opened.named.clone(), languages.clone()));
            let answer = match level >= LANGUAGES_LEVEL {
                true => Answer::OpenedFor { opened, languages },
                false => Answer::Opened(opened),
            };
            (key, begun, answer)
        }
    };
    let before_genesis = begun.is_some();
    let ended = Run {
        founder,
        host,
        key,
        begun,
    }
    .ended(procedure, answer)
    .await?;
    let premature = before_genesis && !matches!(ended, Ended::Found { .. });
    if premature {
        return Err(NO_NETWORK.into());
    }
    if let Ended::Done = ended {
        founder.done();
    }
    Ok(ended)
}

fn doing_of(request: &Request) -> Doing {
    match request {
        Request::Query { program, .. } => Doing::new(
            Both::new("Checking the workspace", "워크스페이스를 확인하는 중"),
            phrase(
                format!("Reading from {program}"),
                format!("{program}에 묻는 중"),
            ),
        ),
        Request::Send { program, .. } => Doing::new(
            Both::new("Saving changes", "변경 사항을 저장하는 중"),
            phrase(
                format!("Sending a change to {program}"),
                format!("{program}에 변경 사항을 보내는 중"),
            ),
        ),
        Request::Put { kind, .. } => Doing::new(
            Both::new("Saving files", "파일을 저장하는 중"),
            phrase(
                format!("Saving setup files ({kind})"),
                format!("설정에 필요한 파일({kind})을 저장하는 중"),
            ),
        ),
        Request::Found(_) | Request::Create { .. } => Doing::new(
            Both::new("Creating your workspace", "워크스페이스를 만드는 중"),
            Both::new("Saving the initial settings", "처음 설정을 저장하는 중"),
        ),
        Request::Written { program, .. } => Doing::new(
            Both::new("Waiting for changes", "변경을 기다리는 중"),
            phrase(
                format!("Waiting for {program} to save changes"),
                format!("{program}에서 변경 사항을 저장할 때까지 기다리는 중"),
            ),
        ),
        Request::Read { path, .. } => Doing::new(
            Both::new("Reading setup files", "설정 파일을 읽는 중"),
            phrase(format!("Reading {path}"), format!("{path} 읽는 중")),
        ),
        Request::NodeConsent { .. } => Doing::new(
            Both::new("Connecting the computer", "컴퓨터를 연결하는 중"),
            Both::new(
                "Confirming this computer can be linked to your account",
                "이 컴퓨터를 내 계정에 연결할 수 있는지 확인하는 중",
            ),
        ),
        Request::Ask(input) => Doing::new(
            Both::as_is(input.title.clone()),
            Both::as_is(input.caption.clone()),
        ),
        Request::FounderKey { network } => Doing::new(
            Both::new("Your account key", "내 계정 키"),
            phrase(
                format!("Getting your account key for {network}"),
                format!("{network}에서 쓸 계정 키를 준비하는 중"),
            ),
        ),
        Request::Done => Doing::new(
            Both::new("Workspace ready", "워크스페이스가 준비되었습니다"),
            Both::new("Setup is complete", "설정을 마쳤습니다"),
        ),
        Request::Failed(_) | Request::Recover(_) => Doing::new(
            Both::new("Workspace setup", "워크스페이스 설정"),
            Both::new("Setup stopped", "설정이 중단되었습니다"),
        ),
        Request::Random { .. } => Doing::new(
            Both::new("Protecting private data", "비공개 정보를 보호하는 중"),
            Both::new("Preparing to encrypt it", "암호화를 준비하는 중"),
        ),
        Request::Lane { lane, .. } => Doing::new(
            Both::new("Contacting a computer", "컴퓨터에 연결하는 중"),
            phrase(format!("Using {lane}"), format!("{lane} 사용 중")),
        ),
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
    /// The names and languages of a founding whose network is still to be made.
    begun: Option<(Named, Vec<String>)>,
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
    ) -> Result<Ended, Phrase> {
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

    async fn turn(&mut self, request: Request) -> Result<Turn, Phrase> {
        let turned = match request {
            Request::Query { program, query } => self.query(&program, query).await,
            Request::Send { program, op } => self.send(&program, op).await,
            Request::Ask(input) => self.asked(input).await,
            Request::FounderKey { network } => self.keyed(network).await,
            Request::Found(_) => return Err(ONE_QUESTION_AT_A_TIME.into()),
            Request::Create { picked, params } => self.create(&picked, params).await,
            Request::Put { kind, blobs } => self.put(&kind, blobs).await,
            Request::NodeConsent {
                account,
                generation,
                expires_at,
            } => self.consent(account, generation, expires_at),
            Request::Done => Ok(Turn::Ended(Ended::Done)),
            Request::Recover(why) => Ok(Turn::Ended(Ended::Recover(why))),
            Request::Failed(said_by_the_pack) => return Err(Both::as_is(said_by_the_pack)),
            Request::Read { path, offset, len } => self.read(&path, offset, len),
            Request::Written { program, after } => self.written(&program, after).await,
            Request::Random { len } => Ok(Turn::Answer(Answer::Random(self.host.random(len)))),
            Request::Lane { node, lane, body } => {
                let laned = self.host.lane(node, lane, body).await;
                Ok(Turn::Answer(Answer::Laned(laned)))
            }
        };
        turned.map_err(unfinished)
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
        let founder = self.key.as_ref().ok_or_else(|| {
            "setup tried to save a change before creating your account key".to_owned()
        })?;
        loop {
            let body = self.host.body(program, op.clone(), founder).await?;
            let shown = abi::encode(&body);
            let Said::Signed(proof) = self.founder.ask(Waiting::Sign { body: shown }).await? else {
                return Err("the app did not send the requested approval".to_owned());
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
            return Err("the app did not answer the question".to_owned());
        };
        Ok(Turn::Answer(Answer::Answered(shown::reply(reply))))
    }

    async fn keyed(&mut self, network: String) -> Result<Turn, String> {
        let mismatched = self
            .begun
            .as_ref()
            .is_some_and(|(named, _)| named.network != network);
        if mismatched {
            return Err("setup requested an account key for another workspace".to_owned());
        }
        let founded = self.host.now();
        let Said::Keyed {
            scheme,
            key: founder,
        } = self.founder.ask(Waiting::Key { network, founded }).await?
        else {
            return Err("the app did not send the requested account key".to_owned());
        };
        let key = Key {
            founded,
            scheme,
            founder,
        };
        self.key = Some(key.clone());
        Ok(Turn::Answer(Answer::Keyed(key)))
    }

    async fn create(
        &self,
        picked: &[String],
        params: Vec<(String, Vec<u8>)>,
    ) -> Result<Turn, String> {
        let (named, languages) = self
            .begun
            .as_ref()
            .ok_or("setup needs the workspace name and your name")?;
        let key = self.key.as_ref().ok_or("setup needs your account key")?;
        let created = self
            .host
            .create(named.clone(), languages, key.clone(), picked, params);
        let result = created.await;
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
