use abi::carrier::halo::Read;
use abi::{Refusal, reason};

use super::{Moved, Telling, Untaken};

const EPOCH: u64 = 64;
const HALO: Option<&str> = Some("halo");

#[derive(Debug, borsh::BorshDeserialize)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
enum OlderRead {
    Lanes = 0,
    Coordinators = 5,
}

fn an_older_node() -> Result<(), Untaken> {
    let asked = abi::encode(&Read::Runs { key: vec![7; 32] });
    let refusal = abi::decode::<OlderRead>(&asked).unwrap_err();
    assert_eq!(refusal.sentence, "Unexpected variant tag: 7");
    Err(node_client::Error::Refused(refusal).into())
}

fn runs(version: u64) -> Result<(), Untaken> {
    let sentence = format!("this one runs {version}");
    let refusal = Refusal::new(reason::UNSUPPORTED, sentence);
    Err(node_client::Error::Refused(refusal).into())
}

fn refused() -> Result<(), Untaken> {
    Err(Refusal::new(reason::UNAUTHORIZED, "the key is stopped").into())
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Heard {
    asks: Vec<u64>,
    lines: usize,
}

fn heads(
    telling: &mut Telling,
    heights: std::ops::Range<u64>,
    node: impl Fn(u64) -> Result<(), Untaken>,
) -> Heard {
    let mut heard = Heard::default();
    for height in heights {
        if telling.due(height) {
            heard.asks.push(height);
            heard.lines += usize::from(telling.answered(height, node(height)).is_some());
        }
    }
    heard
}

fn heard(asks: &[u64], lines: usize) -> Heard {
    Heard {
        asks: asks.to_vec(),
        lines,
    }
}

#[test]
fn a_node_older_than_the_question_is_asked_once_and_again_only_as_its_networks_version_begins() {
    let mut telling = Telling::new();
    let older = |_| an_older_node();
    assert_eq!(heads(&mut telling, 1..10 * EPOCH, older), heard(&[1], 1));
    let begins = 12 * EPOCH;
    telling.moved(&Moved::Version { begins }, HALO);
    let waiting = heads(&mut telling, 10 * EPOCH..begins, older);
    assert_eq!(waiting, heard(&[], 0));
    let begun = heads(&mut telling, begins..20 * EPOCH, |_| Ok(()));
    assert_eq!(begun, heard(&[begins], 0));
    telling.moved(&Moved::EveryCode, HALO);
    let recorded = heads(&mut telling, 20 * EPOCH..30 * EPOCH, older);
    assert_eq!(recorded, heard(&[], 0));
}

#[test]
fn a_network_that_begins_a_version_still_below_is_said_again_and_a_node_that_still_does_not_know_is_not()
 {
    let begins = 5 * EPOCH;
    let version = |height| if height < begins { 3 } else { 4 };
    let mut telling = Telling::new();
    telling.moved(&Moved::Version { begins }, HALO);
    let below = heads(&mut telling, 1..10 * EPOCH, |height| runs(version(height)));
    assert_eq!(below, heard(&[1, begins], 2));

    let mut telling = Telling::new();
    telling.moved(&Moved::Version { begins }, HALO);
    let unknown = heads(&mut telling, 1..10 * EPOCH, |_| an_older_node());
    assert_eq!(unknown, heard(&[1, begins], 1));
}

#[test]
fn a_version_that_began_before_the_halo_asked_is_no_news() {
    let mut telling = Telling::new();
    assert_eq!(heads(&mut telling, 100..101, |_| runs(3)), heard(&[100], 1));
    telling.moved(&Moved::Version { begins: 64 }, HALO);
    assert_eq!(heads(&mut telling, 101..900, |_| runs(3)), heard(&[], 0));
}

#[test]
fn an_unknown_question_is_asked_again_as_the_halo_programs_code_or_the_node_may_be_another() {
    let mut telling = Telling::new();
    let older = |_| an_older_node();
    assert_eq!(heads(&mut telling, 1..2, older), heard(&[1], 1));
    for unrelated in [Moved::Codes(vec!["chat".to_owned()]), Moved::Placements(7)] {
        telling.moved(&unrelated, HALO);
        assert_eq!(heads(&mut telling, 2..3, older), heard(&[], 0));
    }
    let of_halo = Moved::Codes(vec!["chat".to_owned(), "halo".to_owned()]);
    for changed in [of_halo, Moved::EveryCode] {
        telling.moved(&changed, HALO);
        assert_eq!(heads(&mut telling, 3..9, older), heard(&[3], 0));
    }
}

#[test]
fn a_question_asked_early_for_a_reconnect_is_still_asked_as_the_voted_version_begins() {
    let begins = 5 * EPOCH;
    let mut telling = Telling::new();
    assert_eq!(heads(&mut telling, 1..2, |_| runs(3)), heard(&[1], 1));
    telling.moved(&Moved::Version { begins }, HALO);
    telling.moved(&Moved::EveryCode, HALO);
    let asked = heads(&mut telling, 2..10 * EPOCH, |height| {
        match height < begins {
            true => runs(3),
            false => Ok(()),
        }
    });
    assert_eq!(asked, heard(&[2, begins], 0));
}

#[test]
fn a_refused_record_is_told_again_once_the_halos_row_moves() {
    let mut telling = Telling::new();
    assert_eq!(heads(&mut telling, 1..500, |_| refused()), heard(&[1], 1));
    telling.moved(&Moved::Placements(7), HALO);
    assert_eq!(heads(&mut telling, 500..900, |_| Ok(())), heard(&[500], 0));
    telling.forgotten();
    assert_eq!(heads(&mut telling, 900..999, |_| Ok(())), heard(&[900], 0));
}

#[test]
fn a_node_that_does_not_answer_is_asked_at_its_next_head_and_nothing_is_said() {
    let mut telling = Telling::new();
    let away = |height| match height < 4 {
        true => Err(node_client::Error::Closed.into()),
        false => Ok(()),
    };
    assert_eq!(heads(&mut telling, 1..9, away), heard(&[1, 2, 3, 4], 0));
}
