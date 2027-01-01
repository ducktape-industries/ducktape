use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use abi::chain::Tip;
use abi::founding::{
    Action, Answer, Blob, Consent, GENESIS_LEVEL, Input, InputKind, KINDS_LEVEL, Key,
    LANGUAGES_LEVEL, LEVEL, Named, Next, Opened, PARTS_LEVEL, Request, SCHEME_LEVEL, Start,
};
use abi::open::{Later, Open};
use abi::{Outcome, Scheme};
use blob::contract::{Entry, Op};
use node::{Body, Frame};

use super::chain::Written;
use super::words::{Both, Phrase, Tongue, phrase};
use super::{Ended, Founder, Host, Landed, Naming, Opening, Procedure};
use crate::wire::setup::{
    self, Progress, Reply, Said, Setup, SetupAnswer, SetupAsk, Step, Waiting, Watching,
};

const FOUNDING: u64 = 11;

struct Script {
    requests: VecDeque<Request>,
    heard: Arc<Mutex<Vec<Answer>>>,
    silent: bool,
    level: u32,
}

impl Procedure for Script {
    fn level(&self) -> u32 {
        self.level
    }

    fn next(&mut self, answer: &Answer) -> Result<Next, Phrase> {
        use abi::founding::{Progress, Step};
        self.heard.lock().unwrap().push(answer.clone());
        let ran_out = || super::unfinished("the script ran out".to_owned());
        let request = self.requests.pop_front().ok_or_else(ran_out)?;
        let step = Step {
            title: "Founding".to_owned(),
            caption: String::new(),
            progress: Progress::Running,
            about: String::new(),
            parts: Vec::new(),
        };
        let progress = match self.silent {
            true => Vec::new(),
            false => vec![step],
        };
        Ok(Next { progress, request })
    }
}

struct Fake {
    level: u32,
    scripts: Mutex<VecDeque<Vec<Request>>>,
    heard: Arc<Mutex<Vec<Answer>>>,
    landings: Mutex<VecDeque<Landed>>,
    landed: Mutex<Vec<(Frame, Vec<Vec<u8>>)>>,
    bodies: Mutex<u64>,
    founded: Mutex<Vec<(Named, Vec<String>, Key)>>,
    held: Mutex<Vec<u64>>,
    holding: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    asked_held: tokio::sync::Notify,
    silent: bool,
}

impl Default for Fake {
    fn default() -> Fake {
        Fake {
            level: LEVEL,
            scripts: Mutex::default(),
            heard: Arc::default(),
            landings: Mutex::default(),
            landed: Mutex::default(),
            bodies: Mutex::default(),
            founded: Mutex::default(),
            held: Mutex::default(),
            holding: Mutex::default(),
            asked_held: tokio::sync::Notify::new(),
            silent: false,
        }
    }
}

impl Fake {
    fn running(scripts: Vec<Vec<Request>>) -> Arc<Fake> {
        Arc::new(Fake {
            scripts: Mutex::new(scripts.into()),
            ..Fake::default()
        })
    }

    fn silent(scripts: Vec<Vec<Request>>) -> Arc<Fake> {
        Arc::new(Fake {
            scripts: Mutex::new(scripts.into()),
            silent: true,
            ..Fake::default()
        })
    }

    fn heard(&self) -> Vec<Answer> {
        self.heard.lock().unwrap().clone()
    }
}

impl Host for Fake {
    type Procedure = Script;

    fn procedure(&self) -> Result<Script, Phrase> {
        let requests = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .expect("a script is left");
        Ok(Script {
            requests: requests.into(),
            heard: self.heard.clone(),
            silent: self.silent,
            level: self.level,
        })
    }

    fn now(&self) -> u64 {
        7
    }

    fn blobs(&self) -> &str {
        "blobs"
    }

    fn pack(&self, path: &str) -> Result<Vec<u8>, String> {
        Err(format!("the pack holds no {path}"))
    }

    fn read(&self, _path: &str, _offset: u64, _len: u64) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }

    fn codes(&self, _entries: &[Entry]) -> Result<Vec<Vec<u8>>, String> {
        Ok(Vec::new())
    }

    fn consent(
        &self,
        _account: u64,
        _generation: u64,
        _expires_at: u64,
    ) -> Result<Consent, String> {
        Ok(Consent {
            key: vec![1],
            proof: vec![2],
        })
    }

    async fn create(
        &self,
        named: Named,
        languages: &[String],
        key: Key,
        _picked: &[String],
        _params: Vec<(String, Vec<u8>)>,
    ) -> Result<Option<String>, String> {
        let founded = (named, languages.to_vec(), key);
        self.founded.lock().unwrap().push(founded);
        Ok(None)
    }

    async fn query(
        &self,
        _program: &str,
        _query: Vec<u8>,
    ) -> Result<Result<Vec<u8>, abi::Refusal>, String> {
        Ok(Ok(vec![9]))
    }

    async fn written(&self, _program: &str, after: u64) -> Result<u64, String> {
        Ok(after + 1)
    }

    fn random(&self, len: u32) -> Vec<u8> {
        vec![7; len as usize]
    }

    async fn lane(&self, node: Vec<u8>, lane: String, body: Vec<u8>) -> Result<Vec<u8>, String> {
        Ok([node, lane.into_bytes(), body].concat())
    }

    async fn held(&self, bundle: u64) -> Result<(), String> {
        self.held.lock().unwrap().push(bundle);
        let holding = self.holding.lock().unwrap().take();
        self.asked_held.notify_one();
        match holding {
            Some(holding) => holding
                .await
                .map_err(|_| "the bundle was never held".to_owned()),
            None => Ok(()),
        }
    }

    async fn body(&self, program: &str, op: Vec<u8>, founder: &Key) -> Result<Body, String> {
        let mut bodies = self.bodies.lock().unwrap();
        *bodies += 1;
        Ok(Body {
            scheme: founder.scheme,
            signer: founder.founder.clone(),
            network: b"net".to_vec(),
            anchor: Tip {
                height: *bodies,
                id: [0; 32],
            },
            salt: Some(*bodies),
            target: program.to_owned(),
            payload: op,
            client: None,
        })
    }

    async fn land(&self, frame: Frame, framed: Vec<Vec<u8>>) -> Result<Landed, String> {
        self.landed.lock().unwrap().push((frame, framed));
        let landing = self.landings.lock().unwrap().pop_front();
        Ok(landing.unwrap_or(Landed::Outcome(Outcome::Applied { output: Vec::new() })))
    }
}

