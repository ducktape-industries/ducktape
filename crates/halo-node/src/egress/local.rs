//! What a service's endpoint reaches on this node's computer: its commands (`process`) and files
//! (`workdir`) from the folder its settings name, and the requests it took, kept so that none runs
//! twice across a restart.
mod process;
mod taken;
mod workdir;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::role::egress::{ProcessAsk, SecretAsk, WorkdirAsk};
use abi::{Refusal, reason};
use serde::{Deserialize, Serialize};

use super::secrets::Secrets;
use process::Processes;
use taken::Taken;

pub const SETTINGS: &str = "settings";
const TAKEN: &str = "wasm-taken";
const LOGS: &str = "process-logs";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub dir: PathBuf,
    pub manager: u64,
    pub agents: Vec<u64>,
}

#[derive(Clone)]
pub struct Local {
    secrets: Secrets,
    processes: Processes,
    taken: Arc<Taken>,
    logs: PathBuf,
}

fn unset(service: &str, why: String) -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        format!("{service}'s settings on this node name no folder: {why}"),
    )
}

impl Local {
    pub fn at(home: &Path) -> Local {
        Local {
            secrets: Secrets::at(home),
            processes: Processes::default(),
            taken: Arc::new(Taken::at(home.join(TAKEN))),
            logs: home.join(LOGS),
        }
    }

    pub async fn secret(&self, service: &str, ask: SecretAsk) -> Result<Vec<u8>, Refusal> {
        let sets_settings = matches!(&ask, SecretAsk::Put { name, .. } if name == SETTINGS);
        if sets_settings {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("{service}'s {SETTINGS} are its operator's to write"),
            ));
        }
        self.secrets.asked(service, ask).await
    }

    pub async fn settings(&self, service: &str) -> Result<Option<Settings>, Refusal> {
        let asked = SecretAsk::Get {
            name: SETTINGS.to_owned(),
        };
        let kept: Option<Vec<u8>> = abi::decode(&self.secrets.asked(service, asked).await?)?;
        let Some(text) = kept.filter(|text| !text.is_empty()) else {
            return Ok(None);
        };
        let settings = serde_json::from_slice(&text)
            .map_err(|error| unset(service, format!("they do not read: {error}")))?;
        Ok(Some(settings))
    }

    pub async fn set(&self, service: &str, settings: Option<&Settings>) -> Result<(), Refusal> {
        let value = settings
            .map(|settings| serde_json::to_vec_pretty(settings).unwrap_or_default())
            .unwrap_or_default();
        let ask = SecretAsk::Put {
            name: SETTINGS.to_owned(),
            value,
        };
        self.secrets.asked(service, ask).await.map(|_| ())
    }

    async fn folder(&self, service: &str) -> Result<PathBuf, Refusal> {
        match self.settings(service).await? {
            Some(settings) => Ok(settings.dir),
            None => Err(unset(service, "there are none".to_owned())),
        }
    }

    pub async fn process(
        &self,
        service: &str,
        id: u64,
        payload: &[u8],
    ) -> Result<Vec<u8>, Refusal> {
        let ask: ProcessAsk = abi::decode(payload)?;
        let dir = self.folder(service).await?;
        let logs = self.logs.join(service);
        self.processes.asked(service, id, &dir, &logs, ask).await
    }

    pub async fn workdir(
        &self,
        service: &str,
        id: u64,
        payload: &[u8],
    ) -> Result<Vec<u8>, Refusal> {
        let ask: WorkdirAsk = abi::decode(payload)?;
        let dir = self.folder(service).await?;
        workdir::asked(dir, id, ask).await
    }

    pub async fn take(&self, id: u64) -> Result<(), String> {
        self.taken.take(id).await
    }

    pub fn assigned(&self, open: BTreeSet<u64>) {
        self.taken.assigned(open);
    }

    pub fn served(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.secrets.dir()) else {
            return Vec::new();
        };
        let set = |entry: std::fs::DirEntry| {
            let settings = std::fs::metadata(entry.path().join(SETTINGS)).ok()?;
            let named = settings.len() > 0;
            named
                .then(|| entry.file_name().into_string().ok())
                .flatten()
        };
        let mut served: Vec<String> = entries.filter_map(Result::ok).filter_map(set).collect();
        served.sort();
        served
    }
}

#[cfg(test)]
mod tests;
