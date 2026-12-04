//! The computer's screen and input as placed code asks them through the screen and input host
//! calls: the app that embeds the halo hands a Desktop, and a halo handed none has no display.
use std::sync::Arc;

use abi::role::halo::{InputAsk, ScreenAsk, Shot};
use abi::{ProgramId, Refusal, reason};
use delivery::age::Recipient;
use rand::RngCore as _;
use rand::rngs::OsRng;

pub struct Captured {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub display: String,
}

pub trait Desktop: Send + Sync {
    fn shot(&self, longest: Option<u32>) -> Result<Captured, String>;
    fn input(&self, ask: InputAsk) -> Result<(), String>;
}

pub(crate) type Shown = Option<Arc<dyn Desktop>>;

pub(crate) async fn shot(desktop: &Shown, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let ask: ScreenAsk = abi::decode(payload)?;
    let to = recipients(&ask.to)?;
    let desktop = displayed(desktop)?;
    let longest = ask.longest;
    let captured = joined(tokio::task::spawn_blocking(move || desktop.shot(longest)).await)?;
    let sealed = sealed(&to, ask.opener, ask.bound, captured.png)?;
    Ok(abi::encode(&Shot {
        sealed,
        width: captured.width,
        height: captured.height,
        display: captured.display,
    }))
}

pub(crate) async fn input(desktop: &Shown, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let ask: InputAsk = abi::decode(payload)?;
    let desktop = displayed(desktop)?;
    joined(tokio::task::spawn_blocking(move || desktop.input(ask)).await)?;
    Ok(abi::encode(&()))
}

fn recipients(nodes: &[[u8; delivery::KEY]]) -> Result<Vec<Recipient>, Refusal> {
    let invalid = |why: String| Refusal::new(reason::INVALID_INPUT, why);
    if nodes.is_empty() {
        return Err(invalid("a shot is sealed to no node".to_owned()));
    }
    let recipient = |node: &[u8; delivery::KEY]| {
        let key = delivery::node_recipient(node).map_err(|refused| {
            invalid(format!(
                "node {} is no recipient: {refused}",
                abi::hex(node)
            ))
        })?;
        let mut ephemeral_secret = [0; delivery::KEY];
        OsRng.fill_bytes(&mut ephemeral_secret);
        Ok(Recipient {
            key,
            ephemeral_secret,
        })
    };
    nodes.iter().map(recipient).collect()
}

fn sealed(
    to: &[Recipient],
    opener: ProgramId,
    bound: Vec<u8>,
    png: Vec<u8>,
) -> Result<Vec<u8>, Refusal> {
    let mut file_key = [0; delivery::FILE_KEY];
    let mut nonce = [0; delivery::PAYLOAD_NONCE];
    OsRng.fill_bytes(&mut file_key);
    OsRng.fill_bytes(&mut nonce);
    let plain = abi::encode(&(opener, abi::encode(&(bound, png))));
    delivery::age::seal(to, &file_key, &nonce, &plain).map_err(|refused| {
        Refusal::new(
            reason::WRONG_STATE,
            format!("the shot does not seal: {refused}"),
        )
    })
}

fn displayed(desktop: &Shown) -> Result<Arc<dyn Desktop>, Refusal> {
    let undisplayed = || Refusal::new(reason::UNSUPPORTED, "this halo has no display".to_owned());
    desktop.clone().ok_or_else(undisplayed)
}