async fn run(founder: &Founder, fake: &Fake, start: Start) -> Result<Ended, Phrase> {
    super::run(founder, fake, Opening::Interview(start)).await
}

fn started(
    founder: &Arc<Founder>,
    fake: &Arc<Fake>,
    start: Start,
) -> tokio::task::JoinHandle<Result<Ended, Phrase>> {
    let (founder, fake) = (founder.clone(), fake.clone());
    tokio::spawn(async move { run(&founder, &fake, start).await })
}

fn start() -> Start {
    Start {
        halo: vec!["198.51.100.7:4000".to_owned()],
        founded: None,
    }
}

fn input() -> Input {
    Input {
        title: "Name the network".to_owned(),
        caption: String::new(),
        kind: InputKind::Text {
            default: "pond".to_owned(),
        },
    }
}

fn watch(founding: u64, seen: u64) -> SetupAsk {
    SetupAsk::Watch {
        level: setup::LEVEL,
        watching: Watching { founding, seen },
    }
}

async fn asked(founder: &Founder, ask: SetupAsk) -> SetupAnswer {
    founder
        .answer(ask)
        .await
        .expect("the founder's asks are the founding's")
}

async fn moved(founder: &Founder, seen: u64) -> Setup {
    let SetupAnswer::Shown(setup) = asked(founder, watch(FOUNDING, seen)).await else {
        panic!("a watch answers the founding's state");
    };
    setup
}

async fn waiting(founder: &Founder, seen: &mut u64) -> Waiting {
    loop {
        let setup = moved(founder, *seen).await;
        *seen = setup.seen;
        let working = matches!(setup.waiting, Waiting::Working);
        if !working {
            return setup.waiting;
        }
    }
}

async fn said(founder: &Founder, said: Said) -> SetupAnswer {
    let at = founder.locked().standing;
    let reader = reader(Vec::new());
    asked(founder, SetupAsk::SayFor { at, said, reader }).await
}

fn opening(named: Named, languages: Vec<String>) -> Opening {
    let created = None;
    Opening::Opened {
        opened: Opened { named, created },
        languages,
    }
}

fn reader(languages: Vec<String>) -> Open<setup::Reader> {
    let level = Later(setup::LEVEL);
    Open::of(&setup::Reader { languages, level })
}

fn korean() -> Vec<String> {
    ["ko-KR", "en-US"].map(str::to_owned).to_vec()
}

fn keyed(key: Vec<u8>) -> Said {
    Said::Keyed {
        scheme: Scheme::Ed25519,
        key,
    }
}

fn body_of(waiting: &Waiting) -> (Vec<u8>, Body) {
    let Waiting::Sign { body } = waiting else {
        panic!("the founding waits on a signature, not {waiting:?}");
    };
    (body.clone(), abi::decode(body).unwrap())
}

