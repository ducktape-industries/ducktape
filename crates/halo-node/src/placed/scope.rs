//! A shell's reach (`Scope`): its own folder under the placement's, the paths opened to it, its
//! background logs and the computer's system folders; what it runs is confined to those rules,
//! its commands (by their keepers) and the child of this program that answers its file asks alike.
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use abi::role::halo::{Opened, Scope};
use abi::{Refusal, reason};
use sandbox::{Net, Rules};
use tokio::process::Command;

use super::compute::keep::Within;
use super::secrets::SECRETS;

const KEPT_ENV: [&str; 2] = ["PATH", "LANG"];
const LOGS: &str = "within";

#[derive(Debug)]
pub(crate) struct Scoped {
    folder: PathBuf,
    logs: PathBuf,
    rules: Rules,
}

fn invalid(why: String) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, why)
}

fn unopened(path: &Path, error: std::io::Error) -> Refusal {
    invalid(format!("{}: {error}", path.display()))
}

fn canonical(path: &Path) -> Result<PathBuf, Refusal> {
    fs::canonicalize(path).map_err(|error| unopened(path, error))
}

fn canonical_all(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, Refusal> {
    paths.into_iter().map(|path| canonical(&path)).collect()
}

fn made(path: &Path) -> Result<PathBuf, Refusal> {
    fs::create_dir_all(path).map_err(|error| unopened(path, error))?;
    canonical(path)
}

fn folder_of(root: &Path, folder: &str) -> Result<PathBuf, Refusal> {
    let asked = Path::new(folder);
    let named = asked
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let first = asked.components().next();
    let into_secrets = matches!(first, Some(Component::Normal(name)) if name == SECRETS);
    let plain = first.is_some() && named && !into_secrets;
    if !plain {
        return Err(invalid(format!(
            "a shell's folder is a plain path inside its placement's folder, not {folder:?}"
        )));
    }
    let found = made(&root.join(asked))?;
    match found.starts_with(root) {
        true => Ok(found),
        false => Err(Refusal::new(
            reason::UNAUTHORIZED,
            format!("{folder} leads out of the placement's folder"),
        )),
    }
}

fn opened_at(opened: &Opened) -> Result<Option<PathBuf>, Refusal> {
    let asked = Path::new(&opened.path);
    if !asked.is_absolute() {
        return Err(invalid(format!(
            "a path opened to a shell is absolute, not {:?}",
            opened.path
        )));
    }
    match fs::canonicalize(asked) {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unopened(asked, error)),
    }
}

pub(crate) fn scoped(dir: &Path, logs: &Path, scope: &Scope) -> Result<Scoped, Refusal> {
    let root = canonical(dir)?;
    let folder = folder_of(&root, &scope.folder)?;
    let logs = made(&logs.join(LOGS).join(&scope.folder))?;
    let system = sandbox::system();
    let mut read = canonical_all(system.read)?;
    read.push(logs.clone());
    let mut write = canonical_all(system.write)?;
    write.push(folder.clone());
    for opened in &scope.opened {
        let Some(path) = opened_at(opened)? else {
            continue;
        };
        match opened.writable {
            true => write.push(path),
            false => read.push(path),
        }
    }
    let rules = Rules {
        read,
        write,
        net: Net::Host,
    };
    Ok(Scoped {
        folder,
        logs,
        rules,
    })
}

pub(crate) async fn within(dir: PathBuf, logs: PathBuf, scope: Scope) -> Result<Scoped, Refusal> {
    let done = tokio::task::spawn_blocking(move || scoped(&dir, &logs, &scope)).await;
    done.map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?
}

fn confined<A: AsRef<OsStr>>(
    rules: &Rules,
    folder: &Path,
    program: &Path,
    args: &[A],
) -> Result<Command, Refusal> {
    let made = rules.confined().map(|confined| confined.command(program));
    let mut command = Command::from(commanded(
        made.map_err(|why| why.to_string()),
        folder,
        args,
    )?);
    command.process_group(0);
    Ok(command)
}

fn commanded<A: AsRef<OsStr>>(
    made: Result<std::process::Command, String>,
    folder: &Path,
    args: &[A],
) -> Result<std::process::Command, Refusal> {
    let mut command = made.map_err(|why| {
        Refusal::new(
            reason::WRONG_STATE,
            format!("this computer confines no shell: {why}"),
        )
    })?;
    command.env_clear();
    for name in KEPT_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("HOME", folder)
        .env("TMPDIR", folder)
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null());
    Ok(command)
}

impl Scoped {
    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(crate) fn logs(&self) -> &Path {
        &self.logs
    }

    pub(crate) fn command(&self, argv: &[String]) -> Result<Command, Refusal> {
        let Some((program, args)) = argv.split_first() else {
            return Err(invalid("a command names its program first".into()));
        };
        confined(&self.rules, &self.folder, Path::new(program), args)
    }

    pub(crate) fn keeper(&self, image: &Path) -> Result<(std::process::Command, Within), Refusal> {
        let keeper = commanded::<&str>(Ok(std::process::Command::new(image)), &self.folder, &[])?;
        let within = Within {
            read: self.rules.read.clone(),
            write: self.rules.write.clone(),
        };
        Ok((keeper, within))
    }

    pub(crate) fn answering(&self, exe: &Path, verb: &str) -> Result<Command, Refusal> {
        confined(&self.answerer(exe), &self.folder, exe, &[verb])
    }

    fn answerer(&self, exe: &Path) -> Rules {
        let mut rules = self.rules.clone();
        rules.read.push(exe.to_owned());
        rules.net = Net::default();
        rules
    }
}
