// This machine's git key for a chain: its own key, neither the app's device key nor the CLI's
// wallet, made by `git duck login` and kept by the OS keychain.

use std::path::{Path, PathBuf};

use commonware_codec::{Copying, DecodeExt as _, Encode as _};
use commonware_cryptography::{Signer as _, ed25519};
use ducklink::ChainId;
use zeroize::Zeroizing;

const SERVICE: &str = "dev.ducktape.git";

fn file_only() -> bool {
    std::env::var("DUCKTAPE_DEVICE_KEY_STORE").is_ok_and(|store| store == "file")
}

struct Place {
    entry: Option<keyring::Entry>,
    file: PathBuf,
}

fn place(chain: &ChainId) -> Result<Place, String> {
    let home = ducktape_home::root()?;
    let name = chain.authority();
    let entry = match file_only() {
        true => None,
        false => Some(
            keyring::Entry::new(SERVICE, &format!("git-key:{}:{name}", home.display()))
                .map_err(refused)?,
        ),
    };
    Ok(Place {
        entry,
        file: home.join("git").join(format!("{name}.key")),
    })
}

pub fn open(chain: &ChainId) -> Result<Option<ed25519::PrivateKey>, String> {
    let place = place(chain)?;
    load_in(place.entry.as_ref(), &place.file)
}

pub fn open_or_make(chain: &ChainId) -> Result<ed25519::PrivateKey, String> {
    let place = place(chain)?;
    open_or_make_in(place.entry.as_ref(), &place.file)
}

pub fn forget(chain: &ChainId) -> Result<bool, String> {
    let place = place(chain)?;
    forget_in(place.entry.as_ref(), &place.file)
}

fn open_or_make_in(
    entry: Option<&keyring::Entry>,
    file: &Path,
) -> Result<ed25519::PrivateKey, String> {
    match load_in(entry, file)? {
        Some(key) => Ok(key),
        None => mint(entry, file),
    }
}

fn kept(entry: &keyring::Entry) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    match entry.get_secret() {
        Ok(seed) => Ok(Some(Zeroizing::new(seed))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(refused(error)),
    }
}

fn refused(error: keyring::Error) -> String {
    let no_keyring = match cfg!(target_os = "linux") {
        true => {
            " If this machine has no keyring, set DUCKTAPE_DEVICE_KEY_STORE=file to keep git's key in a file."
        }
        false => "",
    };
    match error {
        keyring::Error::NoStorageAccess(_) => format!(
            "the system's key store is locked or has no keyring yet ({error}): unlock it or make one, then try again.{no_keyring}"
        ),
        keyring::Error::Ambiguous(_) => format!(
            "the system's key store holds more than one {SERVICE} key for this chain, so none is used: remove the one this machine doesn't use, then try again."
        ),
        _ => format!(
            "the system's key store said no or didn't answer ({error}): if it asks, allow git, then try again.{no_keyring}"
        ),
    }
}

fn decode(seed: &[u8]) -> Result<ed25519::PrivateKey, String> {
    ed25519::PrivateKey::decode(Copying(seed)).map_err(|_| "this machine's git key is damaged".to_string())
}

fn load_in(
    entry: Option<&keyring::Entry>,
    file: &Path,
) -> Result<Option<ed25519::PrivateKey>, String> {
    if let Some(entry) = entry
        && let Some(seed) = kept(entry)?
    {
        return decode(&seed).map(Some);
    }
    match std::fs::read(file) {
        Ok(seed) => decode(&Zeroizing::new(seed)).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("this machine's git key could not be read: {error}")),
    }
}

fn save_in(
    entry: Option<&keyring::Entry>,
    file: &Path,
    key: &ed25519::PrivateKey,
) -> Result<(), String> {
    match load_in(entry, file)? {
        Some(kept) if kept.public_key() == key.public_key() => return Ok(()),
        Some(_) => return Err("this machine already keeps another git key for this chain".into()),
        None => {}
    }
    let seed = Zeroizing::new(key.encode().to_vec());
    match entry {
        Some(entry) => entry.set_secret(&seed).map_err(refused),
        None => save_file(file, &seed),
    }
}

fn save_file(path: &Path, seed: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let kept = || -> std::io::Result<()> {
        let dir = path.parent().expect("a key file sits in a directory");
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(seed)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    };
    kept().map_err(|error| format!("this machine's git key could not be kept: {error}"))
}

fn mint(entry: Option<&keyring::Entry>, file: &Path) -> Result<ed25519::PrivateKey, String> {
    let seed = Zeroizing::new(rand::random::<[u8; 32]>());
    let key = decode(seed.as_slice())?;
    save_in(entry, file, &key)?;
    Ok(key)
}