#[tokio::test]
async fn a_founding_asks_the_founder_takes_their_key_and_signs_with_it() {
    let script = vec![
        Request::Ask(input()),
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Send {
            program: "chat".to_owned(),
            op: vec![1],
        },
        Request::Done,
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let running = started(&founder, &fake, start());
    let mut seen = 0;
    assert_eq!(
        waiting(&founder, &mut seen).await,
        Waiting::Input(super::shown::input(input()))
    );
    said(&founder, Said::Reply(Reply::Text("pond".to_owned()))).await;
    let keying = Waiting::Key {
        network: "pond".to_owned(),
        founded: 7,
    };
    assert_eq!(waiting(&founder, &mut seen).await, keying);
    said(&founder, keyed(vec![5; 32])).await;
    let (_, body) = body_of(&waiting(&founder, &mut seen).await);
    assert_eq!(
        (body.target.as_str(), body.signer.clone()),
        ("chat", vec![5; 32])
    );
    said(&founder, Said::Signed(vec![6])).await;
    assert_eq!(waiting(&founder, &mut seen).await, Waiting::Done);
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    let landed = fake.landed.lock().unwrap();
    assert_eq!(
        (landed[0].0.body.clone(), landed[0].0.proof.clone()),
        (body, vec![6])
    );
    let key = Key {
        founded: 7,
        scheme: Scheme::Ed25519,
        founder: vec![5; 32],
    };
    let answers = vec![
        Answer::Start(start()),
        Answer::Answered(abi::founding::Reply::Text("pond".to_owned())),
        Answer::Keyed(key),
        Answer::Sent(Outcome::Applied { output: Vec::new() }),
    ];
    assert_eq!(fake.heard(), answers);
}

#[tokio::test]
async fn a_frame_whose_anchor_aged_out_is_shown_again_over_a_fresh_anchor() {
    let script = vec![
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Send {
            program: "chat".to_owned(),
            op: vec![1],
        },
        Request::Done,
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    fake.landings.lock().unwrap().push_back(Landed::Stale);
    let running = started(&founder, &fake, start());
    let mut seen = 0;
    waiting(&founder, &mut seen).await;
    said(&founder, keyed(vec![5; 32])).await;
    let (first, aged) = body_of(&waiting(&founder, &mut seen).await);
    let aged_at = founder.locked().standing;
    said(&founder, Said::Signed(vec![6])).await;
    let (second, fresh) = body_of(&waiting(&founder, &mut seen).await);
    assert_ne!(first, second);
    assert!(aged.anchor.height < fresh.anchor.height);
    let stale = asked(
        &founder,
        SetupAsk::Say {
            at: aged_at,
            said: Said::Signed(vec![6]),
        },
    )
    .await;
    assert!(matches!(stale, SetupAnswer::Refused(_)));
    said(&founder, Said::Signed(vec![7])).await;
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    assert_eq!(fake.landed.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn an_mldsa_founder_signs_every_frame_and_the_procedure_hears_its_scheme() {
    let script = vec![
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Send {
            program: "chat".to_owned(),
            op: vec![1],
        },
        Request::Done,
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let running = started(&founder, &fake, start());
    let mut seen = 0;
    waiting(&founder, &mut seen).await;
    let public = mldsa::SigningKey::from_seed(&[5; mldsa::SEED_LEN]).public_key();
    let said_as = |scheme, key: &[u8]| Said::Keyed {
        scheme,
        key: key.to_vec(),
    };
    let misnamed = said(&founder, said_as(Scheme::Ed25519, &public)).await;
    assert!(matches!(misnamed, SetupAnswer::Refused(_)));
    said(&founder, said_as(Scheme::MlDsa65, &public)).await;
    let (_, body) = body_of(&waiting(&founder, &mut seen).await);
    assert_eq!(
        (body.scheme, body.signer.as_slice()),
        (Scheme::MlDsa65, &public[..])
    );
    said(&founder, Said::Signed(vec![6])).await;
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    let key = Key {
        founded: 7,
        scheme: Scheme::MlDsa65,
        founder: public.to_vec(),
    };
    assert_eq!(fake.heard()[1], Answer::Keyed(key));
}

#[test]
fn a_pack_before_schemes_is_handed_the_key_it_reads_and_refused_a_newer_one() {
    let keyed = |scheme| {
        Answer::Keyed(Key {
            founded: 5,
            scheme,
            founder: vec![7],
        })
    };
    let handed = |level, scheme| super::wasm::encoded(level, &keyed(scheme));
    let recorded = [4, 5, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 7];
    assert_eq!(
        handed(GENESIS_LEVEL, Scheme::Ed25519),
        Ok(recorded.to_vec())
    );
    let refused = handed(GENESIS_LEVEL, Scheme::MlDsa65).unwrap_err();
    assert!(refused.of(Tongue::English).contains("Update the programs"));
    assert!(
        refused
            .of(Tongue::Korean)
            .contains("프로그램을 업데이트한 뒤")
    );
    for scheme in [Scheme::Ed25519, Scheme::MlDsa65] {
        assert_eq!(
            handed(SCHEME_LEVEL, scheme),
            Ok(abi::encode(&keyed(scheme)))
        );
    }
    let created = abi::founding::Created {
        key: Key {
            founded: 5,
            scheme: Scheme::Ed25519,
            founder: vec![7],
        },
        genesis: abi::founding::Genesis {
            node: vec![1],
            halo: vec![2],
            read: Vec::new(),
        },
        action: Action::Retry,
    };
    let opened = Opened {
        named: both_names(),
        created: Some(Box::new(created)),
    };
    let whole = [
        vec![11],
        abi::encode(&both_names()),
        vec![1],
        recorded[1..].to_vec(),
        vec![1, 0, 0, 0, 1, 1, 0, 0, 0, 2, 0, 0, 0, 0, 1],
    ]
    .concat();
    let answer = Answer::Opened(opened);
    assert_eq!(super::wasm::encoded(GENESIS_LEVEL, &answer), Ok(whole));
}

#[tokio::test]
async fn the_founder_is_refused_what_the_founding_does_not_wait_on() {
    let script = vec![
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Ask(input()),
        Request::Done,
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let running = started(&founder, &fake, start());
    let mut seen = 0;
    waiting(&founder, &mut seen).await;
    let short = said(&founder, keyed(vec![5; 31])).await;
    assert!(matches!(short, SetupAnswer::Refused(_)));
    let answered = said(&founder, Said::Reply(Reply::Text("pond".to_owned()))).await;
    assert!(matches!(answered, SetupAnswer::Refused(_)));
    let restarted = said(&founder, Said::Restart).await;
    assert!(matches!(restarted, SetupAnswer::Refused(_)));
    said(&founder, keyed(vec![5; 32])).await;
    waiting(&founder, &mut seen).await;
    said(&founder, Said::Reply(Reply::Text("pond".to_owned()))).await;
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
}

#[tokio::test]
async fn a_put_lands_the_founders_blobs_put_and_answers_once_its_bundle_is_held() {
    let script = vec![
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Put {
            kind: "chunk".to_owned(),
            blobs: vec![Blob::Bytes(b"hi".to_vec())],
        },
        Request::Done,
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let bundle = 3_u64;
    let applied = Outcome::Applied {
        output: abi::encode(&bundle),
    };
    fake.landings
        .lock()
        .unwrap()
        .push_back(Landed::Outcome(applied));
    let (hold, holding) = tokio::sync::oneshot::channel();
    *fake.holding.lock().unwrap() = Some(holding);
    let running = started(&founder, &fake, start());
    let mut seen = 0;
    waiting(&founder, &mut seen).await;
    said(&founder, keyed(vec![5; 32])).await;
    let (_, body) = body_of(&waiting(&founder, &mut seen).await);
    let framed = blob::frame("chunk", b"hi").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let put = Op::Put {
        blobs: vec![entry.clone()],
    };
    assert_eq!(
        (body.target.as_str(), body.payload.clone()),
        ("blobs", abi::encode(&put))
    );
    said(&founder, Said::Signed(vec![6])).await;
    fake.asked_held.notified().await;
    assert_eq!(*fake.held.lock().unwrap(), vec![bundle]);
    assert_eq!(fake.heard().len(), 2);
    hold.send(()).unwrap();
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    assert_eq!(fake.landed.lock().unwrap()[0].1, vec![framed]);
    assert_eq!(fake.heard()[2], Answer::Put(Ok(vec![entry.id])));
}

#[tokio::test]
async fn a_stopped_founding_starts_again_from_its_start_when_the_founder_restarts_it() {
    let scripts = vec![vec![Request::Failed("no".to_owned())], vec![Request::Done]];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(scripts),
    );
    let restarting = {
        let (founder, fake) = (founder.clone(), fake.clone());
        tokio::spawn(async move {
            loop {
                match run(&founder, &fake, start()).await {
                    Ok(ended) => return ended,
                    Err(why) => founder.restarted(why).await,
                }
            }
        })
    };
    let mut seen = 0;
    assert_eq!(
        waiting(&founder, &mut seen).await,
        Waiting::Failed("no".to_owned())
    );
    said(&founder, Said::Restart).await;
    assert_eq!(waiting(&founder, &mut seen).await, Waiting::Done);
    assert!(matches!(restarting.await.unwrap(), Ended::Done));
    assert_eq!(
        fake.heard(),
        vec![Answer::Start(start()), Answer::Start(start())]
    );
}

fn both_names() -> Named {
    Named {
        level: LEVEL,
        network: "pond".into(),
        name: "duck".into(),
    }
}

fn names() -> setup::Named {
    setup::Named {
        level: setup::LEVEL,
        network: "pond".into(),
        name: "duck".into(),
    }
}

#[tokio::test]
async fn a_name_the_genesis_would_refuse_is_refused_when_it_is_sent() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let naming = {
        let founder = founder.clone();
        tokio::spawn(async move { founder.named(vec![4]).await })
    };
    let asked = Waiting::Details {
        level: setup::LEVEL,
        node: vec![4],
    };
    let mut seen = 0;
    assert_eq!(waiting(&founder, &mut seen).await, asked);
    for network in ["", "Pond", "my pond", "\u{c5f0}\u{baa9}"] {
        let sent = setup::Named {
            network: network.into(),
            ..names()
        };
        let refused = said(&founder, Said::Name(sent)).await;
        assert!(
            matches!(refused, SetupAnswer::Refused(why) if why.contains("workspace name")),
            "{network}"
        );
        assert_eq!(heard_now(&founder).await.waiting, asked);
    }
    said(&founder, Said::Name(names())).await;
    assert_eq!(naming.await.unwrap(), Ok((both_names(), Vec::new())));
}

#[tokio::test]
async fn a_founding_that_stopped_asks_its_names_again() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let naming = {
        let founder = founder.clone();
        tokio::spawn(async move {
            let (first, _) = founder.named(vec![4]).await?;
            let why = Both::as_is("genesis refused".to_owned());
            founder.restarted(why).await;
            let (again, _) = founder.named(vec![4]).await?;
            Ok::<_, String>([first, again])
        })
    };
    let mut seen = 0;
    let asked = waiting(&founder, &mut seen).await;
    assert!(matches!(asked, Waiting::Details { .. }));
    said(&founder, Said::Name(names())).await;
    let stopped = waiting(&founder, &mut seen).await;
    assert_eq!(stopped, Waiting::Failed("genesis refused".into()));
    said(&founder, Said::Restart).await;
    let asked = waiting(&founder, &mut seen).await;
    assert!(matches!(asked, Waiting::Details { .. }));
    let sent = setup::Named {
        network: "lake".into(),
        ..names()
    };
    said(&founder, Said::Name(sent)).await;
    let other = Named {
        network: "lake".into(),
        ..both_names()
    };
    let named = naming.await.unwrap();
    assert_eq!(named, Ok([both_names(), other]));
}

#[tokio::test]
async fn neither_done_nor_a_recovery_can_offer_a_desk_before_genesis() {
    for request in [Request::Done, Request::Recover("no model".into())] {
        let founder = Founder::new(FOUNDING, FIRST);
        let fake = Fake::running(vec![vec![request]]);
        let start = opening(both_names(), Vec::new());
        let result = super::run(&founder, &*fake, start).await;
        assert!(matches!(result, Err(why) if why == Phrase::from(super::NO_NETWORK)));
        assert_eq!(
            founder.locked().waiting,
            Both::as_is(Waiting::Working),
            "a founding with no network shows no end"
        );
    }
}

#[tokio::test]
async fn the_bundle_and_the_keyed_time_are_the_only_inputs_to_creation() {
    let script = vec![
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Create {
            picked: Vec::new(),
            params: Vec::new(),
        },
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let running = {
        let (founder, fake) = (founder.clone(), fake.clone());
        tokio::spawn(async move {
            let (named, languages) = founder.named(vec![4]).await.map_err(Both::as_is)?;
            super::run(&founder, &*fake, opening(named, languages)).await
        })
    };
    let mut seen = 0;
    assert_eq!(
        waiting(&founder, &mut seen).await,
        Waiting::Details {
            level: setup::LEVEL,
            node: vec![4]
        }
    );
    assert!(fake.heard().is_empty());
    said(&founder, Said::Name(names())).await;
    assert_eq!(
        waiting(&founder, &mut seen).await,
        Waiting::Key {
            network: "pond".into(),
            founded: 7
        }
    );
    said(&founder, keyed(vec![5; 32])).await;
    let Ok(Ended::Found {
        network,
        halo: None,
    }) = running.await.unwrap()
    else {
        panic!("the keyed Create makes the genesis");
    };
    assert_eq!(network, "pond");
    let key = Key {
        founded: 7,
        scheme: Scheme::Ed25519,
        founder: vec![5; 32],
    };
    let saved = fake.founded.lock().unwrap();
    assert_eq!(*saved, [(both_names(), Vec::new(), key)]);
}

#[tokio::test]
async fn a_written_wait_answers_the_first_write_above_its_height() {
    let written = Arc::new(Written::new(&["model".to_owned()]));
    written.heard("model", 4);
    let waiting = {
        let written = written.clone();
        tokio::spawn(async move { written.first("model", 5).await })
    };
    written.heard("model", 9);
    written.heard("model", 6);
    let first = waiting.await.unwrap().unwrap();
    assert!(first == 6 || first == 9);
    assert_eq!(written.first("model", 5).await, Ok(6));
    assert!(written.first("chat", 0).await.is_err());
    written.lose("gone".to_owned());
    assert_eq!(written.first("model", 9).await, Err("gone".to_owned()));
}

#[tokio::test]
async fn closing_the_founding_ends_every_watch_it_holds_open() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let watching = {
        let founder = founder.clone();
        tokio::spawn(async move { founder.answer(watch(FOUNDING, 0)).await })
    };
    founder.close();
    let answer = watching.await.unwrap();
    assert!(matches!(answer, Some(SetupAnswer::Shown(_))));
}

const FIRST: Naming = (
    Both::new("This release's programs", "이 릴리스의 프로그램"),
    Both::new("Asking the release channel", "릴리스 채널에 묻는 중"),
);

fn first_named(tongue: Tongue) -> (String, String) {
    let (title, caption) = FIRST;
    ((*title.of(tongue)).into(), (*caption.of(tongue)).into())
}

#[tokio::test]
async fn what_the_first_step_is_told_shows_as_its_caption_and_only_a_new_caption_moves() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let (go, went) = tokio::sync::oneshot::channel::<()>();
    let working = {
        let founder = founder.clone();
        tokio::spawn(async move {
            let work = async { went.await.map_err(|_| "dropped".to_owned()) };
            founder.first_step(work).await
        })
    };
    let running = moved(&founder, 0).await;
    assert_eq!(named(&running), first(Progress::Running));
    let downloading = "Downloading the pack: 3 of 9 MB";
    let telling = phrase(downloading, "내려받는 중: 9MB 중 3MB");
    founder.told(telling.clone());
    let told = moved(&founder, running.seen).await;
    let shown = (
        first_named(Tongue::English).0,
        downloading.to_owned(),
        Progress::Running,
    );
    assert_eq!(named(&told), vec![shown]);
    founder.told(telling);
    assert_eq!(heard_now(&founder).await.seen, told.seen);
    go.send(()).unwrap();
    working.await.unwrap().unwrap();
}

fn named(setup: &Setup) -> Vec<(String, String, Progress)> {
    let steps = setup.progress.iter();
    let named = steps.map(|step| (step.title.clone(), step.caption.clone(), step.progress));
    named.collect()
}

fn first(progress: Progress) -> Vec<(String, String, Progress)> {
    let (title, caption) = first_named(Tongue::English);
    vec![(title, caption, progress)]
}

fn names_a_step(setup: &Setup) -> bool {
    let standing = match setup.waiting {
        Waiting::Working | Waiting::Sign { .. } => Progress::Running,
        Waiting::Failed(_) | Waiting::Stopped { .. } => Progress::Failed,
        Waiting::Details { .. } | Waiting::Input(_) | Waiting::Key { .. } | Waiting::Done => {
            return true;
        }
    };
    setup.progress.iter().any(|step| step.progress == standing)
}

async fn heard_now(founder: &Founder) -> Setup {
    let SetupAnswer::Shown(setup) = asked(founder, watch(FOUNDING + 1, 0)).await else {
        panic!("a watch answers the founding's state");
    };
    setup
}

async fn stopped(founder: &Founder, seen: &mut u64) -> Setup {
    loop {
        let setup = moved(founder, *seen).await;
        *seen = setup.seen;
        if let Waiting::Failed(_) = setup.waiting {
            return setup;
        }
    }
}

#[test]
fn every_state_the_app_can_hear_names_a_step() {
    let step = |progress| Step {
        title: "Founding".to_owned(),
        caption: String::new(),
        progress,
        about: String::new(),
        parts: Vec::new(),
    };
    let progresses = [
        vec![],
        vec![step(Progress::Waiting)],
        vec![step(Progress::Done), step(Progress::Waiting)],
        vec![step(Progress::Running)],
        vec![step(Progress::Failed)],
    ];
    let waitings = [
        Waiting::Working,
        Waiting::Input(super::shown::input(input())),
        Waiting::Key {
            network: "pond".to_owned(),
            founded: 7,
        },
        Waiting::Sign { body: vec![1] },
        Waiting::Done,
        Waiting::Failed("no".to_owned()),
    ];
    let founder = Founder::new(FOUNDING, FIRST);
    for progress in &progresses {
        for waiting in &waitings {
            let mut shared = founder.locked();
            shared.progress = progress.clone();
            shared.waiting = Both::as_is(waiting.clone());
            let heard = shared.shown(Tongue::English);
            let shapes: Vec<Progress> = progress.iter().map(|step| step.progress).collect();
            assert!(names_a_step(&heard), "{waiting:?} over {shapes:?}");
        }
    }
}

#[tokio::test]
async fn a_founding_heard_before_its_work_starts_names_its_first_step_running() {
    let founder = Founder::new(FOUNDING, FIRST);
    let heard = heard_now(&founder).await;
    assert_eq!(heard.waiting, Waiting::Working);
    assert_eq!(named(&heard), first(Progress::Running));
}

#[tokio::test]
async fn the_first_step_stays_running_until_the_procedure_names_a_step_of_its_own() {
    let founder = Founder::new(FOUNDING, FIRST);
    let worked = founder.first_step(async { Ok::<_, String>(()) }).await;
    assert_eq!(worked, Ok(()));
    assert_eq!(named(&heard_now(&founder).await), first(Progress::Running));
}

#[tokio::test]
async fn a_first_step_that_fails_shows_failed_with_why_and_start_over_runs_it_again() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let why = "the pack did not download".to_owned();
    let stopping = {
        let (founder, why) = (founder.clone(), why.clone());
        tokio::spawn(async move {
            let worked = founder.first_step(async move { Err::<(), _>(why) }).await;
            if let Err(why) = worked {
                founder.restarted(Both::as_is(why)).await;
            }
        })
    };
    let mut seen = 0;
    let failed = stopped(&founder, &mut seen).await;
    assert_eq!(failed.waiting, Waiting::Failed(why));
    let title = first_named(Tongue::English).0;
    let unmade = (title, String::new(), Progress::Failed);
    assert_eq!(
        named(&failed),
        vec![unmade],
        "what was being done is not what the founder lacks"
    );
    let SetupAnswer::Shown(again) = said(&founder, Said::Restart).await else {
        panic!("a stopped founding takes a restart");
    };
    assert_eq!(named(&again), first(Progress::Running));
    stopping.await.unwrap();
}

#[tokio::test]
async fn work_the_procedure_leaves_unnamed_is_named_by_the_node_and_fails_where_it_stopped() {
    let script = vec![
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Send {
            program: "chat".to_owned(),
            op: vec![1],
        },
        Request::Failed("no".to_owned()),
    ];
    let scripts = vec![script, vec![Request::Done]];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::silent(scripts),
    );
    let restarting = {
        let (founder, fake) = (founder.clone(), fake.clone());
        tokio::spawn(async move {
            loop {
                match run(&founder, &fake, start()).await {
                    Ok(ended) => return ended,
                    Err(why) => founder.restarted(why).await,
                }
            }
        })
    };
    let mut seen = 0;
    waiting(&founder, &mut seen).await;
    said(&founder, keyed(vec![5; 32])).await;
    let signing = loop {
        let setup = moved(&founder, seen).await;
        seen = setup.seen;
        if let Waiting::Sign { .. } = setup.waiting {
            break setup;
        }
    };
    let sending = (
        "Saving changes".to_owned(),
        "Sending a change to chat".to_owned(),
        Progress::Running,
    );
    assert_eq!(named(&signing), vec![sending]);
    said(&founder, Said::Signed(vec![6])).await;
    let failed = stopped(&founder, &mut seen).await;
    let stopping = (
        "Workspace setup".to_owned(),
        String::new(),
        Progress::Failed,
    );
    assert_eq!(named(&failed), vec![stopping]);
    let SetupAnswer::Shown(again) = said(&founder, Said::Restart).await else {
        panic!("a stopped founding takes a restart");
    };
    assert_eq!(named(&again), first(Progress::Running));
    assert!(matches!(restarting.await.unwrap(), Ended::Done));
}

#[tokio::test]
async fn a_watch_counted_in_another_founding_answers_at_once() {
    let founder = Founder::new(FOUNDING, FIRST);
    let setup = heard_now(&founder).await;
    assert_eq!((setup.founding, setup.seen), (FOUNDING, 0));
}

#[tokio::test]
async fn only_a_stopped_created_network_accepts_a_retry_or_opening_the_desk() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let early = said(&founder, Said::OpenDesk).await;
    assert!(matches!(early, SetupAnswer::Refused(_)));
    let choices = [(Said::Restart, Some(Action::Retry)), (Said::OpenDesk, None)];
    let mut seen = 0;
    for (ask, expected) in choices {
        let choice = {
            let founder = founder.clone();
            tokio::spawn(async move { founder.recovery("no hello".into(), vec![4]).await })
        };
        let stopped = Waiting::Stopped {
            why: "no hello".into(),
            node: vec![4],
        };
        assert_eq!(waiting(&founder, &mut seen).await, stopped);
        said(&founder, ask).await;
        assert_eq!(choice.await.unwrap().unwrap(), expected);
    }
}

