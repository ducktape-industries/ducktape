//! What the node says itself while it founds a network, in each language it is written in. Words that
//! came from elsewhere (a system's error, the pack's sentence) stay as they came.

use std::fmt::Display;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tongue {
    English,
    Korean,
}

impl Tongue {
    pub(crate) fn among(languages: &[String]) -> Tongue {
        match abi::locale::pick(languages, "en", &["ko"]) {
            "ko" => Tongue::Korean,
            _ => Tongue::English,
        }
    }
}

/// One value for each language the node is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Both<T> {
    english: T,
    korean: T,
}

pub(crate) type Phrase = Both<String>;

impl<T> Both<T> {
    pub(crate) const fn new(english: T, korean: T) -> Both<T> {
        Both { english, korean }
    }

    pub(crate) fn each(make: impl Fn(Tongue) -> T) -> Both<T> {
        Both::new(make(Tongue::English), make(Tongue::Korean))
    }

    pub(crate) fn of(&self, tongue: Tongue) -> &T {
        match tongue {
            Tongue::English => &self.english,
            Tongue::Korean => &self.korean,
        }
    }
}

impl<T: Clone> Both<T> {
    /// What reads the same in every language: a name, or words that came from elsewhere.
    pub(crate) fn as_is(said: T) -> Both<T> {
        Both::new(said.clone(), said)
    }
}

impl From<Both<&str>> for Phrase {
    fn from(said: Both<&str>) -> Phrase {
        phrase(said.english, said.korean)
    }
}

pub(crate) fn phrase(english: impl Into<String>, korean: impl Into<String>) -> Phrase {
    Both::new(english.into(), korean.into())
}

/// A fault's own words, which come in English: alone for who reads English, and under a Korean
/// sentence saying what did not work for who reads Korean. What tells the founder what to do is no
/// fault but the node's own sentence, a `phrase`.
pub(crate) fn fault(korean: &str, why: impl Display) -> Phrase {
    phrase(format!("{why}"), format!("{korean}: {why}"))
}

/// Why the programs this node was given could not be read.
pub(crate) fn unread(why: impl Display) -> Phrase {
    fault("받은 프로그램을 읽지 못했습니다", why)
}
