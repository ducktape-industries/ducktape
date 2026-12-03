//! The computer's screen and input as placed code asks them through the screen and input host
//! calls: the app that embeds the halo hands a Desktop, and a halo handed none has no display.
use std::sync::Arc;

use abi::role::halo::{InputAsk, ScreenAsk, Shot};
use abi::{Refusal, reason};

pub trait Desktop: Send + Sync {
    fn shot(&self, ask: ScreenAsk) -> Result<Shot, String>;
    fn input(&self, ask: InputAsk) -> Result<(), String>;
}

pub(crate) type Shown = Option<Arc<dyn Desktop>>;

pub(crate) async fn shot(desktop: &Shown, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let ask: ScreenAsk = abi::decode(payload)?;
    let desktop = displayed(desktop)?;
    let shot = joined(tokio::task::spawn_blocking(move || desktop.shot(ask)).await)?;
    Ok(abi::encode(&shot))
}

pub(crate) async fn input(desktop: &Shown, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let ask: InputAsk = abi::decode(payload)?;
    let desktop = displayed(desktop)?;
    joined(tokio::task::spawn_blocking(move || desktop.input(ask)).await)?;
    Ok(abi::encode(&()))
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

    use super::*;

    #[derive(Default)]
    struct Fake {
        asked: Mutex<Vec<InputAsk>>,
        shots: Mutex<Vec<ScreenAsk>>,
    }

    impl Desktop for Fake {
        fn shot(&self, ask: ScreenAsk) -> Result<Shot, String> {
            let mut shots = self.shots.lock().map_err(|error| error.to_string())?;
            shots.push(ask);
            Ok(Shot {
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

    #[tokio::test]
    async fn a_halo_with_a_desktop_answers_its_shot_at_the_side_asked_and_hands_it_each_input() {
        let fake = Arc::new(Fake::default());
        let shown: Shown = Some(fake.clone());
        let asked = ScreenAsk { longest: Some(2) };
        let shot: Shot = abi::decode(&shot(&shown, &abi::encode(&asked)).await.unwrap()).unwrap();
        assert_eq!((shot.png, shot.width, shot.height), (vec![1, 2, 3], 2, 1));
        assert_eq!(shot.display, "main");
        assert_eq!(*fake.shots.lock().unwrap(), [asked]);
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
        let asked = abi::encode(&ScreenAsk { longest: None });
        assert_eq!(shot(&None, &asked).await.unwrap_err().reason, reason::UNSUPPORTED);
        let refused = input(&None, &typed).await.unwrap_err();
        assert_eq!(refused.reason, reason::UNSUPPORTED);
    }
}
