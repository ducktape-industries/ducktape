use std::os::unix::fs::symlink;

use abi::role::halo::Opened;

use super::*;

/// A computer with a halo's home, a program's folder in it and a folder of its owner's beside it.
struct Computer {
    _root: tempfile::TempDir,
    home: PathBuf,
    dir: PathBuf,
    owners: PathBuf,
}

fn computer() -> Computer {
    let root = tempfile::tempdir().unwrap();
    let at = fs::canonicalize(root.path()).unwrap();
    let (home, owners) = (at.join("halo"), at.join("owners"));
    let dir = home.join("placed/workspace");
    fs::create_dir_all(dir.join("21")).unwrap();
    fs::create_dir_all(owners.join("notes")).unwrap();
    fs::write(home.join("identity.key"), "secret").unwrap();
    fs::create_dir(home.join("toolchains")).unwrap();
    Computer {
        _root: root,
        home,
        dir,
        owners,
    }
}

fn given(powers: &[Capability], folders: &[(&Path, bool)]) -> Given {
    Given {
        powers: powers.to_vec(),
        folders: (folders.iter())
            .map(|(path, writable)| Opened {
                path: path.display().to_string(),
                writable: *writable,
            })
            .collect(),
        ..Given::default()
    }
}

impl Computer {
    /// `asker` as its commands are judged, on a computer whose owner gave `others` to other programs.
    fn judged<T>(&self, asker: &Given, others: &[Given], judge: impl FnOnce(&Place<'_>) -> T) -> T {
        judge(&Place {
            given: asker,
            written: &Written::of(others.iter().chain([asker]), &[]),
            dir: &self.dir,
            home: &self.home,
        })
    }

    fn opening(&self, powers: &[Capability], folders: &[(&Path, bool)]) -> Opening {
        self.opening_beside(&[], powers, folders)
    }

    fn opening_beside(
        &self,
        others: &[Given],
        powers: &[Capability],
        folders: &[(&Path, bool)],
    ) -> Opening {
        self.judged(&given(powers, folders), others, Opening::of)
            .unwrap()
    }
}

/// What a sandbox is told of `path`, or why it is refused.
fn told(opening: &Opening, path: &Path, writable: bool) -> Result<Vec<PathBuf>, String> {
    match opening.opened(path, writable) {
        Ok(found) => Ok(found.map(|found| found.told).unwrap_or_default()),
        Err(refusal) => Err(refusal.reason),
    }
}

fn refused(opening: &Opening, path: &Path, writable: bool) -> bool {
    told(opening, path, writable) == Err(reason::UNAUTHORIZED.to_owned())
}

#[test]
fn an_owners_command_is_shown_what_its_program_asks_and_a_confined_one_what_the_owner_gave() {
    let at = computer();
    let as_the_owner = at.opening(&[Capability::Shell], &[]);
    assert_eq!(
        told(&as_the_owner, &at.owners, true).unwrap(),
        vec![at.owners.clone()]
    );
    let nothing_given = at.opening(&[Capability::Confined], &[]);
    for writable in [false, true] {
        assert!(refused(&nothing_given, &at.owners, writable));
    }
    let bin = Path::new("/usr/bin");
    assert_eq!(told(&nothing_given, bin, false).unwrap(), [bin]);
    assert!(refused(&nothing_given, bin, true));
    let read = at.opening(&[Capability::Confined], &[(&at.owners, false)]);
    let notes = at.owners.join("notes");
    assert_eq!(told(&read, &notes, false).unwrap(), vec![notes.clone()]);
    assert!(refused(&read, &notes, true));
    let gone = at.owners.join("gone");
    assert_eq!(
        told(&nothing_given, &gone, false).unwrap(),
        [] as [PathBuf; 0]
    );
    let relative = told(&read, Path::new("notes"), false);
    assert_eq!(relative, Err(reason::INVALID_INPUT.to_owned()));
}

#[test]
fn a_folder_opened_for_writing_is_opened_whole_or_not_at_all() {
    let at = computer();
    let opening = at.opening(&[Capability::Confined], &[(&at.owners, true)]);
    for writable in [false, true] {
        assert_eq!(
            told(&opening, &at.owners, writable).unwrap(),
            vec![at.owners.clone()]
        );
        assert!(refused(&opening, &at.owners.join("notes"), writable));
    }
}

#[test]
fn a_folder_its_owner_gave_leads_nowhere_a_command_could_send_it() {
    let at = computer();
    let (notes, keys) = (at.owners.join("notes"), at.owners.join("keys"));
    let secrets = at.home.with_file_name("ssh");
    fs::create_dir(&keys).unwrap();
    fs::create_dir(&secrets).unwrap();
    // A command with the folder around it writes this, and then its own program or another asks for what lies there.
    let swapped = |folder: &Path| {
        fs::remove_dir(folder).unwrap();
        symlink(&secrets, folder).unwrap();
    };
    swapped(&notes);
    use Capability::{Confined, Process};
    let its_own = at.opening(&[Confined], &[(&at.owners, true), (&notes, false)]);
    let writes = given(&[Confined], &[(&at.owners, true)]);
    let anothers = |folder: &Path| {
        at.opening_beside(
            std::slice::from_ref(&writes),
            &[Process],
            &[(folder, false)],
        )
    };
    // The writing may have been taken back since: the link stands.
    let left_behind = at.opening(&[Process], &[(&notes, false)]);
    for opening in [its_own, anothers(&notes), left_behind] {
        assert!(refused(&opening, &notes, false));
        assert!(refused(&opening, &secrets, false));
    }
    // Nor is it opened while a command could swap it yet, before a sandbox does.
    let opening = anothers(&keys);
    assert!(refused(&opening, &keys, false));
    let whole = anothers(&at.owners);
    assert_eq!(told(&whole, &at.owners, false).unwrap(), [&*at.owners]);
    swapped(&keys);
    assert!(refused(&opening, &keys, false));
    let refusal = opening.opened(&keys, false).map(drop).unwrap_err();
    let leads_to = secrets.display().to_string();
    assert!(refusal.sentence.contains(&leads_to), "{}", refusal.sentence);
}

#[test]
fn a_system_folder_keeps_its_name_unless_a_command_could_send_that_elsewhere() {
    let at = computer();
    let (bin, link) = (at.owners.join("bin"), at.owners.join("notes/env"));
    symlink("/usr/bin", &bin).unwrap();
    symlink(bin.join("env"), &link).unwrap();
    let written = |folders: &[&Path]| Written(folders.iter().map(|path| path.into()).collect());
    let env = Path::new("/usr/bin/env");
    let nothing = written(&[]);
    assert!(!nothing.is_on_the_way_to(&link) && !nothing.is_on_the_way_to(env));
    let owners = written(&[&at.owners]);
    assert!(owners.is_on_the_way_to(&link) && !owners.is_on_the_way_to(env));
    // One step of the way is enough, and a way that never ends counts as one through what is written.
    let notes = written(&[&at.owners.join("notes")]);
    assert!(notes.is_on_the_way_to(&link) && !notes.is_on_the_way_to(&bin.join("env")));
    let round = at.home.with_file_name("round");
    symlink(&round, &round).unwrap();
    assert!(nothing.is_on_the_way_to(&round));
    let opening = at.opening_beside(
        &[given(&[Capability::Confined], &[(&at.owners, true)])],
        &[Capability::Confined],
        &[],
    );
    assert_eq!(told(&opening, env, false).unwrap(), [env]);
    let leads_to = fs::canonicalize(env).unwrap();
    assert_eq!(told(&opening, &link, false).unwrap(), [leads_to]);
}

#[test]
fn what_is_written_is_what_owners_and_operators_opened_for_writing() {
    let at = computer();
    let (read, theirs) = (at.owners.join("notes"), at.home.join("toolchains"));
    let link = at.owners.join("theirs");
    symlink(&theirs, &link).unwrap();
    let programs = [
        given(&[Capability::Confined], &[(&at.owners, true)]),
        given(&[Capability::Process], &[(&read, false)]),
    ];
    let writes = Written::of(programs.iter(), &[link]);
    assert_eq!(writes, Written([at.owners.clone(), theirs].into()));
}

#[test]
fn a_path_is_judged_and_told_by_where_it_leads() {
    let at = computer();
    let (out, within) = (at.owners.join("out"), at.home.join("toolchains/notes"));
    symlink(at.home.join("toolchains"), &out).unwrap();
    symlink(at.owners.join("notes"), &within).unwrap();
    let opening = at.opening(&[Capability::Process], &[(&at.owners, false)]);
    assert!(refused(&opening, &out, false));
    assert_eq!(
        told(&opening, &within, false).unwrap(),
        [at.owners.join("notes")]
    );
}

#[test]
fn what_a_node_keeps_is_shown_to_no_confined_command_however_far_its_owner_opened() {
    let at = computer();
    let around = at.home.parent().unwrap();
    for writable in [false, true] {
        let opening = at.opening(&[Capability::Confined], &[(around, writable)]);
        assert!(refused(&opening, &at.home.join("identity.key"), false));
        assert!(refused(&opening, &at.home.join("placed"), false));
        let shown = told(&opening, around, writable).unwrap();
        for beside in [at.owners.clone(), at.home.join("toolchains")] {
            assert!(shown.contains(&beside), "{shown:?}");
        }
        for kept in ["identity.key", "placed/workspace"] {
            let kept = at.home.join(kept);
            assert!(
                !shown.iter().any(|path| kept.starts_with(path)),
                "{shown:?}"
            );
        }
    }
}

#[test]
fn a_programs_own_folder_is_its_own_but_for_what_the_halo_keeps_there() {
    let at = computer();
    let run = at.dir.join("compute");
    fs::create_dir(&run).unwrap();
    let builds = at.opening(&[Capability::Process], &[]);
    assert!(told(&builds, &at.dir.join("21"), false).is_ok());
    assert!(refused(&builds, &run, false));
    // Its secrets lie in it, or will while a run that has it open goes on.
    assert!(refused(&builds, &at.dir, false));
    let confined = at.opening(&[Capability::Confined], &[]);
    assert!(refused(&confined, &at.dir.join("21"), false));
}

#[test]
fn an_env_of_a_program_whose_commands_are_confined_has_a_folder_of_one_name_and_none_the_halos() {
    let at = computer();
    let confined = at.opening(&[Capability::Confined], &[]);
    let as_the_owner = at.opening(&[Capability::Shell], &[]);
    let names = |opening: &Opening| {
        ["21", "21/deeper", "kept/7", "blobs"].map(|name| opening.names_an_env(Path::new(name)))
    };
    assert_eq!(names(&confined), [true, false, false, false]);
    assert_eq!(names(&as_the_owner), [true, true, false, false]);
}

fn steps(read: &[&Path], toolchain: &Path) -> Steps {
    Steps {
        name: "9-1".into(),
        read: read.iter().map(|path| path.display().to_string()).collect(),
        toolchains: vec![("rust".into(), toolchain.display().to_string())],
        connect: None,
        lines: Vec::new(),
        places: Vec::new(),
        steps: Vec::new(),
        keep: Vec::new(),
    }
}

#[test]
fn a_run_reads_the_system_where_it_names_no_folder_and_its_toolchain_where_that_lies() {
    let at = computer();
    let toolchains = at.home.join("toolchains");
    let (rust, link) = (toolchains.join("rust"), at.owners.join("rust"));
    fs::create_dir(&rust).unwrap();
    symlink(&rust, &link).unwrap();
    let opening = at.opening(&[Capability::Process], &[(&toolchains, false)]);
    let read = opening.read_by(&steps(&[], &link), &[]).unwrap();
    assert_eq!(read.folders, opening.system());
    assert!(read.folders.contains(&PathBuf::from("/bin")));
    assert_eq!(read.toolchains["rust"].at, rust);
    assert_eq!(read.toolchains["rust"].read, vec![rust.clone()]);
    let notes = at.owners.join("notes");
    let beyond = opening.read_by(&steps(&[&notes], &link), &[]);
    let refusal = beyond.map(drop).unwrap_err();
    assert_eq!(refusal.reason, reason::UNAUTHORIZED);
    // A run has what the operator opened to all of them without being told, by the name it was opened by.
    let theirs = at.home.with_file_name("theirs");
    symlink(&at.owners, &theirs).unwrap();
    let read = (opening.read_by(&steps(&[&notes], &link), std::slice::from_ref(&theirs))).unwrap();
    assert_eq!(read.folders, [] as [PathBuf; 0]);
    let read_there = (opening.read_by(&steps(&[], &notes), std::slice::from_ref(&theirs))).unwrap();
    assert_eq!(read_there.toolchains["rust"].at, theirs.join("notes"));
    assert_eq!(read_there.toolchains["rust"].read, [] as [PathBuf; 0]);
    assert_eq!(
        read.shown,
        Shown::of_a_run(vec![Folder {
            path: rust,
            writable: false
        }])
    );
}

#[test]
fn what_was_shown_may_stay_open_while_its_power_and_its_folders_are_given() {
    let at = computer();
    let shown = vec![Folder {
        path: at.owners.clone(),
        writable: false,
    }];
    let lets = |shown: &Shown, powers: &[Capability], folders: &[(&Path, bool)]| {
        at.judged(&given(powers, folders), &[], |place| place.lets(shown))
    };
    let (env, run) = (Shown::in_an_env(shown.clone()), Shown::of_a_run(shown));
    let read: &[(&Path, bool)] = &[(&at.owners, false)];
    use Capability::{Confined, Process, Shell};
    assert!(lets(&env, &[Confined], read));
    assert!(lets(&env, &[Shell], &[]));
    assert!(!lets(&env, &[Confined], &[]));
    assert!(!lets(&env, &[Process], read));
    assert!(lets(&run, &[Process], read));
    assert!(!lets(&run, &[Process], &[]));
    assert!(!lets(&run, &[Shell], read));
    assert!(lets(&Shown::unconfined(), &[Shell], &[]));
    assert!(!lets(&Shown::unconfined(), &[Confined, Process], read));
    env.kept(&at.owners).unwrap();
    assert_eq!(Shown::of(&at.owners), Some(env));
    assert_eq!(Shown::of(&at.home), None);
}
