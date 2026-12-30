use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use finding::Offer;
use finding::testkit::{FIRST, SECOND, founded_by};

use super::*;

fn offered(network: &str) -> Offered {
    let key = PrivateKey::from_seed(7);
    let offer = Offer {
        network: network.into(),
        sdp: "v=0".into(),
    };
    let offer = abi::open::Open::of(&offer);
    Offered {
        scheme: abi::Scheme::Ed25519,
        key: key.public_key().as_ref().to_vec(),
        signature: key.sign(OFFERING, offer.bytes()).as_ref().to_vec(),
        offer,
    }
}

fn id(founding: &Founding) -> String {
    founding.id().unwrap().authority()
}

#[test]
fn an_offer_counts_at_the_network_it_names_alone() {
    let this = founded_by(FIRST);
    let another = founded_by(SECOND);
    let offered = offered(&id(&this));
    assert_eq!(is_for(Some(&this), &offered), Ok(()));
    assert_eq!(is_for(Some(&another), &offered), Err(Turned::Unknown));
    assert_eq!(is_for(None, &offered), Err(Turned::Unknown));
}

#[test]
fn an_offer_counts_by_the_key_that_signed_it_alone() {
    let network = founded_by(FIRST);
    let offered = offered(&id(&network));
    let anothers = PrivateKey::from_seed(8).public_key();
    let taken = Offered {
        key: anothers.as_ref().to_vec(),
        ..offered.clone()
    };
    assert_eq!(is_for(Some(&network), &taken), Err(Turned::Unopened));
    let unsigned = Offered {
        signature: Vec::new(),
        ..offered
    };
    assert_eq!(is_for(Some(&network), &unsigned), Err(Turned::Unopened));
}

#[test]
fn a_page_hears_whether_a_network_is_unknown_or_away_or_its_link_opens_nothing() {
    let code = |turned| untaken(&Unasked::Turned(turned)).reason;
    assert_eq!(code(Turned::Unknown), reason::NOT_FOUND);
    assert_eq!(code(Turned::Away), reason::AWAY);
    assert_eq!(code(Turned::Unopened), reason::UNAUTHORIZED);
    let from_an_older_introducer = code(Turned::Unread);
    let from_an_older_computer = code(Turned::Unheard);
    assert_eq!(from_an_older_introducer, reason::UNSUPPORTED);
    assert_eq!(from_an_older_computer, reason::UNSUPPORTED);
}

#[test]
fn one_introducer_that_knows_a_network_is_away_tells_more_than_one_that_does_not_know_it() {
    let by = |seed| PrivateKey::from_seed(seed).public_key();
    let unfound = |turned| Unfound::Unasked(Unasked::Turned(turned));
    let unknown = (by(1), unfound(Turned::Unknown));
    let away = (by(2), unfound(Turned::Away));
    assert_eq!(nowhere(&[unknown, away]).reason, reason::AWAY);
    let unknown = (by(1), unfound(Turned::Unknown));
    assert_eq!(nowhere(&[unknown]).reason, reason::NOT_FOUND);
    assert_eq!(nowhere(&[]).reason, reason::UNSUPPORTED);
}