#[test]
fn the_choice_that_goes_on_without_an_answer_keeps_its_id_from_the_pack_to_the_app() {
    let later = abi::founding::Choice {
        id: abi::founding::LATER.to_owned(),
        title: String::new(),
        caption: String::new(),
        chosen: false,
    };
    let kind = abi::founding::InputKind::Choose {
        choices: vec![later],
        many: false,
    };
    let asked = super::shown::input(abi::founding::Input {
        title: String::new(),
        caption: String::new(),
        kind,
    });
    let setup::InputKind::Choose { choices, .. } = asked.kind else {
        panic!("a choice is shown as one");
    };
    assert_eq!(choices[0].id, setup::LATER);
}

#[test]
fn a_new_founding_starts_only_from_a_pack_this_node_makes_a_genesis_with() {
    for level in GENESIS_LEVEL..=LEVEL {
        assert_eq!(super::starts(level), Ok(()));
    }
    let refused = super::starts(GENESIS_LEVEL - 1).unwrap_err();
    assert_eq!(refused, super::OLDER_PACK.into());
}

fn speaking(level: u32) -> Vec<u8> {
    let level = u8::try_from(level).unwrap();
    assert!(level < 64, "one byte of a signed LEB128");
    [
        &b"\0asm\x01\0\0\0"[..],
        &[1, 5, 1, 0x60, 0, 1, 0x7f],
        &[3, 2, 1, 0],
        &[7, 18, 1, 14],
        abi::founding::LEVEL_EXPORT.as_bytes(),
        &[0, 0],
        &[10, 6, 1, 4, 0, 0x41, level, 0x0b],
    ]
    .concat()
}

