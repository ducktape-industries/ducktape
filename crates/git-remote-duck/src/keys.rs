// This machine's git key for a chain: its own key, neither the app's device key nor the CLI's
// wallet, made by the first push there and kept where keystore keeps a device's key. keystore says
// what stopped one, and git's words for it are here.

use std::path::Path;
use std::sync::Arc;

use ducklink::ChainId;
use keyscheme::Signer;
use keystore::Kind;
use keystore::device::{Place, Refusal, file_only};

const SERVICE: &str = "dev.ducktape.git";

fn places(chain: &ChainId) -> Result<[Place; 2], String> {
    let home = ducktape_home::root()?;
    let name = chain.authority();
    let [classical, quantum] = Kind::ALL.map(|kind| place(&home, &name, kind));
    Ok([classical?, quantum?])
}

fn place(home: &Path, name: &str, kind: Kind) -> Result<Place, String> {
    let (account, file) = match kind {
        Kind::Ed25519 => ("git-key", format!("{name}.key")),
        Kind::MlDsa65 => ("git-key-mldsa65", format!("{name}-mldsa65.key")),
    };
    let file = ducktape_home::git_keys(home).join(file);
    match file_only() {
        true => Ok(Place::in_file(kind, file)),
        false => Place::in_os(
            SERVICE,
            kind,
            &format!("{account}:{}:{name}", home.display()),
            file,
        )
        .map_err(words),
    }
}

fn words(refusal: Refusal) -> String {
    let no_keyring = match cfg!(target_os = "linux") {
        true => {
            " If this machine has no keyring, set DUCKTAPE_DEVICE_KEY_STORE=file to keep the key in a file."
        }
        false => "",
    };
    match refusal {
        Refusal::Locked => format!(
            "The system's key store is locked or has no keyring yet. Unlock it or make one, then try again.{no_keyring}"
        ),
        Refusal::Several => format!(
            "The system's key store holds more than one {SERVICE} key for this network, so none is used. Remove the one this machine doesn't use, then try again."
        ),
        Refusal::Unanswered => format!(
            "The system's key store said no or didn't answer. If it asks, allow git, then try again.{no_keyring}"
        ),
        Refusal::Elsewhere | Refusal::NotMarked => {
            "This machine's git key is kept where this git can't open it.".into()
        }
        Refusal::Damaged => "This machine's git key is damaged.".into(),
        Refusal::Another => {
            "This machine keeps another git key for this network already, so this one isn't kept."
                .into()
        }
        Refusal::TakenAway => {
            "This machine's git key was taken away while it was being kept. Try again.".into()
        }
        Refusal::Unread(error) => format!("This machine's git key could not be read: {error}"),
        Refusal::Unkept(error) => format!("This machine's git key could not be kept: {error}"),
        Refusal::NotForgotten(error) => format!("This machine's git key's file stays: {error}"),
    }
}

pub fn open(chain: &ChainId) -> Result<Option<Arc<dyn Signer>>, String> {
    open_in(&places(chain)?)
}

pub fn open_or_make(chain: &ChainId, asked: Option<Kind>) -> Result<Arc<dyn Signer>, String> {
    open_or_make_in(&places(chain)?, asked)
}

pub fn forget(chain: &ChainId) -> Result<bool, String> {
    forget_in(&places(chain)?)
}

fn open_in(places: &[Place]) -> Result<Option<Arc<dyn Signer>>, String> {
    for place in places {
        if let Some(key) = place.open().map_err(words)? {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

fn open_or_make_in(places: &[Place; 2], asked: Option<Kind>) -> Result<Arc<dyn Signer>, String> {
    let Some(key) = open_in(places)? else {
        let [classical, quantum] = places;
        let place = match asked.unwrap_or(Kind::MlDsa65) {
            Kind::Ed25519 => classical,
            Kind::MlDsa65 => quantum,
        };
        return place.make().map_err(words);
    };
    let held = Kind::of(key.scheme());
    let another = asked.filter(|asked| Some(*asked) != held);
    match (another, held) {
        (Some(asked), Some(held)) => Err(format!(
            "this machine's git key for this chain is an {held} key already, not {asked}: \
             `git duck logout --remove` takes it off its account and forgets it"
        )),
        _ => Ok(key),
    }
}

fn forget_in(places: &[Place]) -> Result<bool, String> {
    let mut forgot = false;
    for place in places {
        forgot |= place.forget().map_err(words)?;
    }
    Ok(forgot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyscheme::KeyScheme;

    fn in_files(folder: &Path) -> [Place; 2] {
        [("classical", Kind::Ed25519), ("quantum", Kind::MlDsa65)]
            .map(|(name, kind)| Place::in_file(kind, folder.join(name)))
    }

    #[test]
    fn a_new_git_key_is_ml_dsa65_unless_told_and_one_kept_stays_what_it_is() {
        for (asked, made) in [
            (None, KeyScheme::MlDsa65),
            (Some(Kind::MlDsa65), KeyScheme::MlDsa65),
            (Some(Kind::Ed25519), KeyScheme::Ed25519),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let places = in_files(folder.path());
            assert!(open_in(&places).unwrap().is_none());
            let key = open_or_make_in(&places, asked).unwrap();
            assert_eq!(key.scheme(), made);
            let again = open_or_make_in(&places, None).unwrap();
            assert_eq!(again.public_key(), key.public_key());
            let other = Kind::ALL.into_iter().find(|kind| kind.scheme() != made);
            assert!(open_or_make_in(&places, other).is_err());
            let still = open_in(&places).unwrap().unwrap();
            assert_eq!(still.public_key(), key.public_key());
            assert!(forget_in(&places).unwrap());
            assert!(!forget_in(&places).unwrap());
            assert!(open_in(&places).unwrap().is_none());
        }
    }

    #[test]
    fn a_locked_or_silent_store_names_the_way_without_one_and_two_keys_in_it_do_not() {
        for (refusal, names_it) in [
            (Refusal::Locked, true),
            (Refusal::Unanswered, true),
            (Refusal::Several, false),
        ] {
            let sentence = words(refusal);
            assert!(sentence.contains("try again"), "{sentence}");
            assert_eq!(
                sentence.contains("DUCKTAPE_DEVICE_KEY_STORE=file"),
                cfg!(target_os = "linux") && names_it,
                "{sentence}"
            );
        }
    }
}
