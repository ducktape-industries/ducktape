use std::cell::{Cell, RefCell};
use std::mem::discriminant;
use std::rc::Rc;

use keyring_core::mock::Cred;

use super::*;

type Said = &'static str;

const KEPT: [u8; 32] = [3; 32];
const OTHER: [u8; 32] = [4; 32];

#[derive(Default)]
struct Safe {
    held: RefCell<Option<Vec<u8>>>,
    copies: Cell<Option<Shut<Said>>>,
    adds: Option<Shut<Said>>,
    unseen: Cell<bool>,
}

impl Safe {
    fn holding(seed: [u8; 32]) -> Safe {
        Safe {
            held: RefCell::new(Some(seed.to_vec())),
            ..Safe::default()
        }
    }

    fn held(&self) -> Option<Vec<u8>> {
        self.held.borrow().clone()
    }
}

struct Shared(Rc<Safe>);

impl Front for Shared {
    type Refusal = Said;

    fn copy(&self) -> Result<Option<Secret>, Shut<Said>> {
        if let Some(shut) = self.0.copies.take() {
            return Err(shut);
        }
        match self.0.unseen.take() {
            true => Ok(None),
            false => Ok(self.0.held().map(Zeroizing::new)),
        }
    }

    fn add(&self, seed: &[u8]) -> Result<Added, Shut<Said>> {
        if let Some(shut) = &self.0.adds {
            return Err(shut.clone());
        }
        if self.0.held().is_some() {
            return Ok(Added::Occupied);
        }
        self.0.held.replace(Some(seed.to_vec()));
        Ok(Added::Kept)
    }

    fn delete(&self) -> Result<bool, Shut<Said>> {
        match self.0.copies.take() {
            Some(shut) => Err(shut),
            None => Ok(self.0.held.take().is_some()),
        }
    }
}

struct Bench {
    folder: tempfile::TempDir,
    store: Arc<Cred>,
}

fn bench(held: Option<&[u8]>) -> Bench {
    let store = Cred {
        specifiers: ("dev.ducktape.test".into(), "device-key:test".into()),
        inner: Default::default(),
    };
    store.inner.lock().unwrap().get_mut().secret = held.map(<[u8]>::to_vec);
    Bench {
        folder: tempfile::tempdir().unwrap(),
        store: Arc::new(store),
    }
}

impl Bench {
    fn file(&self) -> PathBuf {
        self.folder.path().join("network").join("device.key")
    }

    fn filed(&self) -> Option<Vec<u8>> {
        std::fs::read(self.file()).ok()
    }

    fn file_holds(&self, seed: [u8; 32]) {
        crate::new_file(&self.file(), &seed).unwrap();
    }

    fn stored(&self) -> Option<Vec<u8>> {
        self.store.inner.lock().unwrap().get_mut().secret.clone()
    }

    fn in_os(&self) -> Place<Said> {
        Place {
            entry: Some(Entry::new_with_credential(self.store.clone())),
            ..self.in_file()
        }
    }

    fn in_file(&self) -> Place<Said> {
        Place::in_file(Kind::Ed25519, self.file())
    }

    fn behind(&self, safe: &Rc<Safe>) -> Place<Said> {
        self.in_os().behind(Box::new(Shared(safe.clone())))
    }
}

fn public(seed: [u8; 32]) -> Vec<u8> {
    Kind::Ed25519.signer(&seed).public_key()
}

fn opened(place: &Place<Said>) -> Result<Option<Vec<u8>>, Refusal<Said>> {
    place.open().map(|key| key.map(|key| key.public_key()))
}

fn made(place: &Place<Said>) -> Result<Vec<u8>, Refusal<Said>> {
    place.make().map(|key| key.public_key())
}

fn refusals() -> [(Error, Refusal<Said>); 3] {
    [
        (
            Error::NoStorageAccess("prompt dismissed".into()),
            Refusal::Locked,
        ),
        (
            Error::PlatformFailure("errSecAuthFailed".into()),
            Refusal::Unanswered,
        ),
        (Error::Ambiguous(Vec::new()), Refusal::Several),
    ]
}

