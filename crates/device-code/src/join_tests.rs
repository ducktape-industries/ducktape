use std::sync::{Arc, Mutex, MutexGuard};

use abi::kernel::identity::{Admission, CONSENT_NAMESPACE, Consent};
use abi::{Refusal, Scheme, reason};
use tokio::sync::watch;

use crate::{
    Answer, Asked, Asking, Fault, Holder, Joining, Landed, Network, Next, Request, Standing,
    Unjoined, takes_codes,
};

const POND: &str = "pond";
const PLACE: u64 = 5;
const PLACES: u64 = 32 * 32 * 32;
const TAKES: u32 = 3;
const GENERATION: u64 = 3;
const ACCOUNT: u64 = 9;

#[derive(Default)]
struct Chain {
    before_codes: bool,
    later: bool,
    unreadable: bool,
    places_from: u64,
    requests: u64,
    asking: Option<Asking>,
    answers: Vec<Answer>,
    joined: Option<(Vec<u8>, u64)>,
}

struct Pond {
    chain: Mutex<Chain>,
    blocks: watch::Sender<()>,
}

struct Device {
    pond: Arc<Pond>,
    key: u8,
}

fn devices() -> (Device, Device) {
    let pond = Arc::new(Pond {
        chain: Mutex::default(),
        blocks: watch::Sender::new(()),
    });
    let device = |key| Device {
        pond: pond.clone(),
        key,
    };
    (device(1), device(2))
}

fn refused<T>(reason: &str) -> Result<T, Fault<String>> {
    Err(Fault::Refused(Refusal::new(reason, "refused")))
}

impl Device {
    fn chain(&self) -> MutexGuard<'_, Chain> {
        self.pond.chain.lock().unwrap()
    }

    fn block(&self) {
        self.pond.blocks.send_replace(());
    }

    fn joins(&self, account: u64) {
        {
            let mut chain = self.chain();
            chain.asking = None;
            chain.joined = Some((self.key(), account));
        }
        self.block();
    }

    fn add_key(&self, consent: Consent) -> Result<(), Fault<String>> {
        self.joins(consent.account);
        Ok(())
    }

    async fn shows(&self) -> Joining {
        let landed = Landed::ask(self).await.unwrap();
        landed.found(self).await.unwrap()
    }

    async fn hears(&self, joining: &mut Joining) -> Result<Next<String>, Unjoined<String>> {
        joining
            .next(self, async |consent| self.add_key(consent))
            .await
    }
}

impl Network for Device {
    type Failed = String;

    fn name(&self) -> &str {
        POND
    }

    fn scheme(&self) -> Scheme {
        Scheme::Ed25519
    }

    fn key(&self) -> Vec<u8> {
        vec![self.key; 32]
    }

    async fn sign(&self, namespace: &[u8], message: &[u8]) -> Result<Vec<u8>, String> {
        Ok([namespace, message].concat())
    }

    async fn asking(&self, place: u64) -> Result<Standing, Fault<String>> {
        let chain = self.chain();
        if chain.before_codes {
            return refused(reason::INVALID_INPUT);
        }
        let asking = chain.asking.clone().filter(|_| place == PLACE);
        Ok(match (asking, chain.later) {
            (None, _) => Standing::Nothing,
            (Some(_), true) => Standing::Unread,
            (Some(asking), false) => Standing::Asks(asking),
        })
    }

    async fn answer(&self, request: u64, nth: u32) -> Result<Option<Answer>, Fault<String>> {
        let chain = self.chain();
        if chain.unreadable {
            return refused(reason::PROTOCOL);
        }
        let asking = chain.asking.as_ref();
        let answers = asking.filter(|asking| asking.request == request);
        Ok(answers.and_then(|_| chain.answers.get(nth as usize).cloned()))
    }

    async fn holder(&self, key: &[u8]) -> Result<Option<Holder>, Fault<String>> {
        let chain = self.chain();
        let on = chain.joined.as_ref().filter(|(on, _)| on == key);
        Ok(on.map(|(_, account)| holder(*account)))
    }

    async fn generation(&self, _: &[u8]) -> Result<u64, Fault<String>> {
        Ok(GENERATION)
    }

    async fn ask_to_join(&self, hello: Vec<u8>) -> Result<Asked, Fault<String>> {
        let mut chain = self.chain();
        if chain.before_codes {
            return refused(reason::INVALID_INPUT);
        }
        chain.requests += 1;
        chain.answers.clear();
        chain.asking = Some(Asking {
            request: chain.requests,
            key: self.key(),
            scheme: self.scheme(),
            hello,
            answered: 0,
            takes: TAKES,
        });
        Ok(Asked {
            request: chain.requests,
            place: chain.places_from + PLACE,
        })
    }

