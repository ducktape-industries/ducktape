//! A service's secrets on this node: files its operator writes under `service-secrets/<service>/`,
//! never on chain, read and written back by the service's endpoint wasm through `secrets`.
use std::path::{Path, PathBuf};

use abi::role::egress::SecretAsk;
use abi::{Refusal, reason};

const DIR: &str = "service-secrets";

#[derive(Clone, Debug)]
pub struct Secrets {
    dir: PathBuf,
}

fn named(name: &str) -> Result<&str, Refusal> {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
    let plain = !name.is_empty() && !name.starts_with('.') && name.bytes().all(allowed);
    match plain {
        true => Ok(name),
        false => Err(Refusal::new(
            reason::INVALID_INPUT,
            format!(
                "{name:?} names no secret: letters, digits, '.', '_' and '-', and not a '.' first"
            ),
        )),
    }
}

fn unkept(path: &Path, error: std::io::Error) -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        format!("{} is not kept: {error}", path.display()),
    )
}

fn written(folder: &Path, name: &str, value: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let next = folder.join(format!(".{name}.next"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&next)?, value)?;
    std::fs::rename(&next, folder.join(name))
}

impl Secrets {
    pub fn at(home: &Path) -> Secrets {
        Secrets {
            dir: home.join(DIR),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub async fn asked(&self, service: &str, ask: SecretAsk) -> Result<Vec<u8>, Refusal> {
        let folder = self.dir.join(named(service)?);
        match ask {
            SecretAsk::Get { name } => {
                let path = folder.join(named(&name)?);
                match tokio::fs::read(&path).await {
                    Ok(value) => Ok(abi::encode(&Some(value))),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        Ok(abi::encode(&None::<Vec<u8>>))
                    }
                    Err(error) => Err(unkept(&path, error)),
                }
            }
            SecretAsk::Put { name, value } => {
                named(&name)?;
                let path = folder.join(&name);
                let kept =
                    tokio::task::spawn_blocking(move || written(&folder, &name, &value)).await;
                match kept {
                    Ok(Ok(())) => Ok(abi::encode(&())),
                    Ok(Err(error)) => Err(unkept(&path, error)),
                    Err(error) => Err(Refusal::new(reason::WRONG_STATE, error.to_string())),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
