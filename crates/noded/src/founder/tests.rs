use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use abi::Outcome;
use abi::chain::Tip;
use abi::founding::{
    Answer, Blob, Consent, Found, Genesis, Input, InputKind, Key, Next, Progress, Reply, Request,
    Start, Step,
};
use blob::contract::{Entry, Op};
use keyscheme::KeyScheme;
use node::{Body, Frame};

use super::chain::Written;
use super::{Ended, Founder, Host, Landed, Procedure, run};
use crate::wire::{Setup, SetupAnswer, SetupAsk, Signed, Waiting, Watching};

const FOUNDING: u64 = 11;

struct Script {
    requests: VecDeque<Request>,
    heard: Arc<Mutex<Vec<Answer>>>,
    silent: bool,
}

impl Procedure for Script {
    fn next(&mut self, answer: &Answer) -> Result<Next, String> {
        self.heard.lock().unwrap().push(answer.clone());
        let request = self.requests.pop_front().ok_or("the script ran out")?;
        let step = Step {
            title: "Founding".to_owned(),
            caption: String::new(),
            progress: Progress::Running,
        };
        let progress = match self.silent {
            true => Vec::new(),
            false => vec![step],
        };
        Ok(Next { progress, request })
    }
}

#[derive(Default)]
struct Fake {
    scripts: Mutex<VecDeque<Vec<Request>>>,
    heard: Arc<Mutex<Vec<Answer>>>,
    landings: Mutex<VecDeque<Landed>>,
    landed: Mutex<Vec<(Frame, Vec<Vec<u8>>)>>,
    bodies: Mutex<u64>,
    founded: Mutex<Vec<Found>>,
    held: Mutex<Vec<u64>>,
    holding: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    asked_held: tokio::sync::Notify,
    silent: bool,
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