#[test]
fn a_pack_newer_than_this_node_says_to_update_it_in_the_founders_language() {
    let refused = |level| match super::Wasm::load(&speaking(level)) {
        Ok(_) => panic!("a procedure with no memory does not load"),
        Err(why) => why,
    };
    let newer = refused(LEVEL + 1);
    assert!(
        newer
            .of(Tongue::English)
            .ends_with("Update Ducktape on this computer.")
    );
    assert!(
        newer
            .of(Tongue::Korean)
            .ends_with("이 컴퓨터의 Ducktape를 업데이트하세요.")
    );
    let broken = refused(LEVEL);
    let why = "the pack's founding.wasm exports no memory";
    assert_eq!(broken, super::words::unread(why));
}

#[test]
fn a_pack_before_parts_still_reads_its_steps_with_none() {
    use abi::founding::{Progress, Step};
    let earlier = super::wasm::Earlier {
        progress: vec![super::wasm::StepBeforeParts {
            title: "Founding".into(),
            caption: "Making the genesis".into(),
            progress: Progress::Running,
        }],
        request: Request::Done,
    };
    let bytes = abi::encode(&earlier);
    let next = super::wasm::decoded(PARTS_LEVEL - 1, &bytes).unwrap();
    let step = Step {
        title: "Founding".into(),
        caption: "Making the genesis".into(),
        progress: Progress::Running,
        about: String::new(),
        parts: Vec::new(),
    };
    let expected = Next {
        progress: vec![step],
        request: Request::Done,
    };
    assert_eq!(next, expected);
    assert!(super::wasm::decoded(PARTS_LEVEL, &bytes).is_err());
}

