//! What a node or a halo keeps on this computer, its key above all, wherever its home is: what a halo shows no program it
//! runs, however far the computer's owner opens folders to the program.
use std::path::{Path, PathBuf};

use crate::{Workspace, names, removal, service};

/// Each file and folder kept so, links followed: in the ducktape home and its workspaces, in those the service manager
/// keeps, and in `home`, which whoever asks keeps itself. `unread` is told of a place that did not read, and the rest
/// stand.
pub fn kept_here(home: &Path, mut unread: impl FnMut(String)) -> Vec<PathBuf> {
    let mut kept = Vec::new();
    let mut workspaces = vec![Workspace::at(home)];
    match ducktape_home::root() {
        Ok(root) => {
            kept.extend([
                ducktape_home::secrets(&root),
                ducktape_home::git_keys(&root),
            ]);
            match ducktape_home::workspaces(&root) {
                Ok(found) => workspaces.extend(found.into_iter().map(Workspace::at)),
                Err(error) => unread(format!("{}: {error}", root.display())),
            }
        }
        Err(why) => unread(why),
    }
    match service::registered() {
        Ok(registered) => workspaces.extend(registered.into_iter().map(|kept| {
            let workspace = Workspace::at(kept.workspace);
            match kept.keys {
                Some(keys) => workspace.node_keys_in(keys),
                None => workspace,
            }
        })),
        Err(why) => unread(why),
    }
    for workspace in workspaces {
        kept.push(workspace.identity_path());
        match kept_in(workspace.dir()) {
            Ok(found) => kept.extend(found),
            Err(error) => unread(format!("{}: {error}", workspace.dir().display())),
        }
    }
    let mut kept: Vec<PathBuf> = (kept.iter())
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .collect();
    kept.sort();
    kept.dedup();
    kept
}

fn kept_in(workspace: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(workspace) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        read => read?,
    };
    let mut kept = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let is_kept =
            (name.to_str()).is_some_and(|name| removal::is_a_nodes(name) || name == names::OUTSIDE);
        if is_kept {
            kept.push(entry.path());
        }
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_homes_key_and_what_its_programs_keep_are_kept_and_what_a_person_put_beside_them_is_not() {
        let folder = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(folder.path()).unwrap();
        for file in [names::IDENTITY, "notes.txt"] {
            std::fs::write(home.join(file), "x").unwrap();
        }
        for made in [names::PLACED, names::OUTSIDE, "toolchains"] {
            std::fs::create_dir(home.join(made)).unwrap();
        }
        let kept = kept_here(&home, |why| panic!("{why}"));
        for held in [names::IDENTITY, names::PLACED, names::OUTSIDE] {
            assert!(kept.contains(&home.join(held)), "{held}");
        }
        for beside in ["notes.txt", "toolchains"] {
            assert!(!kept.contains(&home.join(beside)), "{beside}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_key_that_is_a_link_is_kept_where_it_lies() {
        let folder = tempfile::tempdir().unwrap();
        let folder = std::fs::canonicalize(folder.path()).unwrap();
        let (home, elsewhere) = (folder.join("home"), folder.join("a.key"));
        std::fs::create_dir(&home).unwrap();
        std::fs::write(&elsewhere, "x").unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join(names::IDENTITY)).unwrap();
        let kept = kept_here(&home, |why| panic!("{why}"));
        assert!(kept.contains(&elsewhere));
    }
}