    async fn answer_asking(&self, request: u64, answer: Answer) -> Result<(), Fault<String>> {
        {
            let mut chain = self.chain();
            let standing = chain.asking.as_mut();
            let Some(asking) = standing.filter(|asking| asking.request == request) else {
                return refused(reason::NOT_FOUND);
            };
            if asking.answered == asking.takes {
                return refused(reason::WRONG_STATE);
            }
            asking.answered += 1;
            chain.answers.push(answer);
        }
        self.block();
        Ok(())
    }

    async fn stop_asking(&self, request: u64) -> Result<(), Fault<String>> {
        let mut chain = self.chain();
        match chain.asking.take_if(|asking| asking.request == request) {
            Some(_) => Ok(()),
            None => refused(reason::NOT_FOUND),
        }
    }

    async fn watch<T>(
        &self,
        mut look: impl AsyncFnMut() -> Result<Option<T>, Fault<String>>,
    ) -> Result<T, Fault<String>> {
        let mut blocks = self.pond.blocks.subscribe();
        loop {
            if let Some(found) = look().await? {
                return Ok(found);
            }
            blocks.changed().await.unwrap();
        }
    }
}

fn holder(account: u64) -> Holder {
    Holder {
        account,
        name: "ada".into(),
    }
}

fn mistyped(code: &str) -> String {
    let (typed, last) = code.split_at(code.len() - 1);
    let last = if last == "0" { "1" } else { "0" };
    format!("{typed}{last}")
}

async fn found(device: &Device, code: &str) -> Request {
    Request::find(device, code).await.unwrap()
}

#[tokio::test]
async fn a_device_is_let_in_by_the_code_it_shows() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let request = found(&old, &joining.code().to_string()).await;
    assert_eq!(request.fingerprint(), crate::fingerprint(&new.key()));
    assert_eq!(request.approve(&old, ACCOUNT).await, Ok(()));

    let admission = Admission {
        network: POND.into(),
        scheme: Scheme::Ed25519,
        key: new.key(),
        generation: GENERATION,
        account: ACCOUNT,
        expires_at: u64::MAX,
    };
    let expected = Consent {
        key: old.key(),
        account: ACCOUNT,
        expires_at: u64::MAX,
        proof: [CONSENT_NAMESPACE, &admission.preimage()].concat(),
    };
    let add = async |consent: Consent| {
        assert_eq!(consent, expected);
        new.add_key(consent)
    };
    let next = joining.next(&new, add).await;
    assert_eq!(next, Ok(Next::Joined(holder(ACCOUNT))));
    assert_eq!(request.let_in(&old, ACCOUNT).await, Ok(()));
}

#[tokio::test]
async fn each_side_waits_until_a_block_changes_what_it_waits_for() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let request = found(&old, &joining.code().to_string()).await;
    let (let_in, heard, approved) = futures::join!(
        request.let_in(&old, ACCOUNT),
        new.hears(&mut joining),
        request.approve(&old, ACCOUNT),
    );
    assert_eq!(approved, Ok(()));
    assert_eq!(heard, Ok(Next::Joined(holder(ACCOUNT))));
    assert_eq!(let_in, Ok(()));
}

#[tokio::test]
async fn a_code_typed_wrong_is_said_and_the_right_one_still_lets_the_device_in() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let code = joining.code().to_string();
    for (typed, expected) in [
        (mistyped(&code), Next::Again(Unjoined::Unopened)),
        (code, Next::Joined(holder(ACCOUNT))),
    ] {
        let request = found(&old, &typed).await;
        assert_eq!(request.approve(&old, ACCOUNT).await, Ok(()));
        assert_eq!(new.hears(&mut joining).await, Ok(expected));
    }
}

#[tokio::test]
async fn an_answer_the_network_cannot_hand_over_leaves_the_device_waiting() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let request = found(&old, &joining.code().to_string()).await;
    for (unreadable, expected) in [
        (true, Next::Again(Unjoined::Unopened)),
        (false, Next::Joined(holder(ACCOUNT))),
    ] {
        new.chain().unreadable = unreadable;
        assert_eq!(request.approve(&old, ACCOUNT).await, Ok(()));
        assert_eq!(new.hears(&mut joining).await, Ok(expected));
    }
}