#[test]
fn a_pack_before_kinds_still_reads_its_parts_with_none() {
    use abi::founding::{Part, Progress, Step};
    let earlier = super::wasm::Earlier {
        progress: vec![super::wasm::StepBeforeKinds {
            title: "Opening".into(),
            caption: String::new(),
            progress: Progress::Running,
            about: "chief opens it".into(),
            parts: vec![super::wasm::PartBeforeKinds {
                title: "#founders".into(),
                progress: Progress::Done,
            }],
        }],
        request: Request::Done,
    };
    let bytes = abi::encode(&earlier);
    let part = Part {
        title: "#founders".into(),
        progress: Progress::Done,
        kind: String::new(),
    };
    let step = Step {
        title: "Opening".into(),
        caption: String::new(),
        progress: Progress::Running,
        about: "chief opens it".into(),
        parts: vec![part],
    };
    let expected = Next {
        progress: vec![step],
        request: Request::Done,
    };
    for level in [PARTS_LEVEL, KINDS_LEVEL - 1] {
        assert_eq!(super::wasm::decoded(level, &bytes).unwrap(), expected);
    }
    assert!(super::wasm::decoded(KINDS_LEVEL, &bytes).is_err());
    let said = abi::encode(&expected);
    assert_eq!(super::wasm::decoded(KINDS_LEVEL, &said), Ok(expected));
}

#[tokio::test]
async fn a_pack_refused_is_a_readable_refusal_not_a_restart_of_the_same_pack() {
    let founder = Founder::new(FOUNDING, FIRST);
    founder.rejected(super::starts(GENESIS_LEVEL - 1).unwrap_err());
    let following = watch(FOUNDING, 0);
    assert!(founder.follows(&following));
    assert!(
        matches!(asked(&founder, following).await, SetupAnswer::Refused(why) if why.contains("too old"))
    );
    assert!(!founder.follows(&watch(0, 0)));
}

#[test]
fn a_watch_must_be_readable_before_a_new_founding_starts() {
    let at = |level| SetupAsk::Watch {
        level,
        watching: Watching {
            founding: 0,
            seen: 0,
        },
    };
    for level in [setup::FIRST_LEVEL, setup::LEVEL, setup::LEVEL + 1] {
        assert_eq!(super::watch_refusal(&at(level)), None);
    }
    let older = super::watch_refusal(&at(setup::FIRST_LEVEL - 1));
    assert!(matches!(older, Some(SetupAnswer::Refused(why)) if why.contains("the app")));
}