    fn procedure(&self) -> Result<Script, String> {
        let requests = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .ok_or("no script left")?;
        Ok(Script {
            requests: requests.into(),
            heard: self.heard.clone(),
            silent: self.silent,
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

    async fn found(&self, found: &Found) -> Result<Genesis, String> {
        self.founded.lock().unwrap().push(found.clone());
        Ok(Genesis {
            node: vec![3],
            halo: vec![4],
            read: Vec::new(),
        })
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

    async fn body(&self, program: &str, op: Vec<u8>, founder: &[u8]) -> Result<Body, String> {
        let mut bodies = self.bodies.lock().unwrap();
        *bodies += 1;
        Ok(Body {
            scheme: KeyScheme::Ed25519,
            signer: founder.to_vec(),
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

fn started(
    founder: &Arc<Founder>,
    fake: &Arc<Fake>,
    start: Start,
) -> tokio::task::JoinHandle<Result<Ended, String>> {
    let (founder, fake) = (founder.clone(), fake.clone());
    tokio::spawn(async move { run(&founder, &*fake, start).await })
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

async fn waiting(founder: &Founder, seen: &mut u64) -> Waiting {
    loop {
        let Some(SetupAnswer::State(setup)) = founder
            .answer(SetupAsk::Watch(Watching {
                founding: FOUNDING,
                seen: *seen,
            }))
            .await
        else {
            panic!("a watch answers the founding's state");
        };
        *seen = setup.seen;
        let working = matches!(setup.waiting, Waiting::Working);
        if !working {
            return setup.waiting;
        }
    }
}

async fn said(founder: &Founder, ask: SetupAsk) -> SetupAnswer {
    founder
        .answer(ask)
        .await
        .expect("the founder's asks are the founding's")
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
    assert_eq!(waiting(&founder, &mut seen).await, Waiting::Input(input()));
    said(&founder, SetupAsk::Answer(Reply::Text("pond".to_owned()))).await;
    let keying = Waiting::Key {
        network: "pond".to_owned(),
        founded: 7,
    };
    assert_eq!(waiting(&founder, &mut seen).await, keying);
    said(&founder, SetupAsk::Keyed(vec![5; 32])).await;
    let (shown, body) = body_of(&waiting(&founder, &mut seen).await);
    assert_eq!(
        (body.target.as_str(), body.signer.clone()),
        ("chat", vec![5; 32])
    );
    said(
        &founder,
        SetupAsk::Signed(Signed {
            body: shown,
            proof: vec![6],
        }),
    )
    .await;
    assert_eq!(waiting(&founder, &mut seen).await, Waiting::Done);
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    let landed = fake.landed.lock().unwrap();
    assert_eq!(
        (landed[0].0.body.clone(), landed[0].0.proof.clone()),
        (body, vec![6])
    );
    let key = Key {
        founded: 7,
        founder: vec![5; 32],
    };
    let answers = vec![
        Answer::Start(start()),
        Answer::Answered(Reply::Text("pond".to_owned())),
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
    said(&founder, SetupAsk::Keyed(vec![5; 32])).await;
    let (first, aged) = body_of(&waiting(&founder, &mut seen).await);
    said(
        &founder,
        SetupAsk::Signed(Signed {
            body: first.clone(),
            proof: vec![6],
        }),
    )
    .await;
    let (second, fresh) = body_of(&waiting(&founder, &mut seen).await);
    assert!(aged.anchor.height < fresh.anchor.height);
    let stale = said(
        &founder,
        SetupAsk::Signed(Signed {
            body: first,
            proof: vec![6],
        }),
    )
    .await;
    assert!(matches!(stale, SetupAnswer::Refused(_)));
    said(
        &founder,
        SetupAsk::Signed(Signed {
            body: second,
            proof: vec![7],
        }),
    )
    .await;
    assert!(matches!(running.await.unwrap(), Ok(Ended::Done)));
    assert_eq!(fake.landed.lock().unwrap().len(), 2);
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
    let short = said(&founder, SetupAsk::Keyed(vec![5; 31])).await;
    assert!(matches!(short, SetupAnswer::Refused(_)));
    let answered = said(&founder, SetupAsk::Answer(Reply::Text("pond".to_owned()))).await;
    assert!(matches!(answered, SetupAnswer::Refused(_)));
    let restarted = said(&founder, SetupAsk::Restart).await;
    assert!(matches!(restarted, SetupAnswer::Refused(_)));
    said(&founder, SetupAsk::Keyed(vec![5; 32])).await;
    waiting(&founder, &mut seen).await;
    said(&founder, SetupAsk::Answer(Reply::Text("pond".to_owned()))).await;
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
    said(&founder, SetupAsk::Keyed(vec![5; 32])).await;
    let (shown, body) = body_of(&waiting(&founder, &mut seen).await);
    let framed = blob::frame("chunk", b"hi").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let put = Op::Put {
        blobs: vec![entry.clone()],
    };
    assert_eq!(
        (body.target.as_str(), body.payload.clone()),
        ("blobs", abi::encode(&put))
    );
    said(
        &founder,
        SetupAsk::Signed(Signed {
            body: shown,
            proof: vec![6],
        }),
    )
    .await;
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
                match run(&founder, &*fake, start()).await {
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
    said(&founder, SetupAsk::Restart).await;
    assert_eq!(waiting(&founder, &mut seen).await, Waiting::Done);
    assert!(matches!(restarting.await.unwrap(), Ended::Done));
    assert_eq!(
        fake.heard(),
        vec![Answer::Start(start()), Answer::Start(start())]
    );
}

#[tokio::test]
async fn a_found_for_another_founding_time_is_refused_and_the_keyed_one_is_made() {
    let found = |founded| Found {
        network: "pond".to_owned(),
        founded,
        founder: vec![5; 32],
        halo: "198.51.100.7:4000".to_owned(),
        picked: Vec::new(),
        params: Vec::new(),
    };
    let script = vec![
        Request::FounderKey {
            network: "pond".to_owned(),
        },
        Request::Found(found(8)),
        Request::Found(found(7)),
    ];
    let (founder, fake) = (
        Arc::new(Founder::new(FOUNDING, FIRST)),
        Fake::running(vec![script]),
    );
    let running = started(&founder, &fake, start());
    let mut seen = 0;
    waiting(&founder, &mut seen).await;
    said(&founder, SetupAsk::Keyed(vec![5; 32])).await;
    let Ok(Ended::Found(founded)) = running.await.unwrap() else {
        panic!("the keyed Found makes the genesis");
    };
    assert_eq!(founded.found, found(7));
    assert_eq!(*fake.founded.lock().unwrap(), vec![found(7)]);
    assert!(matches!(fake.heard()[2], Answer::Genesis(Err(_))));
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
        let asked = Watching {
            founding: FOUNDING,
            seen: 0,
        };
        tokio::spawn(async move { founder.answer(SetupAsk::Watch(asked)).await })
    };
    founder.close();
    let answer = watching.await.unwrap();
    assert!(matches!(answer, Some(SetupAnswer::State(_))));
}

async fn moved(founder: &Founder, seen: u64) -> Setup {
    let asked = Watching {
        founding: FOUNDING,
        seen,
    };
    let Some(SetupAnswer::State(setup)) = founder.answer(SetupAsk::Watch(asked)).await else {
        panic!("a watch answers the founding's state");
    };
    setup
}

const FIRST: (&str, &str) = ("This release's programs", "Asking the release channel");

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
    founder.told(downloading.to_owned());
    let told = moved(&founder, running.seen).await;
    let shown = (
        FIRST.0.to_owned(),
        downloading.to_owned(),
        Progress::Running,
    );
    assert_eq!(named(&told), vec![shown]);
    founder.told(downloading.to_owned());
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
    vec![(FIRST.0.to_owned(), FIRST.1.to_owned(), progress)]
}

fn names_a_step(setup: &Setup) -> bool {
    let standing = match setup.waiting {
        Waiting::Working | Waiting::Sign { .. } => Progress::Running,
        Waiting::Failed(_) => Progress::Failed,
        Waiting::Input(_) | Waiting::Key { .. } | Waiting::Done => return true,
    };
    setup.progress.iter().any(|step| step.progress == standing)
}

async fn heard_now(founder: &Founder) -> Setup {
    let asked = Watching {
        founding: FOUNDING + 1,
        seen: 0,
    };
    let Some(SetupAnswer::State(setup)) = founder.answer(SetupAsk::Watch(asked)).await else {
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
        Waiting::Input(input()),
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
            shared.setup.progress = progress.clone();
            shared.setup.waiting = waiting.clone();
            let heard = shared.shown();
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
                founder.restarted(why).await;
            }
        })
    };
    let mut seen = 0;
    let failed = stopped(&founder, &mut seen).await;
    assert_eq!(failed.waiting, Waiting::Failed(why));
    assert_eq!(named(&failed), first(Progress::Failed));
    let SetupAnswer::State(again) = said(&founder, SetupAsk::Restart).await else {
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
                match run(&founder, &*fake, start()).await {
                    Ok(ended) => return ended,
                    Err(why) => founder.restarted(why).await,
                }
            }
        })
    };
    let mut seen = 0;
    waiting(&founder, &mut seen).await;
    said(&founder, SetupAsk::Keyed(vec![5; 32])).await;
    let signing = loop {
        let setup = moved(&founder, seen).await;
        seen = setup.seen;
        if let Waiting::Sign { .. } = setup.waiting {
            break setup;
        }
    };
    let sending = (
        "Sending to the network".to_owned(),
        "An op to chat".to_owned(),
        Progress::Running,
    );
    assert_eq!(named(&signing), vec![sending]);
    let (shown, _) = body_of(&signing.waiting);
    let signed = Signed {
        body: shown,
        proof: vec![6],
    };
    said(&founder, SetupAsk::Signed(signed)).await;
    let failed = stopped(&founder, &mut seen).await;
    let stopping = (
        "The founding's procedure".to_owned(),
        "It stopped the founding".to_owned(),
        Progress::Failed,
    );
    assert_eq!(named(&failed), vec![stopping]);
    let SetupAnswer::State(again) = said(&founder, SetupAsk::Restart).await else {
        panic!("a stopped founding takes a restart");
    };
    assert_eq!(named(&again), first(Progress::Running));
    assert!(matches!(restarting.await.unwrap(), Ended::Done));
}

#[tokio::test]
async fn a_watch_counted_in_another_founding_answers_at_once() {
    let founder = Founder::new(FOUNDING, FIRST);
    let asked = Watching {
        founding: FOUNDING + 1,
        seen: 0,
    };
    let Some(SetupAnswer::State(setup)) = founder.answer(SetupAsk::Watch(asked)).await else {
        panic!("a watch answers the founding's state");
    };
    assert_eq!((setup.founding, setup.seen), (FOUNDING, 0));
}