fn forget_in(entry: Option<&keyring::Entry>, file: &Path) -> Result<bool, String> {
    let mut forgot = false;
    if let Some(entry) = entry {
        match entry.delete_credential() {
            Ok(()) => forgot = true,
            Err(keyring::Error::NoEntry) => {}
            Err(error) => return Err(refused(error)),
        }
    }
    match std::fs::remove_file(file) {
        Ok(()) => forgot = true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("this machine's git key file stays: {error}")),
    }
    Ok(forgot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(held: Option<&ed25519::PrivateKey>, error: Option<keyring::Error>) -> keyring::Entry {
        let mock = keyring::mock::MockCredential::default();
        mock.inner.lock().unwrap().get_mut().secret = held.map(|key| key.encode().to_vec());
        if let Some(error) = error {
            mock.set_error(error);
        }
        keyring::Entry::new_with_credential(Box::new(mock))
    }

    fn held(entry: &keyring::Entry) -> Option<Vec<u8>> {
        let mock: &keyring::mock::MockCredential = entry.get_credential().downcast_ref().unwrap();
        mock.inner.lock().unwrap().get_mut().secret.clone()
    }

    fn platform(text: &str) -> Box<dyn std::error::Error + Send + Sync> {
        text.into()
    }

    #[test]
    fn a_kept_key_loads_back_the_same_and_only_its_owner_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("git").join("dognet-b5b6ea90.key");
        assert!(load_in(None, &file).unwrap().is_none());
        let made = open_or_make_in(None, &file).unwrap();
        let again = open_or_make_in(None, &file).unwrap();
        assert_eq!(made.public_key(), again.public_key());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "readable by others: {mode:o}");
        }
        assert!(forget_in(None, &file).unwrap());
        assert!(!forget_in(None, &file).unwrap());
        assert!(load_in(None, &file).unwrap().is_none());
    }

    #[test]
    fn a_store_that_refuses_never_mints_writes_or_forgets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("git").join("dognet-b5b6ea90.key");
        let kept_key = decode(&[3u8; 32]).unwrap();
        let refusals = || {
            [
                keyring::Error::NoStorageAccess(platform("prompt dismissed")),
                keyring::Error::PlatformFailure(platform("errSecAuthFailed")),
                keyring::Error::Ambiguous(Vec::new()),
            ]
        };
        for refusal in refusals() {
            let shown = refusal.to_string();
            let two_keys = matches!(refusal, keyring::Error::Ambiguous(_));
            let entry = store(Some(&kept_key), Some(refusal));
            let sentence = open_or_make_in(Some(&entry), &file).expect_err(&shown);
            assert!(sentence.contains("try again"), "{shown}: {sentence}");
            assert_eq!(
                sentence.contains("DUCKTAPE_DEVICE_KEY_STORE=file"),
                cfg!(target_os = "linux") && !two_keys,
                "{shown}: {sentence}"
            );
            assert_eq!(held(&entry).as_deref(), Some(kept_key.encode().as_ref()));
            assert!(!file.exists(), "{shown}: a key went to the file");
        }
        for refusal in refusals() {
            let entry = store(Some(&kept_key), Some(refusal));
            assert!(forget_in(Some(&entry), &file).is_err());
            assert_eq!(held(&entry).as_deref(), Some(kept_key.encode().as_ref()));
        }
    }

    #[test]
    fn a_store_that_holds_nothing_gets_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dognet-b5b6ea90.key");
        let entry = store(None, None);
        assert!(load_in(Some(&entry), &file).unwrap().is_none());
        let made = open_or_make_in(Some(&entry), &file).unwrap();
        assert_eq!(held(&entry).as_deref(), Some(made.encode().as_ref()));
        let again = open_or_make_in(Some(&entry), &file).unwrap();
        assert_eq!(made.public_key(), again.public_key());
        assert!(!file.exists());
        assert!(forget_in(Some(&entry), &file).unwrap());
        assert!(held(&entry).is_none());
    }

    #[test]
    fn a_key_is_never_kept_over_another() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dognet-b5b6ea90.key");
        let (kept_key, other) = (decode(&[3u8; 32]).unwrap(), decode(&[4u8; 32]).unwrap());
        let entry = store(Some(&kept_key), None);
        assert!(save_in(Some(&entry), &file, &other).is_err());
        assert_eq!(held(&entry).as_deref(), Some(kept_key.encode().as_ref()));
        save_file(&file, &kept_key.encode()).unwrap();
        assert!(save_in(None, &file, &other).is_err());
        assert!(save_in(Some(&store(None, None)), &file, &other).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), kept_key.encode().as_ref());
    }
}