#[tokio::test]
async fn an_answer_is_taken_by_the_question_it_names_alone() {
    let second = Input {
        title: "Erase what was there".to_owned(),
        ..input()
    };
    let script = vec![
        Request::Ask(input()),
        Request::Ask(second.clone()),
        Request::Done,
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let running = started(&founder, &fake, start());
    let mut seen = 0;
    let shown = |input| Waiting::Input(super::shown::input(input));
    assert_eq!(waiting(&founder, &mut seen).await, shown(input()));
    let yes = |founding, seen| SetupAsk::Say {
        at: Watching { founding, seen },
        said: Said::Reply(Reply::Text("yes".to_owned())),
    };
    let first = yes(FOUNDING, seen);
    let taken = asked(&founder, first.clone()).await;
    assert!(matches!(taken, SetupAnswer::State(_)));
    assert_eq!(waiting(&founder, &mut seen).await, shown(second));
    for foreign in [first, yes(FOUNDING + 1, seen), yes(FOUNDING, seen + 1)] {
        let again = asked(&founder, foreign).await;
        let passed = *super::PASSED.of(Tongue::English);
        assert_eq!(again, SetupAnswer::Refused(passed.to_owned()));
    }
    assert_eq!(fake.heard().len(), 2);
    said(&founder, Said::Reply(Reply::Text("no".to_owned()))).await;
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    let heard = abi::founding::Reply::Text("no".into());
    assert_eq!(fake.heard()[2], Answer::Answered(heard));
}

fn text(text: &str) -> Vec<u8> {
    [&(text.len() as u32).to_le_bytes()[..], text.as_bytes()].concat()
}

/// What an app of setup level 7 sends and reads, byte for byte.
mod installed {
    use super::text;

    pub(super) fn watch(founding: u64, seen: u64) -> Vec<u8> {
        let watching = [founding.to_le_bytes(), seen.to_le_bytes()].concat();
        [&[14, 7, 0, 0, 0][..], &watching].concat()
    }

    pub(super) fn name(founding: u64, seen: u64, network: &str, founder: &str) -> Vec<u8> {
        let at = [founding.to_le_bytes(), seen.to_le_bytes()].concat();
        let named = [vec![5, 7, 0, 0, 0], text(network), text(founder)].concat();
        [vec![16], at, named].concat()
    }

    pub(super) fn state(answer: &[u8]) -> &[u8] {
        let (told, state) = answer.split_at(1);
        assert_eq!(told, [7], "the founding's state");
        let counted = 2 * size_of::<u64>();
        &state[counted..]
    }

    pub(super) fn step(title: &str) -> Vec<u8> {
        let running = vec![1];
        [text(title), text(""), running, text(""), vec![0; 4]].concat()
    }
}

#[tokio::test]
async fn a_level_raised_for_the_pack_alone_leaves_an_installed_app_founding() {
    let later = LEVEL + 1;
    let script = vec![Request::FounderKey {
        network: "pond".to_owned(),
    }];
    let fake = Arc::new(Fake {
        level: later,
        scripts: Mutex::new(vec![script].into()),
        ..Fake::default()
    });
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let running = {
        let (founder, fake) = (founder.clone(), fake.clone());
        tokio::spawn(async move {
            let (named, languages) = founder.named(vec![4]).await.map_err(Both::as_is)?;
            super::run(&founder, &*fake, opening(named, languages)).await
        })
    };
    let answered = async |ask: Vec<u8>| {
        let ask: SetupAsk = abi::decode(&ask).unwrap();
        assert_eq!(super::watch_refusal(&ask), None);
        abi::encode(&asked(&founder, ask).await)
    };
    let shown = answered(installed::watch(FOUNDING, 0)).await;
    assert_eq!(
        installed::state(&shown),
        [0, 0, 0, 0, 6, 7, 0, 0, 0, 1, 0, 0, 0, 4],
        "no step before the names, asked at the level the app spoke"
    );
    let taken = answered(installed::name(FOUNDING, 1, "pond", "duck")).await;
    assert_eq!(taken[0], 7, "the names are taken");
    let mut seen = 2;
    let keyed = waiting(&founder, &mut seen).await;
    assert!(matches!(keyed, Waiting::Key { network, .. } if network == "pond"));
    let shown = answered(installed::watch(FOUNDING, 0)).await;
    let key = [vec![2], text("pond"), 7u64.to_le_bytes().to_vec()].concat();
    let expected = [vec![1, 0, 0, 0], installed::step("Founding"), key].concat();
    assert_eq!(installed::state(&shown), expected);
    let [Answer::OpenedFor { opened, languages }] = &fake.heard()[..] else {
        panic!("the procedure is handed the names");
    };
    let handed = Named {
        level: later,
        ..both_names()
    };
    assert_eq!(opened.named, handed);
    assert!(languages.is_empty(), "an app that says none");
    running.abort();
}

#[test]
fn what_a_procedure_says_is_shown_whole_and_what_the_founder_says_is_heard_whole() {
    use abi::founding as pack;
    let said = pack::Step {
        title: "Genesis".into(),
        caption: "Writing".into(),
        progress: pack::Progress::Running,
        about: "The first block".into(),
        parts: vec![pack::Part {
            title: "Keys".into(),
            progress: pack::Progress::Done,
            kind: "key".into(),
        }],
    };
    let shown = Step {
        title: "Genesis".into(),
        caption: "Writing".into(),
        progress: Progress::Running,
        about: "The first block".into(),
        parts: vec![setup::Part {
            title: "Keys".into(),
            progress: Progress::Done,
            kind: "key".into(),
        }],
    };
    assert_eq!(super::shown::step(said), shown);
    let asked = pack::Input {
        title: "Model".into(),
        caption: "Pick one".into(),
        kind: InputKind::Choose {
            choices: vec![pack::Choice {
                id: "1".into(),
                title: "One".into(),
                caption: "First".into(),
                chosen: true,
            }],
            many: true,
        },
    };
    let question = setup::Input {
        title: "Model".into(),
        caption: "Pick one".into(),
        kind: setup::InputKind::Choose {
            choices: vec![setup::Choice {
                id: "1".into(),
                title: "One".into(),
                caption: "First".into(),
                chosen: true,
            }],
            many: true,
        },
    };
    assert_eq!(super::shown::input(asked), question);
    let answer = Reply::ModelAccount(setup::ModelAccount {
        provider: "p".into(),
        name: "a".into(),
        base: "b".into(),
        kind: "key".into(),
        sealed: vec![8],
    });
    let heard = pack::Reply::ModelAccount(pack::ModelAccount {
        provider: "p".into(),
        name: "a".into(),
        base: "b".into(),
        kind: "key".into(),
        sealed: vec![8],
    });
    assert_eq!(super::shown::reply(answer), heard);
}

#[tokio::test]
async fn an_app_newer_than_the_node_is_shown_the_level_the_node_speaks() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let asking = {
        let founder = founder.clone();
        tokio::spawn(async move { founder.named(vec![4]).await })
    };
    let newer = SetupAsk::Watch {
        level: setup::LEVEL + 1,
        watching: Watching {
            founding: FOUNDING,
            seen: 0,
        },
    };
    let SetupAnswer::Shown(shown) = asked(&founder, newer).await else {
        panic!("a newer app is shown the state");
    };
    let expected = Waiting::Details {
        level: setup::LEVEL,
        node: vec![4],
    };
    assert_eq!(shown.waiting, expected);
    asking.abort();
}

