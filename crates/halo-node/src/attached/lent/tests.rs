use commonware_cryptography::Signer as _;

use super::*;

/// A halo's home with what one command of it is kept in, which runs while its keeper holds it.
struct Home {
    dir: tempfile::TempDir,
    folder: PathBuf,
}

fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(FOLDERS).join("workspace/kept/7");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(dir.path().join(FOLDERS).join("workspace/numbered"), "7").unwrap();
    Home { dir, folder }
}

impl Home {
    fn lender(&self) -> Lender {
        Lender::new(PrivateKey::from_seed(1), self.dir.path().to_owned())
    }
}

fn told(lent: &Lent) -> &str {
    lent.path().strip_prefix("/command/").unwrap()
}

#[test]
fn an_address_answers_while_its_command_runs_and_no_later_command_in_its_folder() {
    let home = home();
    let lender = home.lender();
    let began = lender.began(&home.folder).unwrap();
    let lent = lender.lends(&began, None, Reads::Everything);
    assert!(lender.answers(told(&lent)).is_none(), "it does not run yet");
    let keeper = keeper::handed(&home.folder).unwrap();
    assert_eq!(
        lender.answers(told(&lent)).unwrap().reads,
        Reads::Everything
    );
    let started_since = home.lender();
    assert!(started_since.answers(told(&lent)).is_some());
    drop(keeper);
    assert!(lender.answers(told(&lent)).is_none(), "it ended");
    let again = lender.began(&home.folder).unwrap();
    let _keeper = keeper::handed(&home.folder).unwrap();
    assert!(lender.answers(told(&lent)).is_none(), "another runs there");
    let lent = lender.lends(&again, None, Reads::Everything);
    assert!(lender.answers(told(&lent)).is_some());
}

#[test]
fn a_steps_address_answers_in_its_turn_alone() {
    let home = home();
    let lender = home.lender();
    let began = lender.began(&home.folder).unwrap();
    let _keeper = keeper::handed(&home.folder).unwrap();
    let steps = [0, 1].map(|step| lender.lends(&began, Some(step), Reads::Everything));
    let answers = || {
        steps
            .each_ref()
            .map(|lent| lender.answers(told(lent)).is_some())
    };
    assert_eq!(answers(), [false, false]);
    for (now, answering) in [("0", [true, false]), ("1", [false, true])] {
        std::fs::write(home.folder.join("step"), now).unwrap();
        assert_eq!(answers(), answering);
    }
}

#[test]
fn an_address_nobody_was_told_answers_nothing_and_none_says_where_the_home_is() {
    let home = home();
    let lender = home.lender();
    let began = lender.began(&home.folder).unwrap();
    let _keeper = keeper::handed(&home.folder).unwrap();
    let narrow = lender.lends(&began, None, Reads::Nothing);
    let signed = &told(&narrow)[..128];
    let wider = hex::encode(abi::encode(&Says {
        began: began.clone(),
        step: None,
        reads: Reads::Everything,
    }));
    assert!(lender.answers(&format!("{signed}{wider}")).is_none());
    let another = Lender::new(PrivateKey::from_seed(2), home.dir.path().to_owned());
    let by_another = another.lends(&began, None, Reads::Everything);
    assert!(lender.answers(told(&by_another)).is_none());
    for unread in ["", "zz", signed] {
        assert!(lender.answers(unread).is_none(), "{unread:?}");
    }
    let says = hex::decode(told(&narrow)).unwrap();
    let at_home = home.dir.path().to_str().unwrap().as_bytes();
    assert!(!says.windows(at_home.len()).any(|part| part == at_home));
}

#[test]
fn the_path_told_to_all_answers_only_while_a_command_of_an_earlier_halo_runs() {
    let home = home();
    let nothing_runs = home.lender();
    assert!(!nothing_runs.answers_all());
    let keeper = keeper::handed(&home.folder).unwrap();
    let lender = home.lender();
    assert!(lender.answers_all());
    drop(keeper);
    assert!(!lender.answers_all());
    let told_its_own = home.lender();
    told_its_own.began(&home.folder).unwrap();
    let _keeper = keeper::handed(&home.folder).unwrap();
    assert!(!told_its_own.answers_all());
}