#[tokio::test]
async fn an_account_that_takes_no_such_key_is_said_and_the_device_goes_on_waiting() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let request = found(&old, &joining.code().to_string()).await;
    assert_eq!(request.approve(&old, ACCOUNT).await, Ok(()));
    let add = async |_: Consent| refused(reason::UNAUTHORIZED);
    let why = Fault::Refused(Refusal::new(reason::UNAUTHORIZED, "refused"));
    assert_eq!(
        joining.next(&new, add).await,
        Ok(Next::Again(Unjoined::NotTaken(ACCOUNT, why)))
    );
    assert_eq!(request.approve(&old, ACCOUNT).await, Ok(()));
    let heard = new.hears(&mut joining).await;
    assert_eq!(heard, Ok(Next::Joined(holder(ACCOUNT))));
}

#[tokio::test]
async fn a_request_that_took_every_answer_ends_for_both_sides() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let request = found(&old, &mistyped(&joining.code().to_string())).await;
    for _ in 0..TAKES {
        assert_eq!(request.approve(&old, ACCOUNT).await, Ok(()));
    }
    assert_eq!(request.approve(&old, ACCOUNT).await, Err(Unjoined::Spent));
    assert_eq!(new.hears(&mut joining).await, Err(Unjoined::Full));
}

#[tokio::test]
async fn a_request_taken_back_names_no_device_and_ends_for_both_sides() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let code = joining.code().to_string();
    let request = found(&old, &code).await;
    assert_eq!(new.stop_asking(joining.request()).await, Ok(()));

    assert_eq!(
        Request::find(&old, &code).await.err(),
        Some(Unjoined::NoneWaiting(POND.into()))
    );
    assert_eq!(new.hears(&mut joining).await, Err(Unjoined::Gone));
    let approved = request.approve(&old, ACCOUNT).await;
    assert_eq!(approved, Ok(()), "an earlier approval may have let it in");
    assert_eq!(request.let_in(&old, ACCOUNT).await, Err(Unjoined::Stopped));
    new.joins(ACCOUNT + 1);
    assert_eq!(
        request.let_in(&old, ACCOUNT).await,
        Err(Unjoined::Elsewhere(ACCOUNT + 1))
    );
}

#[tokio::test]
async fn a_later_request_at_the_place_is_another_devices() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    let code = joining.code().to_string();
    let request = found(&old, &code).await;
    let another = Device {
        pond: new.pond.clone(),
        key: 3,
    };
    another.shows().await;
    assert_eq!(new.hears(&mut joining).await, Err(Unjoined::Gone));
    assert_eq!(request.let_in(&old, ACCOUNT).await, Err(Unjoined::Stopped));
    assert_eq!(
        found(&old, &code).await.fingerprint(),
        crate::fingerprint(&another.key())
    );
}

#[tokio::test]
async fn a_code_no_device_would_find_is_never_shown() {
    let (new, _) = devices();
    for places_from in [1, PLACES] {
        new.chain().places_from = places_from;
        let landed = Landed::ask(&new).await.unwrap();
        let request = landed.request();
        assert_eq!(landed.found(&new).await.err(), Some(Unjoined::Misplaced));
        assert_eq!(new.stop_asking(request).await, Ok(()));
    }
}

#[tokio::test]
async fn a_request_of_a_kind_this_build_does_not_know_asks_for_its_update_and_is_another_devices() {
    let (new, old) = devices();
    let mut joining = new.shows().await;
    new.chain().later = true;
    let found = Request::find(&old, &joining.code().to_string()).await;
    assert_eq!(found.err(), Some(Unjoined::Unread));
    assert_eq!(new.hears(&mut joining).await, Err(Unjoined::Gone));
}

#[tokio::test]
async fn a_network_from_before_codes_and_a_text_that_is_no_code_are_said_so() {
    let (new, old) = devices();
    assert_eq!(takes_codes(&new).await, Ok(()));
    new.chain().before_codes = true;
    assert_eq!(takes_codes(&new).await, Err(Unjoined::BeforeCodes));
    assert_eq!(Landed::ask(&new).await.err(), Some(Unjoined::BeforeCodes));
    for (typed, expected) in [
        ("KQ4M-9XPT", Unjoined::BeforeCodes),
        ("KQ4M", Unjoined::NotACode),
    ] {
        assert_eq!(Request::find(&old, typed).await.err(), Some(expected));
    }
}