#[tokio::test]
async fn a_random_draw_and_a_lane_call_answer_the_procedure_in_turn() {
    let script = vec![
        Request::Random { len: 3 },
        Request::Lane {
            node: vec![4],
            lane: "model/sign-in".to_owned(),
            body: vec![1],
        },
        Request::Done,
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let running = started(&founder, &fake, start());
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    let heard = fake.heard();
    assert_eq!(heard[1], Answer::Random(vec![7; 3]));
    let laned = [&[4][..], b"model/sign-in", &[1]].concat();
    assert_eq!(heard[2], Answer::Laned(Ok(laned)));
}

#[tokio::test]
async fn a_founders_languages_open_a_pack_that_reads_them_and_an_earlier_one_as_before() {
    for level in [GENESIS_LEVEL, SCHEME_LEVEL, LANGUAGES_LEVEL] {
        let network = "pond".to_owned();
        let create = Request::Create {
            picked: Vec::new(),
            params: Vec::new(),
        };
        let script = vec![Request::FounderKey { network }, create];
        let fake = Arc::new(Fake {
            level,
            scripts: Mutex::new(vec![script].into()),
            ..Fake::default()
        });
        let founder = Arc::new(Founder::new(FOUNDING, FIRST));
        let running = {
            let (founder, fake) = (founder.clone(), fake.clone());
            tokio::spawn(async move {
                let (named, languages) = founder.named(vec![4]).await.map_err(Both::as_is)?;
                super::run(&founder, &*fake, opening(named, languages)).await
            })
        };
        let mut seen = 0;
        waiting(&founder, &mut seen).await;
        let named = SetupAsk::SayFor {
            at: founder.locked().standing,
            said: Said::Name(names()),
            reader: reader(korean()),
        };
        assert!(matches!(
            asked(&founder, named).await,
            SetupAnswer::Shown(_)
        ));
        waiting(&founder, &mut seen).await;
        said(&founder, keyed(vec![5; 32])).await;
        assert!(matches!(running.await.unwrap(), Ok(Ended::Found { .. })));
        let opened = Opened {
            named: Named {
                level,
                ..both_names()
            },
            created: None,
        };
        let languages = korean();
        let expected = match level {
            LANGUAGES_LEVEL => Answer::OpenedFor { opened, languages },
            _ => Answer::Opened(opened),
        };
        assert_eq!(fake.heard()[0], expected, "{level}");
        let founded = fake.founded.lock().unwrap();
        assert_eq!(founded[0].1, korean(), "kept for when it is taken up again");
    }
}

#[tokio::test]
async fn each_asker_reads_the_nodes_own_words_in_their_language_and_the_packs_as_they_came() {
    let founder = Arc::new(Founder::new(FOUNDING, FIRST));
    let read = async |languages: Vec<String>| {
        let ask = SetupAsk::WatchFor {
            level: setup::LEVEL,
            watching: Watching {
                founding: FOUNDING + 1,
                seen: 0,
            },
            reader: reader(languages),
        };
        let SetupAnswer::Shown(setup) = asked(&founder, ask).await else {
            panic!("a watch answers the founding's state");
        };
        setup
    };
    let step = |setup: &Setup| {
        (
            setup.progress[0].title.clone(),
            setup.progress[0].caption.clone(),
        )
    };
    founder.told(phrase("3 of 9 MB", "9MB 중 3MB"));
    let (title, _) = first_named(Tongue::Korean);
    assert_eq!(step(&read(korean()).await), (title, "9MB 중 3MB".into()));
    let (title, _) = first_named(Tongue::English);
    for languages in [Vec::new(), vec!["fr".to_owned()], vec!["en".to_owned()]] {
        let expected = (title.clone(), "3 of 9 MB".into());
        assert_eq!(step(&read(languages).await), expected);
    }
    let failing = |scripts| {
        let (founder, fake) = (founder.clone(), Fake::running(scripts));
        tokio::spawn(async move {
            let Err(why) = run(&founder, &fake, start()).await else {
                panic!("the script stops");
            };
            founder.restarted(why).await;
        })
    };
    let scripts = [
        (
            vec![Request::Failed("팩의 말".to_owned())],
            "팩의 말",
            "팩의 말",
        ),
        (
            vec![],
            "the script ran out",
            "이 단계를 마치지 못했습니다: the script ran out",
        ),
    ];
    let mut seen = founder.locked().standing.seen;
    for (script, english, in_korean) in scripts {
        let stopping = failing(vec![script]);
        let stopped = stopped(&founder, &mut seen).await;
        assert_eq!(stopped.waiting, Waiting::Failed(english.to_owned()));
        let shown = read(korean()).await;
        assert_eq!(shown.waiting, Waiting::Failed(in_korean.to_owned()));
        said(&founder, Said::Restart).await;
        stopping.await.unwrap();
        seen = founder.locked().standing.seen;
    }
    let early = SetupAsk::SayFor {
        at: founder.locked().standing,
        said: Said::OpenDesk,
        reader: reader(korean()),
    };
    let refused = "지금은 일하는 중입니다. 보낸 것(데스크 열기)은 받지 않습니다.";
    assert_eq!(
        asked(&founder, early).await,
        SetupAnswer::Refused(refused.to_owned())
    );
}