fn joined<T>(ran: Result<Result<T, String>, tokio::task::JoinError>) -> Result<T, Refusal> {
    let ran = ran.map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
    ran.map_err(|why| Refusal::new(reason::WRONG_STATE, why))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use abi::role::halo::{Button, Key, Pixel, Seen};
    use commonware_codec::Encode as _;
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::*;

    #[derive(Default)]
    struct Fake {
        asked: Mutex<Vec<InputAsk>>,
        shots: Mutex<Vec<Option<u32>>>,
    }

    impl Desktop for Fake {
        fn shot(&self, longest: Option<u32>) -> Result<Captured, String> {
            let mut shots = self.shots.lock().map_err(|error| error.to_string())?;
            shots.push(longest);
            Ok(Captured {
                png: vec![1, 2, 3],
                width: 2,
                height: 1,
                display: "main".to_owned(),
            })
        }

        fn input(&self, ask: InputAsk) -> Result<(), String> {
            let mut asked = self.asked.lock().map_err(|error| error.to_string())?;
            asked.push(ask);
            Ok(())
        }
    }

    fn node(seed: u64) -> ([u8; delivery::KEY], [u8; delivery::KEY]) {
        let key = PrivateKey::from_seed(seed);
        let mut secret = [0; delivery::KEY];
        secret.copy_from_slice(&key.encode());
        let mut public = [0; delivery::KEY];
        public.copy_from_slice(&key.public_key().encode());
        (secret, public)
    }

    fn screen(longest: Option<u32>, to: Vec<[u8; delivery::KEY]>) -> Vec<u8> {
        abi::encode(&ScreenAsk {
            longest,
            to,
            opener: "model".to_owned(),
            bound: b"harness 7 node".to_vec(),
        })
    }

    #[tokio::test]
    async fn a_shot_opens_for_each_node_it_names_to_the_program_and_bound_named_and_for_no_other() {
        let fake = Arc::new(Fake::default());
        let shown: Shown = Some(fake.clone());
        let (first, second, other) = (node(1), node(2), node(3));
        let asked = screen(Some(2), vec![first.1, second.1]);
        let shot: Shot = abi::decode(&shot(&shown, &asked).await.unwrap()).unwrap();
        assert_eq!((shot.width, shot.height), (2, 1));
        assert_eq!(shot.display, "main");
        assert_eq!(*fake.shots.lock().unwrap(), [Some(2)]);
        let taken = abi::encode(&(b"harness 7 node".to_vec(), vec![1u8, 2, 3]));
        let opened = ("model".to_owned(), taken);
        for (seed, _) in [first, second] {
            let plain = delivery::open_as_node(&seed, &shot.sealed).unwrap();
            assert_eq!(abi::decode::<(ProgramId, Vec<u8>)>(&plain).unwrap(), opened);
        }
        let refused = delivery::open_as_node(&other.0, &shot.sealed);
        assert_eq!(refused, Err(delivery::Refused::Unopenable));
    }

    #[tokio::test]
    async fn a_shot_sealed_to_no_node_or_to_no_key_is_refused_before_the_screen_is_read() {
        let fake = Arc::new(Fake::default());
        let shown: Shown = Some(fake.clone());
        let mut identity = [0; delivery::KEY];
        identity[0] = 1;
        for to in [Vec::new(), vec![node(1).1, identity]] {
            let refused = shot(&shown, &screen(None, to)).await.unwrap_err();
            assert_eq!(refused.reason, reason::INVALID_INPUT);
        }
        assert!(fake.shots.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_halo_with_a_desktop_hands_it_each_input() {
        let fake = Arc::new(Fake::default());
        let shown: Shown = Some(fake.clone());
        let click = InputAsk::Click {
            at: Pixel { x: 1, y: 0 },
            seen: Seen {
                width: 2,
                height: 1,
            },
            button: Button::Left,
            count: 2,
        };
        let chord = InputAsk::Key {
            keys: vec![Key::Control, Key::Char("c".to_owned())],
        };
        input(&shown, &abi::encode(&click)).await.unwrap();
        input(&shown, &abi::encode(&chord)).await.unwrap();
        assert_eq!(*fake.asked.lock().unwrap(), [click, chord]);
    }

    #[tokio::test]
    async fn a_halo_with_no_desktop_refuses_both_as_unsupported() {
        let typed = abi::encode(&InputAsk::Type {
            text: "hi".to_owned(),
        });
        let asked = screen(None, vec![node(1).1]);
        assert_eq!(
            shot(&None, &asked).await.unwrap_err().reason,
            reason::UNSUPPORTED
        );
        let refused = input(&None, &typed).await.unwrap_err();
        assert_eq!(refused.reason, reason::UNSUPPORTED);
    }
}
