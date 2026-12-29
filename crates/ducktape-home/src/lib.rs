//! The ducktape home, `$DUCKTAPE_HOME` when it says something, else `~/.ducktape`, and what stands in
//! it. The home is itself the workspace of a command run without `--workspace`, and beside that
//! workspace's own files, which are `node_home::Workspace`'s to name, stand the folders named here.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

mod typed;

pub use typed::typed;

const LOCAL: &str = "local";
const NODES: &str = "nodes";
const HALOS: &str = "halos";
const HALO: &str = "halo";
const REMOTES: &str = "remotes";
const SECRETS: &str = "secrets";
const GIT: &str = "git";

pub fn root() -> Result<PathBuf, String> {
    root_from(std::env::var_os("DUCKTAPE_HOME"), std::env::var_os("HOME"))
}

pub fn workspaces(home: &Path) -> io::Result<Vec<PathBuf>> {
    let mut halos = folders_in(&home.join(HALOS))?;
    halos.sort();
    let mut workspaces = made_workspaces(home)?;
    workspaces.append(&mut halos);
    workspaces.retain(|workspace| workspace != home);
    workspaces.insert(0, home.to_owned());
    Ok(workspaces)
}

/// The workspaces whose nodes the desktop app runs: `local`, and each folder under `nodes`. A link there stands for a
/// folder its person keeps elsewhere, whose node the app took over, and reads as that folder.
pub fn made_workspaces(home: &Path) -> io::Result<Vec<PathBuf>> {
    let local = local_workspace(home);
    let mut made = folders_in(&nodes(home))?;
    made.sort();
    Ok(local
        .is_dir()
        .then_some(local)
        .into_iter()
        .chain(made)
        .collect())
}

pub fn local_workspace(home: &Path) -> PathBuf {
    home.join(LOCAL)
}

pub fn nodes(home: &Path) -> PathBuf {
    home.join(NODES)
}

pub fn halo_workspace(home: &Path, network: &str, founded: u64) -> PathBuf {
    home.join(HALOS).join(format!("{network}-{founded}"))
}

pub fn halo_binary(home: &Path) -> PathBuf {
    home.join(HALOS).join(HALO)
}

pub fn remotes(home: &Path) -> PathBuf {
    home.join(REMOTES)
}

pub fn secrets(home: &Path) -> PathBuf {
    home.join(SECRETS)
}

pub fn git_keys(home: &Path) -> PathBuf {
    home.join(GIT)
}

fn root_from(root: Option<OsString>, home: Option<OsString>) -> Result<PathBuf, String> {
    let overridden = root.filter(|root| !root.is_empty());
    match overridden {
        Some(root) => Ok(PathBuf::from(root)),
        None => {
            let home =
                home.ok_or("cannot resolve the ducktape home — set $DUCKTAPE_HOME or $HOME")?;
            Ok(usual_root(Path::new(&home)))
        }
    }
}

/// The ducktape home of the person whose own home is `home`, where nothing overrides it.
fn usual_root(home: &Path) -> PathBuf {
    home.join(".ducktape")
}

fn folders_in(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        read => read?,
    };
    let mut folders = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            let linked = std::fs::read_link(&path).map(|to| folder.join(to));
            folders.push(linked.unwrap_or(path));
        }
    }
    Ok(folders)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_an_override_and_reads_an_empty_one_as_unset() {
        let home = Some(OsString::from("/home/duck"));
        let default_root = PathBuf::from("/home/duck/.ducktape");
        assert_eq!(
            root_from(Some(OsString::from("/srv/duck")), home.clone()),
            Ok(PathBuf::from("/srv/duck")),
            "a non-empty override is the root"
        );
        assert_eq!(
            root_from(Some(OsString::new()), home.clone()),
            Ok(default_root.clone()),
            "set-but-empty is unset, the way the shell readers take it"
        );
        assert_eq!(root_from(None, home), Ok(default_root), "the default");
        let neither = root_from(None, None).expect_err("no root without either variable");
        assert!(
            neither.contains("DUCKTAPE_HOME") && neither.contains("HOME"),
            "the error names both variables an operator can set: {neither}"
        );
    }

    #[test]
    fn the_workspaces_are_the_home_then_the_local_one_where_it_is_then_each_node_then_each_halo() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert_eq!(made_workspaces(home).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(workspaces(home).unwrap(), [home.to_owned()]);
        let (first, second) = (nodes(home).join("a"), nodes(home).join("b"));
        for workspace in [&second, &first] {
            std::fs::create_dir_all(workspace).unwrap();
        }
        std::fs::write(nodes(home).join("stray"), b"").unwrap();
        let halo = halo_workspace(home, "duckpond", 7);
        std::fs::create_dir_all(&halo).unwrap();
        std::fs::write(halo_binary(home), b"").unwrap();
        std::fs::create_dir_all(git_keys(home)).unwrap();
        assert_eq!(
            made_workspaces(home).unwrap(),
            [first.clone(), second.clone()]
        );
        let local = local_workspace(home);
        std::fs::create_dir_all(&local).unwrap();
        assert_eq!(
            made_workspaces(home).unwrap(),
            [local.clone(), first.clone(), second.clone()]
        );
        assert_eq!(
            workspaces(home).unwrap(),
            [home.to_owned(), local, first, second, halo]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_under_nodes_reads_as_the_folder_it_stands_for() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        let (home, elsewhere) = (folder.path().join("home"), folder.path().join("own"));
        for made in [nodes(&home).join("a"), elsewhere.clone()] {
            std::fs::create_dir_all(made).unwrap();
        }
        symlink(&elsewhere, nodes(&home).join("b")).unwrap();
        symlink(&home, nodes(&home).join("c")).unwrap();
        symlink(folder.path().join("gone"), nodes(&home).join("d")).unwrap();
        let made = [home.clone(), nodes(&home).join("a"), elsewhere.clone()];
        assert_eq!(made_workspaces(&home).unwrap(), made);
        assert_eq!(workspaces(&home).unwrap(), made);
    }

    #[test]
    fn what_stands_in_a_home_keeps_the_place_it_has_on_every_computer() {
        let home = Path::new("/srv/duck");
        let placed = [
            local_workspace(home),
            nodes(home),
            halo_workspace(home, "duckpond", 7),
            halo_binary(home),
            remotes(home),
            secrets(home),
            git_keys(home),
        ];
        let kept = [
            "/srv/duck/local",
            "/srv/duck/nodes",
            "/srv/duck/halos/duckpond-7",
            "/srv/duck/halos/halo",
            "/srv/duck/remotes",
            "/srv/duck/secrets",
            "/srv/duck/git",
        ];
        assert_eq!(placed, kept.map(PathBuf::from));
    }
}