#[test]
fn a_kept_file_opens_the_same_and_only_its_owner_reads_it() {
    let bench = bench(None);
    let place = bench.in_file();
    assert_eq!(opened(&place).unwrap(), None);
    let first = made(&place).unwrap();
    assert_eq!(made(&place).unwrap(), first);
    assert_eq!(opened(&place).unwrap(), Some(first));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(bench.file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "readable by others: {mode:o}");
    }
    assert!(place.forget().unwrap());
    assert!(!place.forget().unwrap());
    assert_eq!(opened(&place).unwrap(), None);
}

#[test]
fn a_key_of_each_kind_is_kept_as_its_seed_and_signs_as_its_scheme() {
    for kind in Kind::ALL {
        let bench = bench(None);
        let place = Place {
            kind,
            ..bench.in_os()
        };
        let key = place.make().unwrap();
        assert_eq!(key.scheme(), kind.scheme());
        assert_eq!(bench.stored().unwrap().len(), 32);
        assert_eq!(opened(&place).unwrap(), Some(key.public_key()));
        assert_eq!(bench.filed(), None);
    }
}

#[test]
fn a_store_that_refuses_says_which_it_was_and_never_makes_writes_or_forgets() {
    type Act = fn(&Place<Said>) -> Refusal<Said>;
    let acts: [Act; 2] = [
        |place| made(place).unwrap_err(),
        |place| place.forget().unwrap_err(),
    ];
    for act in acts {
        for (error, said) in refusals() {
            let bench = bench(Some(&KEPT));
            bench.store.set_error(error);
            let refusal = act(&bench.in_os());
            assert_eq!(discriminant(&refusal), discriminant(&said), "{refusal:?}");
            assert_eq!(bench.stored().as_deref(), Some(KEPT.as_slice()));
            assert_eq!(bench.filed(), None);
        }
    }
}

#[test]
fn a_key_is_never_kept_over_another() {
    let other = || Zeroizing::new(OTHER);
    let in_store = bench(Some(&KEPT));
    assert!(in_store.in_os().keep(other()).is_err());
    in_store.in_os().keep(Zeroizing::new(KEPT)).unwrap();
    assert_eq!(in_store.stored().as_deref(), Some(KEPT.as_slice()));

    let in_file = bench(None);
    in_file.file_holds(KEPT);
    assert!(in_file.in_file().keep(other()).is_err());
    assert!(in_file.in_os().keep(other()).is_err());
    assert_eq!(in_file.filed().as_deref(), Some(KEPT.as_slice()));
    assert_eq!(in_file.stored(), None);

    let safe = Rc::new(Safe::holding(KEPT));
    let in_front = bench(None);
    assert!(in_front.behind(&safe).keep(other()).is_err());
    in_front.behind(&safe).keep(Zeroizing::new(KEPT)).unwrap();
    assert_eq!(safe.held().as_deref(), Some(KEPT.as_slice()));
    assert_eq!(in_front.stored(), None);
}

#[test]
fn a_file_made_meanwhile_by_another_process_is_the_key() {
    let bench = bench(None);
    bench.file_holds(KEPT);
    let kept = bench.in_file().placed(Zeroizing::new(OTHER)).unwrap();
    assert_eq!(*kept, KEPT);
    assert_eq!(bench.filed().as_deref(), Some(KEPT.as_slice()));
}

#[test]
fn a_key_moves_in_front_once_and_leaves_no_copy_an_older_build_opens() {
    let bench = bench(Some(&KEPT));
    let safe = Rc::new(Safe::default());
    for _ in 0..2 {
        assert_eq!(opened(&bench.behind(&safe)).unwrap(), Some(public(KEPT)));
        assert_eq!(safe.held().as_deref(), Some(KEPT.as_slice()));
        assert_eq!(bench.stored().as_deref(), Some(MOVED));
    }
    bench.behind(&safe).keep(Zeroizing::new(KEPT)).unwrap();
    let another = bench.behind(&safe).keep(Zeroizing::new(OTHER));
    assert!(matches!(another, Err(Refusal::Another)), "{another:?}");
    assert_eq!(safe.held().as_deref(), Some(KEPT.as_slice()));
    let unopened = made(&bench.in_os());
    assert!(matches!(unopened, Err(Refusal::Elsewhere)), "{unopened:?}");
    assert!(bench.in_os().keep(Zeroizing::new(OTHER)).is_err());
    assert_eq!(bench.stored().as_deref(), Some(MOVED));
}

