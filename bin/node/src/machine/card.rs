//! A run's card: the machine, as the provider it was placed on, describes each run to resources
//! (`Describe`, read back as `Card`) with who asked, as egress vouched, what it runs and from what,
//! in the shape the Compute view reads.
use noded::Upload;
use serde_json::{Value, json};

use super::backend::{Input, Workload, blob_json, blocking};
use super::decide::Unsaid;
use super::{Landing, Talk, out};

const CARD: &str = "card";

fn input(input: &Input) -> Value {
    match input {
        Input::Forge { path, repo, commit } => {
            json!({ "path": path, "forge": { "repo": repo, "commit": commit } })
        }
        Input::Files {
            path,
            files,
            snapshot,
        } => json!({ "path": path, "files": { "path": files, "snapshot": snapshot } }),
        Input::Blob { path, blob } => json!({ "path": path, "blob": blob_json(blob) }),
    }
}

pub fn card(name: &str, machine: &str, requester: u64, workload: &Workload) -> Value {
    let env: Vec<&str> = workload.env.iter().map(|(name, _)| name.as_str()).collect();
    json!({
        "pod": name,
        "node": machine,
        "requester": requester.to_string(),
        "label": workload.label,
        "inputs": workload.inputs.iter().map(input).collect::<Vec<_>>(),
        "containers": [{
            "name": "run",
            "image": workload.toolchain,
            "command": workload.command,
            "args": [],
            "workdir": workload.workdir,
            "env": env,
        }],
        "kept": workload.keep,
    })
}

pub async fn describe(
    talk: &Talk,
    path: std::path::PathBuf,
    placement: (u64, u32),
    card: Value,
) -> Result<(), String> {
    let written = path.clone();
    let entry = blocking(move || {
        let bytes = serde_json::to_vec(&card).map_err(|error| error.to_string())?;
        std::fs::write(&written, bytes).map_err(|error| error.to_string())?;
        blob::file_entry(CARD, &written).map_err(|refusal| refusal.sentence)
    })
    .await?;
    let id = blob_json(&entry.id);
    let upload = Upload {
        kind: CARD.to_owned(),
        path: path.clone(),
    };
    let put = out::put(talk, vec![entry], vec![upload]).await;
    let _ = std::fs::remove_file(&path);
    put.map_err(Unsaid::why)?;
    let (request, attempt) = placement;
    let describe = json!({ "describe": { "request": request, "attempt": attempt, "card": id } });
    talk.resources(describe, Landing::Land).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_names_who_asked_what_runs_and_env_names_never_values() {
        let mut workload = super::super::backend::tests::workload(&["sh", "-c", "true"]);
        workload.env = vec![("TOKEN".into(), "secret".into())];
        workload.label = Some("check 7".into());
        let card = card("lat1-ab12-3", "lat1", 21, &workload);
        assert_eq!(card["requester"], "21");
        assert_eq!(card["node"], "lat1");
        assert_eq!(card["label"], "check 7");
        assert_eq!(
            card["containers"][0]["command"],
            json!(["sh", "-c", "true"])
        );
        assert_eq!(card["containers"][0]["env"], json!(["TOKEN"]));
        assert!(!card.to_string().contains("secret"));
    }
}