#[test]
fn a_failed_move_leaves_the_key_where_it_was() {
    let bench = bench(Some(&KEPT));
    let safe = Rc::new(Safe {
        adds: Some(Shut::Refused("locked")),
        ..Safe::default()
    });
    let unmoved = made(&bench.behind(&safe));
    assert!(
        matches!(unmoved, Err(Refusal::NotMoved("locked"))),
        "{unmoved:?}"
    );
    assert_eq!(bench.stored().as_deref(), Some(KEPT.as_slice()));
    assert_eq!((safe.held(), bench.filed()), (None, None));
}

#[test]
fn a_front_that_refuses_makes_and_writes_nothing() {
    let bench = bench(None);
    let safe = Rc::new(Safe::holding(KEPT));
    safe.copies.set(Some(Shut::Refused("cancelled")));
    let refused = made(&bench.behind(&safe));
    assert!(
        matches!(refused, Err(Refusal::Front("cancelled"))),
        "{refused:?}"
    );
    assert_eq!(safe.held().as_deref(), Some(KEPT.as_slice()));
    assert_eq!((bench.stored(), bench.filed()), (None, None));
}

#[test]
fn a_front_filled_meanwhile_holds_the_key() {
    for below in [Some(OTHER), None] {
        let bench = bench(below.as_ref().map(<[u8; 32]>::as_slice));
        let safe = Rc::new(Safe::holding(KEPT));
        safe.unseen.set(true);
        assert_eq!(made(&bench.behind(&safe)).unwrap(), public(KEPT));
        assert_eq!(bench.stored(), below.map(|seed| seed.to_vec()));
    }
}

#[test]
fn a_build_not_entitled_to_the_front_uses_the_store_behind_it() {
    let unentitled = || {
        Rc::new(Safe {
            copies: Cell::new(Some(Shut::NotEntitled)),
            adds: Some(Shut::NotEntitled),
            ..Safe::default()
        })
    };
    let holding = bench(Some(&KEPT));
    assert_eq!(
        opened(&holding.behind(&unentitled())).unwrap(),
        Some(public(KEPT))
    );
    assert_eq!(holding.stored().as_deref(), Some(KEPT.as_slice()));
    let empty = bench(None);
    let first = made(&empty.behind(&unentitled())).unwrap();
    assert_eq!(made(&empty.in_os()).unwrap(), first);
    let moved = bench(Some(MOVED));
    assert!(moved.behind(&unentitled()).forget().is_err());
    assert_eq!(moved.stored().as_deref(), Some(MOVED));
}

#[test]
fn a_key_is_forgotten_everywhere_it_was_kept() {
    let bench = bench(Some(&KEPT));
    bench.file_holds(KEPT);
    let safe = Rc::new(Safe::holding(KEPT));
    assert!(bench.behind(&safe).forget().unwrap());
    assert_eq!(
        (safe.held(), bench.stored(), bench.filed()),
        (None, None, None)
    );
    assert!(!bench.behind(&safe).forget().unwrap());
}

#[test]
fn a_damaged_key_opens_as_no_other_and_can_be_forgotten() {
    let bench = bench(Some(b"cut short"));
    assert!(matches!(opened(&bench.in_os()), Err(Refusal::Damaged)));
    assert!(matches!(made(&bench.in_os()), Err(Refusal::Damaged)));
    assert_eq!(bench.stored().as_deref(), Some(b"cut short".as_slice()));
    assert!(bench.in_os().forget().unwrap());
    assert_eq!(bench.stored(), None);
}
